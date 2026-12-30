//! Reading a source's items: one pass over compact columns of the index's `files` rows or the
//! catalog's `assets` and `capture` rows, in row order, into [`FrameFacts`] and the few more facts
//! views filter, sort and count by ([`Extra`]). Every folder, body, lens and place is stored once
//! however many items share it ([`Names`]), so an item costs its name and a few words.
//!
//! A file's pick, its developed photograph and its availability are read per folder of the source,
//! with range queries on the catalog's `picks` and `assets` keys and the index's offline roots,
//! never one query per file.

use super::{
    EventCache, copied, facts,
    filter::Filter,
    json_list, local_day, places,
    stacks::{self, Stacks},
    subtree_bounds, within,
};
use crate::{
    EditorService, Error, SourceTag,
    catalog_types::{
        AssetRowId, BodyIndex, CameraBody, CatalogFolderId, CollectionId, CollectionKind, Exposure,
        FileAvailability, FileId, FolderIndex, FrameFacts, FrameTables, GeoPosition, PlaceNames,
        SortKey, Thresholds, ViewFilter, ViewItem, ViewQuery, ViewSource,
    },
};
use rusqlite::{OptionalExtension, Row, ToSql, types::ValueRef};
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

const DAY_MS: i64 = 86_400_000;

/// What views read of an item beside its [`FrameFacts`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Extra {
    pub kind: SourceTag,
    /// A file's length in bytes, which its copies share (`view::collapse`); none for a photograph.
    pub len: Option<u64>,
    /// An index into [`Names::lenses`].
    pub lens: Option<u32>,
    /// An index into [`Names::places`].
    pub place: Option<u32>,
    /// A file's pick; false for a photograph.
    pub picked: bool,
    /// A file that is already a developed photograph's original; true for a photograph.
    pub in_catalog: bool,
    /// A photograph with history beyond its Original, when the query needs it; false for a file.
    pub edited: bool,
    /// When a photograph was developed; 0 for a file.
    pub developed_ms: i64,
    /// A photograph's newest history entry, or when it was developed if none since, when the
    /// query needs it.
    pub last_edited_ms: i64,
    pub availability: FileAvailability,
    /// An item that Moments without a pick leaves out: a picked file, a file in a moment with a
    /// picked frame or an active stack's original, or an active stack's result (`view::decide`).
    pub decided: bool,
}

/// The folders, bodies, lenses and places of a source's items, each stored once.
#[derive(Clone, Default)]
pub(super) struct Names {
    pub tables: FrameTables,
    folder_index: HashMap<String, FolderIndex>,
    /// Each folder as stored, by [`FolderIndex`].
    pub folders: Vec<String>,
    body_index: HashMap<String, BodyIndex>,
    /// How many bodies [`Self::tables`] holds; every [`BodyIndex`] is below it.
    pub bodies: usize,
    lens_index: HashMap<String, u32>,
    pub lenses: Vec<String>,
    place_index: HashMap<String, u32>,
    pub places: Vec<String>,
    key: String,
    /// The last folder, body, lens and place asked for and what they were: rows read in order
    /// mostly repeat their neighbour's, which is then found without hashing.
    last_folder: Option<(String, FolderIndex)>,
    last_body: Option<(String, BodyIndex)>,
    last_lens: Option<(String, u32)>,
    last_place: Option<(String, u32)>,
}

impl Names {
    fn folder(&mut self, folder: &str) -> FolderIndex {
        if let Some((last, index)) = &self.last_folder
            && last == folder
        {
            return *index;
        }
        let index = self.find_folder(folder);
        remember(&mut self.last_folder, folder, index);
        index
    }

    fn find_folder(&mut self, folder: &str) -> FolderIndex {
        if let Some(index) = self.folder_index.get(folder) {
            return *index;
        }
        let index = self.tables.folder(PathBuf::from(folder));
        self.folder_index.insert(folder.to_owned(), index);
        if self.folders.len() <= index.0 as usize {
            self.folders.resize(index.0 as usize + 1, String::new());
        }
        self.folders[index.0 as usize] = folder.to_owned();
        index
    }

    fn body(&mut self, make: Option<&str>, model: Option<&str>, serial: Option<&str>) -> BodyIndex {
        self.key.clear();
        if let (Some(make), Some(model)) = (make, model) {
            self.key.push_str(make);
            self.key.push('\0');
            self.key.push_str(model);
            self.key.push('\0');
            self.key.push_str(serial.unwrap_or(""));
        }
        if let Some((last, index)) = &self.last_body
            && *last == self.key
        {
            return *index;
        }
        if let Some(index) = self.body_index.get(self.key.as_str()) {
            let index = *index;
            let key = std::mem::take(&mut self.key);
            remember(&mut self.last_body, &key, index);
            self.key = key;
            return index;
        }
        let camera = make.zip(model).map(|(make, model)| CameraBody {
            make: make.to_owned(),
            model: model.to_owned(),
            serial: serial.map(str::to_owned),
        });
        let index = self.tables.body(camera.as_ref());
        self.bodies = self.bodies.max(index.0 as usize + 1);
        self.body_index.insert(self.key.clone(), index);
        let key = std::mem::take(&mut self.key);
        remember(&mut self.last_body, &key, index);
        self.key = key;
        index
    }

    fn lens(&mut self, lens: Option<&str>) -> Option<u32> {
        let lens = lens?;
        if let Some((last, index)) = &self.last_lens
            && last == lens
        {
            return Some(*index);
        }
        let index = self.find_lens(lens);
        remember(&mut self.last_lens, lens, index);
        Some(index)
    }

    fn find_lens(&mut self, lens: &str) -> u32 {
        if let Some(index) = self.lens_index.get(lens) {
            return *index;
        }
        let index = self.lenses.len() as u32;
        self.lenses.push(lens.to_owned());
        self.lens_index.insert(lens.to_owned(), index);
        index
    }

    fn place(&mut self, place: Option<&str>) -> Option<u32> {
        let place = place?;
        if let Some((last, index)) = &self.last_place
            && last == place
        {
            return Some(*index);
        }
        let index = self.find_place(place);
        remember(&mut self.last_place, place, index);
        Some(index)
    }

    fn find_place(&mut self, place: &str) -> u32 {
        if let Some(index) = self.place_index.get(place) {
            return *index;
        }
        let index = self.places.len() as u32;
        self.places.push(place.to_owned());
        self.place_index.insert(place.to_owned(), index);
        index
    }
}

/// Remember `value` as the last asked for, with what it was, reusing the slot's string.
fn remember<T: Copy>(slot: &mut Option<(String, T)>, value: &str, index: T) {
    match slot {
        Some((last, at)) => {
            last.clear();
            last.push_str(value);
            *at = index;
        }
        None => *slot = Some((value.to_owned(), index)),
    }
}

/// A source's items, ready to filter, order and count: `facts` in any order, and each item's
/// [`Extra`] found by its identity.
pub(super) struct Candidates {
    pub over_files: bool,
    /// Every item, ascending; `extras` is aligned with it.
    keys: Vec<ViewItem>,
    extras: Vec<Extra>,
    /// Where each item is in `keys`, by its row less the first item's, [`NOWHERE`] for a row that
    /// is no item; empty until [`Self::index`], and for a source whose rows are too sparse for it.
    at: Vec<u32>,
    /// Aligned with `keys` as read; views reorder them.
    pub facts: Vec<FrameFacts>,
    pub names: Names,
    /// The active HDR stacks the source holds.
    pub stacks: Stacks,
}

/// A row [`Candidates::at`] knows no item of.
const NOWHERE: u32 = u32::MAX;

impl Candidates {
    /// No items yet, with room for `capacity`.
    pub fn new(over_files: bool, names: Names, capacity: usize) -> Self {
        Self {
            over_files,
            keys: Vec::with_capacity(capacity),
            extras: Vec::with_capacity(capacity),
            at: Vec::new(),
            facts: Vec::with_capacity(capacity),
            names,
            stacks: Stacks::default(),
        }
    }

    /// Add an item, which follows every one added before it.
    pub fn push(&mut self, fact: FrameFacts, extra: Extra) {
        self.keys.push(fact.item);
        self.extras.push(extra);
        self.facts.push(fact);
    }

    /// Every item's [`Extra`], in the order of the items.
    pub fn extras(&self) -> &[Extra] {
        &self.extras
    }

    /// Index the items by row, once they are all read: an evaluation asks for each item's facts
    /// several times in view order, and a search of 100,000 items each time is most of its cost.
    /// Rows spread over more than four times as many numbers as there are items are searched.
    pub fn index(&mut self) {
        let row = |item: ViewItem| match item {
            ViewItem::File(file) => Some(file.0),
            ViewItem::Photo(row) if !self.over_files => Some(row.0),
            _ => None,
        };
        let rows = self.keys.iter().map_while(|item| row(*item));
        let (Some(first), Some(last)) = (rows.clone().next(), rows.clone().last()) else {
            return;
        };
        let span = last.saturating_sub(first).saturating_add(1);
        if span > 4 * self.keys.len() as i64 {
            return;
        }
        let mut at = vec![NOWHERE; span as usize];
        for (index, row) in rows.enumerate() {
            at[(row - first) as usize] = index as u32;
        }
        self.at = at;
    }

    /// Add the provenance rows a view's expanded stacks show: originals no source item is. Every
    /// such item sorts after every file and photograph, so they keep the items in order.
    pub fn push_inputs(&mut self, mut inputs: Vec<(ViewItem, Extra)>) {
        inputs.sort_unstable_by_key(|(item, _)| *item);
        for (item, extra) in inputs {
            debug_assert!(self.keys.last().is_none_or(|last| *last < item));
            self.keys.push(item);
            self.extras.push(extra);
        }
    }

    /// The facts of the item `item`, which is one of these.
    pub fn extra(&self, item: ViewItem) -> &Extra {
        &self.extras[self.position(item)]
    }

    pub fn extra_mut(&mut self, item: ViewItem) -> &mut Extra {
        let position = self.position(item);
        &mut self.extras[position]
    }

    fn position(&self, item: ViewItem) -> usize {
        if let (Some(ViewItem::File(FileId(first))), ViewItem::File(FileId(row)))
        | (Some(ViewItem::Photo(AssetRowId(first))), ViewItem::Photo(AssetRowId(row))) =
            (self.keys.first(), item)
            && let Some(at) = self.at.get(row.wrapping_sub(*first) as usize)
            && self.keys.get(*at as usize) == Some(&item)
        {
            return *at as usize;
        }
        self.keys
            .binary_search(&item)
            .expect("a candidate's facts belong to one of its items")
    }

    /// Keep the items `keep` accepts. Only before `facts` are reordered, while they are aligned
    /// with the items.
    fn retain(&mut self, mut keep: impl FnMut(&FrameFacts, &Extra) -> bool) {
        debug_assert!(
            self.facts
                .iter()
                .zip(&self.keys)
                .all(|(fact, key)| fact.item == *key)
        );
        let mask: Vec<bool> = self
            .facts
            .iter()
            .zip(&self.extras)
            .map(|(fact, extra)| keep(fact, extra))
            .collect();
        let mut kept = mask.iter();
        self.keys.retain(|_| *kept.next().expect("aligned"));
        let mut kept = mask.iter();
        self.extras.retain(|_| *kept.next().expect("aligned"));
        let mut kept = mask.iter();
        self.facts.retain(|_| *kept.next().expect("aligned"));
    }
}

/// What reading needs beyond the columns every view reads.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Needs {
    /// Photographs' history: whether each is edited and when it was last edited.
    pub edits: bool,
}

impl Needs {
    pub fn of(filter: &ViewFilter, sort: SortKey) -> Self {
        Self {
            edits: filter.edited.is_some() || sort == SortKey::LastEdited,
        }
    }

    fn with(self, other: Self) -> Self {
        Self {
            edits: self.edits || other.edits,
        }
    }
}

/// How a source is read: the service, the event cache an event source resolves through, the index
/// revision and thresholds it resolves under, and the most items a source may hold.
pub(super) struct Reader<'a> {
    pub service: &'a EditorService,
    pub events: &'a mut EventCache,
    pub index_revision: u64,
    pub thresholds: &'a Thresholds,
    pub limit: usize,
}

/// Work on held photograph metadata in place until a caller needs individual frame
/// records. The reference lives for a single evaluation on the owner. A file's current
/// picks and availability, and a smart collection's own filter, always come first.
pub(super) enum Rows {
    Photos(Arc<facts::Table>),
    Expanded(Box<Candidates>),
}

impl Rows {
    fn expanded(candidates: Candidates) -> Self {
        Self::Expanded(Box::new(candidates))
    }

    pub fn names(&self) -> &Names {
        match self {
            Self::Photos(table) => &table.names,
            Self::Expanded(candidates) => &candidates.names,
        }
    }

    fn unpack(self) -> Candidates {
        match self {
            Self::Photos(table) => table.unpack(false).0,
            Self::Expanded(candidates) => *candidates,
        }
    }
}

/// Read `source`'s items. Refused with `resource-limit` past the reader's limit, and with
/// `validation` for an event, card, catalog folder or collection that does not exist, a folder
/// that is not an absolute path, a collection group, and a smart collection whose stored query is
/// over files or names another smart collection. A smart collection's stored query that names a
/// catalog folder or collection since merged away or deleted finds nothing from it, so the smart
/// collection answers an empty view rather than an error its sources panel would show.
///
/// With them come the active HDR stacks the source holds (`super::stacks`): over files, each
/// stack's result joins the files as a photograph, never Picked.
pub(super) fn read(
    reader: &mut Reader<'_>,
    source: &ViewSource,
    needs: Needs,
) -> Result<Rows, Error> {
    let rows = read_source(reader, source, needs, false)?;
    let mut candidates = if source.over_files() {
        rows.unpack()
    } else {
        let loaded = stacks::load_all(&reader.service.connection)?;
        if loaded.is_empty() && matches!(rows, Rows::Photos(_)) {
            return Ok(rows);
        }
        let mut candidates = rows.unpack();
        if !loaded.is_empty() {
            let keys = &candidates.keys;
            candidates.stacks = stacks::over_photos(loaded, |row| {
                keys.binary_search(&ViewItem::Photo(row)).is_ok()
            });
        }
        candidates
    };
    candidates.index();
    Ok(Rows::expanded(candidates))
}

fn read_source(
    reader: &mut Reader<'_>,
    source: &ViewSource,
    needs: Needs,
    in_smart: bool,
) -> Result<Rows, Error> {
    let now = crate::editor::now_ms();
    match source {
        ViewSource::Event { event_id } => {
            let files = reader.events.files(
                reader.service,
                reader.index_revision,
                reader.thresholds,
                event_id,
            )?;
            read_files(reader, &[FileScope::Ids(&files)])
        }
        ViewSource::Folder { path, subfolders } => {
            let folder = folder_text(path)?;
            read_files(
                reader,
                &[FileScope::Folder {
                    path: &folder,
                    subfolders: *subfolders,
                }],
            )
        }
        ViewSource::Card { volume_id } => {
            let roots = card_roots(reader.service, volume_id.as_str())?;
            let scopes: Vec<_> = roots
                .iter()
                .map(|root| FileScope::Folder {
                    path: root,
                    subfolders: true,
                })
                .collect();
            read_files(reader, &scopes)
        }
        ViewSource::Device { device_id } => {
            let root = device_root(reader.service, *device_id)?;
            read_files(
                reader,
                &[FileScope::Folder {
                    path: &root,
                    subfolders: true,
                }],
            )
        }
        ViewSource::AllPhotographs => read_photos(reader, PhotoScope::All, needs),
        ViewSource::RecentlyDeveloped { days } => read_photos(
            reader,
            PhotoScope::Since(now.saturating_sub(i64::from(*days).saturating_mul(DAY_MS))),
            needs,
        ),
        ViewSource::CatalogFolder {
            folder_id,
            subfolders,
        } => {
            let exists: bool = reader.service.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM catalog_folders WHERE id = ?1)",
                [folder_id.as_str()],
                |row| row.get(0),
            )?;
            if !exists && !in_smart {
                return Err(Error::validation(format!(
                    "unknown catalog folder {folder_id}"
                )));
            }
            read_photos(
                reader,
                PhotoScope::Folder {
                    folder_id,
                    subfolders: *subfolders,
                },
                needs,
            )
        }
        ViewSource::Collection { collection_id } => {
            let (kind, stored) = match collection(reader.service, collection_id) {
                // Named by a smart collection and deleted since: its members are none.
                Err(error) if in_smart && error.kind == crate::ErrorKind::Validation => {
                    return read_photos(reader, PhotoScope::Collection(collection_id), needs);
                }
                found => found?,
            };
            match kind {
                CollectionKind::Collection => {
                    read_photos(reader, PhotoScope::Collection(collection_id), needs)
                }
                CollectionKind::Group => Err(Error::validation(format!(
                    "{collection_id} is a collection group, which holds collections, not photos"
                ))),
                CollectionKind::Smart if in_smart => Err(Error::validation(format!(
                    "a smart collection's query names smart collection {collection_id}; a smart collection may not name another"
                ))),
                CollectionKind::Smart => {
                    let stored = stored.ok_or_else(|| {
                        Error::incompatible(format!(
                            "smart collection {collection_id} has no query"
                        ))
                    })?;
                    if stored.source.over_files() {
                        return Err(Error::validation(format!(
                            "smart collection {collection_id}'s query is over files, not photos"
                        )));
                    }
                    stored.validate()?;
                    let needs = needs.with(Needs::of(&stored.filter, SortKey::CaptureTime));
                    let mut candidates = read_source(reader, &stored.source, needs, true)?.unpack();
                    let filter = Filter::new(&stored.filter, &candidates.names);
                    candidates.retain(|fact, extra| filter.failing(fact, extra) == 0);
                    Ok(Rows::expanded(candidates))
                }
            }
        }
        ViewSource::MissingOriginals => read_photos(reader, PhotoScope::Missing, needs),
        ViewSource::Removed => read_photos(reader, PhotoScope::Removed, needs),
    }
}

/// The files a source over files covers, ascending, reading only their rows' keys.
pub(super) fn source_files(
    service: &EditorService,
    events: &mut EventCache,
    source: &ViewSource,
) -> Result<Vec<FileId>, Error> {
    let (folders, subfolders) = match source {
        ViewSource::Event { event_id } => {
            let revision = super::index_revision(service.index()?.connection())?;
            return events.files(service, revision, &Thresholds::default(), event_id);
        }
        ViewSource::Folder { path, subfolders } => (vec![folder_text(path)?], *subfolders),
        ViewSource::Card { volume_id } => (card_roots(service, volume_id.as_str())?, true),
        ViewSource::Device { device_id } => (vec![device_root(service, *device_id)?], true),
        _ => {
            return Err(Error::validation(
                "the source is over developed photos, not files",
            ));
        }
    };
    let index = service.index()?;
    let mut files = Vec::new();
    for folder in &folders {
        let scope = FileScope::Folder {
            path: folder,
            subfolders,
        };
        let (sql, parameters) = scope.statement("id");
        let mut statement = index.connection().prepare_cached(&sql)?;
        let mut rows = statement.query(rusqlite::params_from_iter(parameters.iter()))?;
        while let Some(row) = rows.next()? {
            files.push(FileId(row.get(0)?));
        }
    }
    files.sort_unstable();
    files.dedup();
    Ok(files)
}

/// A folder on disk as the index stores it: absolute, without `.`, `..` or a trailing separator.
fn folder_text(path: &Path) -> Result<String, Error> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(Error::validation(format!(
            "a folder on disk is named by its absolute path: {}",
            path.display()
        )));
    }
    let normalized: PathBuf = path.components().collect();
    Ok(normalized.to_string_lossy().into_owned())
}

/// The roots the index lists for the card on `volume`; refused when it lists none.
fn card_roots(service: &EditorService, volume: &str) -> Result<Vec<String>, Error> {
    let index = service.index()?;
    let mut statement = index.connection().prepare_cached(
        "SELECT path FROM roots WHERE kind = 'card' AND volume_id = ?1 ORDER BY path",
    )?;
    let roots = statement
        .query_map([volume], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    if roots.is_empty() {
        return Err(Error::validation(format!(
            "no card on volume {volume} is indexed"
        )));
    }
    Ok(roots)
}

/// The stored root of the connected device `key`, which the index must list: browsable from the
/// index whether the device is connected or not.
fn device_root(
    service: &EditorService,
    key: crate::catalog_types::DeviceKey,
) -> Result<String, Error> {
    let root = key.root().to_stored();
    let index = service.index()?;
    let listed: bool = index.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM roots WHERE kind = 'device' AND path = ?1)",
        [&root],
        |row| row.get(0),
    )?;
    if !listed {
        return Err(Error::validation(format!(
            "the device {key} has not been listed"
        )));
    }
    Ok(root)
}

/// A collection's kind and, for a smart collection, its stored query.
fn collection(
    service: &EditorService,
    id: &CollectionId,
) -> Result<(CollectionKind, Option<ViewQuery>), Error> {
    let (kind, query): (String, Option<String>) = service
        .connection
        .query_row(
            "SELECT kind, query_json FROM collections WHERE id = ?1",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| Error::validation(format!("unknown collection {id}")))?;
    let kind = CollectionKind::parse(&kind)
        .ok_or_else(|| Error::incompatible(format!("collection {id}: unknown kind {kind}")))?;
    let query = query
        .map(|query| crate::editor::decode("invalid smart collection query", query))
        .transpose()?;
    Ok((kind, query))
}

// ── Files ────────────────────────────────────────────────────────────────────────────────────

/// Which files of the index to read.
#[derive(Clone, Copy)]
pub(super) enum FileScope<'a> {
    Ids(&'a [FileId]),
    /// The files directly in a folder, or in it and every folder inside it.
    Folder {
        path: &'a str,
        subfolders: bool,
    },
}

impl FileScope<'_> {
    /// The statement reading `columns` of the scope's files in row order, and its parameters.
    pub fn statement(&self, columns: &str) -> (String, Vec<String>) {
        match *self {
            Self::Ids(ids) => (
                format!(
                    "SELECT {columns} FROM files WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY id"
                ),
                vec![json_list(&ids.iter().map(|id| id.0).collect::<Vec<_>>()).unwrap_or_default()],
            ),
            Self::Folder {
                path,
                subfolders: false,
            } => (
                format!("SELECT {columns} FROM files WHERE folder = ?1 ORDER BY id"),
                vec![path.to_owned()],
            ),
            Self::Folder {
                path,
                subfolders: true,
            } => {
                let (lower, upper) = subtree_bounds(path);
                (
                    format!(
                        "SELECT {columns} FROM files WHERE folder = ?1 OR (folder >= ?2 AND folder < ?3) ORDER BY id"
                    ),
                    vec![path.to_owned(), lower, upper],
                )
            }
        }
    }
}

/// The `files` columns [`file_row`] reads, in its order.
pub(super) const FILE_COLUMNS: &str = "id, folder, name, kind, capture_ms, offset_minutes, \
    latitude, longitude, altitude_m, make, model, body_serial, lens, exposure_time_s, f_number, \
    iso, exposure_bias_ev, focal_mm, focal_35mm_mm, path, byte_len";

/// One `files` row of [`FILE_COLUMNS`]: its frame facts, kind, length, lens and place, and its
/// path.
pub(super) struct FileRow {
    pub fact: FrameFacts,
    pub kind: SourceTag,
    pub len: u64,
    pub lens: Option<u32>,
    pub place: Option<u32>,
    pub path: Box<str>,
}

pub(super) fn file_row(
    row: &Row<'_>,
    names: &mut Names,
    places: &dyn PlaceNames,
) -> Result<FileRow, Error> {
    let id: i64 = row.get(0)?;
    let folder = names.folder(text(row, 1)?);
    let name: Box<str> = text(row, 2)?.into();
    let kind = text(row, 3)?;
    let kind = SourceTag::parse(kind)
        .ok_or_else(|| Error::incompatible(format!("index file row {id}: unknown kind {kind}")))?;
    let instant: Option<i64> = row.get(4)?;
    let offset: Option<i16> = row.get(5)?;
    let position = position(row, 6)?;
    let body = names.body(
        optional_text(row, 9)?,
        optional_text(row, 10)?,
        optional_text(row, 11)?,
    );
    let lens = names.lens(optional_text(row, 12)?);
    let exposure = exposure(row, 13)?;
    let place = position
        .as_ref()
        .and_then(|position| places.nearest(position));
    let place = names.place(place.as_deref());
    Ok(FileRow {
        fact: FrameFacts {
            merged: false,
            item: ViewItem::File(FileId(id)),
            folder,
            name,
            instant_ms: instant,
            local_day: instant.map(|instant| local_day(instant, offset)),
            position,
            body,
            exposure,
        },
        kind,
        len: row.get::<_, i64>(20)?.max(0) as u64,
        lens,
        place,
        path: text(row, 19)?.into(),
    })
}

/// The files `key`'s statements read, each once, and each one's path: what the index alone says of
/// them, nothing picked, in the catalog or offline yet.
fn read_file_rows(
    connection: &rusqlite::Connection,
    key: &facts::Key,
    limit: usize,
) -> Result<(Candidates, Vec<Box<str>>), Error> {
    let places = places();
    let mut names = Names::default();
    let mut read: Vec<(FrameFacts, Extra, Box<str>)> = Vec::new();
    for (sql, parameters) in &key.read {
        let mut statement = connection.prepare_cached(sql)?;
        let mut rows = statement.query(rusqlite::params_from_iter(parameters.iter()))?;
        while let Some(row) = rows.next()? {
            if read.len() == limit {
                return Err(too_many(limit));
            }
            let file = file_row(row, &mut names, places)?;
            read.push((
                file.fact,
                Extra {
                    kind: file.kind,
                    len: Some(file.len),
                    lens: file.lens,
                    place: file.place,
                    picked: false,
                    in_catalog: false,
                    edited: false,
                    developed_ms: 0,
                    last_edited_ms: 0,
                    availability: FileAvailability::Available,
                    decided: false,
                },
                file.path,
            ));
        }
    }
    if key.read.len() > 1 {
        read.sort_unstable_by_key(|(fact, _, _)| fact.item);
        read.dedup_by_key(|(fact, _, _)| fact.item);
    }
    let mut candidates = Candidates::new(true, names, read.len());
    let mut paths = Vec::with_capacity(read.len());
    for (fact, extra, path) in read {
        candidates.push(fact, extra);
        paths.push(path);
    }
    Ok((candidates, paths))
}

/// Read the files of `scopes`, each once, and what the catalog and the index say about them.
fn read_files(reader: &mut Reader<'_>, scopes: &[FileScope<'_>]) -> Result<Rows, Error> {
    let service = reader.service;
    let index = service.index()?;
    let connection = index.connection();
    let key = facts::Key {
        read: scopes
            .iter()
            .map(|scope| scope.statement(FILE_COLUMNS))
            .collect(),
        at: (reader.index_revision, 0),
        edits: false,
    };
    let (mut candidates, paths) = match reader.events.facts.get(true, &key) {
        Some(held) if held.len() > reader.limit => return Err(too_many(reader.limit)),
        Some(held) => held.unpack(true),
        None => {
            let read = read_file_rows(connection, &key, reader.limit)?;
            reader.events.facts.keep(key, &read.0, &read.1);
            read
        }
    };
    let names = &candidates.names;
    // Offline roots, by folder.
    let offline: Vec<String> = connection
        .prepare_cached("SELECT path FROM roots WHERE offline = 1")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let folder_offline: Vec<bool> = names
        .folders
        .iter()
        .map(|folder| offline.iter().any(|root| within(folder, root)))
        .collect();
    // A card's folders, whose files may be in the catalog as their copies.
    let cards = copied::card_roots(connection)?;
    let folder_card: Vec<bool> = names
        .folders
        .iter()
        .map(|folder| cards.iter().any(|root| within(folder, root)))
        .collect();
    drop(index);
    // Picks and developed originals in the source's folders, one range query each per subtree.
    let mut picked = HashSet::new();
    let mut developed = HashSet::new();
    let mut picks = service
        .connection
        .prepare_cached("SELECT path FROM picks WHERE path >= ?1 AND path < ?2")?;
    let mut originals = service.connection.prepare_cached(
        "SELECT canonical_locator FROM assets
         WHERE canonical_locator >= ?1 AND canonical_locator < ?2 AND removed_ms IS NULL",
    )?;
    let folders = outermost(&names.folders);
    for folder in &folders {
        let (lower, upper) = subtree_bounds(folder);
        for path in picks.query_map([&lower, &upper], |row| row.get::<_, String>(0))? {
            picked.insert(path?);
        }
        for path in originals.query_map([&lower, &upper], |row| row.get::<_, String>(0))? {
            developed.insert(path?);
        }
    }
    // The active stacks claiming a path of the source's folders, and the source's files that are
    // their originals.
    let claimed = stacks::claimed(&service.connection, &folders)?;
    drop(folders);
    drop(picks);
    drop(originals);
    let mut inputs: HashMap<String, ViewItem> = HashMap::new();
    // A card's files no photograph names, matched to the photographs made of their copies.
    let wanted: Vec<copied::CopyKey> = candidates
        .facts
        .iter()
        .zip(&candidates.extras)
        .zip(&paths)
        .filter(|((fact, extra), path)| {
            folder_card[fact.folder.0 as usize]
                && extra.len.is_some()
                && !developed.contains(&***path)
        })
        .map(|((fact, extra), _)| copied::key(&fact.name, extra.len.unwrap_or(0), fact.instant_ms))
        .collect();
    let copies = copied::photographs(&service.connection, &wanted)?;
    drop(wanted);
    for ((fact, extra), path) in candidates
        .facts
        .iter()
        .zip(&mut candidates.extras)
        .zip(paths)
    {
        extra.picked = picked.contains(&*path);
        extra.in_catalog = developed.contains(&*path)
            || (folder_card[fact.folder.0 as usize]
                && copies.contains_key(&copied::key(
                    &fact.name,
                    extra.len.unwrap_or(0),
                    fact.instant_ms,
                )));
        if folder_offline[fact.folder.0 as usize] {
            extra.availability = FileAvailability::Offline;
        }
        if claimed.contains_key(&*path) {
            inputs.insert(path.into(), fact.item);
        }
    }
    if !inputs.is_empty() {
        let mut merges: Vec<_> = inputs
            .keys()
            .filter_map(|path| claimed.get(path).cloned())
            .collect();
        merges.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        merges.dedup();
        let loaded = stacks::load(&service.connection, &merges)?;
        let results = json_list(&stacks::results(&loaded))?;
        append_photos(
            reader,
            PhotoScope::Rows(&results),
            Needs::default(),
            &mut candidates,
        )?;
        candidates.stacks = stacks::over_files(loaded, &inputs);
    }
    Ok(Rows::expanded(candidates))
}

/// The folders of `folders` that no other of them contains, so one range query each covers every
/// one of them.
fn outermost(folders: &[String]) -> Vec<&str> {
    let mut sorted: Vec<&str> = folders.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let mut kept: Vec<&str> = Vec::new();
    // Sorted, a folder follows every folder that contains it, though not always directly: `/a/b-x`
    // sorts between `/a/b` and `/a/b/c`.
    for folder in sorted {
        if !kept.iter().any(|outer| within(folder, outer)) {
            kept.push(folder);
        }
    }
    kept
}

// ── Photographs ──────────────────────────────────────────────────────────────────────────────

/// Which developed photographs to read.
enum PhotoScope<'a> {
    /// Every photograph but the removed.
    All,
    /// Those developed at or after this instant, but the removed.
    Since(i64),
    Folder {
        folder_id: &'a CatalogFolderId,
        subfolders: bool,
    },
    Collection(&'a CollectionId),
    /// Those whose original is not available, but the removed.
    Missing,
    Removed,
    /// These rows (a JSON array), but the removed: HDR results a view of files shows.
    Rows(&'a str),
}

impl PhotoScope<'_> {
    /// What names this scope among the sources whose facts are held; none for one whose rows move
    /// with the clock, and for the few rows of a view of files.
    fn key(&self) -> Option<String> {
        Some(match self {
            Self::All => "all".into(),
            Self::Folder {
                folder_id,
                subfolders,
            } => format!("folder {folder_id} subfolders={subfolders}"),
            Self::Collection(collection) => format!("collection {collection}"),
            Self::Missing => "missing".into(),
            Self::Removed => "removed".into(),
            Self::Since(_) | Self::Rows(_) => return None,
        })
    }

    /// A leading common table expression, the condition on `assets a`, and the one parameter.
    fn condition(&self) -> (&'static str, &'static str, Option<Box<dyn ToSql + '_>>) {
        match self {
            Self::All => ("", "a.removed_ms IS NULL", None),
            Self::Since(since) => (
                "",
                "a.removed_ms IS NULL AND a.developed_ms >= ?1",
                Some(Box::new(*since)),
            ),
            Self::Folder {
                folder_id,
                subfolders: false,
            } => (
                "",
                "a.removed_ms IS NULL AND a.catalog_folder_id = ?1",
                Some(Box::new(folder_id.as_str())),
            ),
            Self::Folder {
                folder_id,
                subfolders: true,
            } => (
                "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION SELECT f.id FROM catalog_folders f JOIN tree t ON f.parent_id = t.id) ",
                "a.removed_ms IS NULL AND a.catalog_folder_id IN (SELECT id FROM tree)",
                Some(Box::new(folder_id.as_str())),
            ),
            Self::Collection(collection) => (
                "",
                "a.removed_ms IS NULL AND a.row_id IN (SELECT asset_row FROM collection_members WHERE collection_id = ?1)",
                Some(Box::new(collection.as_str())),
            ),
            Self::Missing => (
                "",
                "a.removed_ms IS NULL AND a.availability <> 'available'",
                None,
            ),
            Self::Removed => ("", "a.removed_ms IS NOT NULL", None),
            Self::Rows(rows) => (
                "",
                "a.removed_ms IS NULL AND a.row_id IN (SELECT value FROM json_each(?1))",
                Some(Box::new(*rows)),
            ),
        }
    }
}

/// A photograph's newest history entry after its Original, or none: whether it is edited and when.
const LAST_EDIT: &str =
    "(SELECT MAX(e.timestamp_ms) FROM entries e WHERE e.asset_id = a.id AND e.sequence > 0)";

fn read_photos(
    reader: &mut Reader<'_>,
    scope: PhotoScope<'_>,
    needs: Needs,
) -> Result<Rows, Error> {
    let Some(source) = scope.key() else {
        let mut candidates = Candidates::new(false, Names::default(), 0);
        append_photos(reader, scope, needs, &mut candidates)?;
        return Ok(Rows::expanded(candidates));
    };
    let key = facts::Key {
        read: vec![(source, Vec::new())],
        edits: needs.edits,
        at: facts::written(&reader.service.connection)?,
    };
    if needs.edits && matches!(scope, PhotoScope::All) {
        reader
            .events
            .facts
            .add_edits(&key, &reader.service.connection)?;
    }
    if let Some(held) = reader.events.facts.get(false, &key) {
        if held.len() > reader.limit {
            return Err(too_many(reader.limit));
        }
        return Ok(Rows::Photos(held));
    }
    let mut candidates = Candidates::new(false, Names::default(), 0);
    append_photos(reader, scope, needs, &mut candidates)?;
    reader.events.facts.keep(key, &candidates, &[]);
    Ok(Rows::expanded(candidates))
}

/// Read the photographs of `scope` into `candidates`, after its items: every photograph sorts after
/// every file, so a view of files takes its HDR results this way too.
fn append_photos(
    reader: &mut Reader<'_>,
    scope: PhotoScope<'_>,
    needs: Needs,
    candidates: &mut Candidates,
) -> Result<(), Error> {
    let (with, condition, parameter) = scope.condition();
    let edits = if needs.edits { LAST_EDIT } else { "NULL" };
    let sql = format!(
        "{with}SELECT a.row_id, a.source_folder, a.file_name, a.source_kind, a.availability,
             a.developed_ms, c.capture_ms, c.offset_minutes, c.latitude, c.longitude, c.altitude_m,
             c.make, c.model, c.body_serial, c.lens, c.exposure_time_s, c.f_number, c.iso,
             c.exposure_bias_ev, c.focal_mm, c.focal_35mm_mm, c.place, {edits}
         FROM assets a LEFT JOIN capture c ON c.asset_row = a.row_id
         WHERE {condition} ORDER BY a.row_id"
    );
    let parameters: Vec<&dyn ToSql> = parameter.iter().map(|value| value.as_ref()).collect();
    // Counted first, so each list is allocated once at its size: a list grown by doubling frees
    // every smaller one on the way, and an evaluation of 100,000 photographs would leave tens of
    // megabytes of freed blocks for the allocator to keep each time.
    let count: i64 = reader
        .service
        .connection
        .prepare_cached(&format!(
            "{with}SELECT count(*) FROM assets a WHERE {condition}"
        ))?
        .query_row(parameters.as_slice(), |row| row.get(0))?;
    let capacity = usize::try_from(count).unwrap_or(0).min(reader.limit);
    let mut statement = reader.service.connection.prepare_cached(&sql)?;
    let mut rows = statement.query(parameters.as_slice())?;
    candidates.keys.reserve_exact(capacity);
    candidates.extras.reserve_exact(capacity);
    candidates.facts.reserve_exact(capacity);
    while let Some(row) = rows.next()? {
        if candidates.keys.len() == reader.limit {
            return Err(too_many(reader.limit));
        }
        let names = &mut candidates.names;
        let row_id: i64 = row.get(0)?;
        let folder = names.folder(text(row, 1)?);
        let name: Box<str> = text(row, 2)?.into();
        let kind = text(row, 3)?;
        let kind = SourceTag::parse(kind).ok_or_else(|| {
            Error::incompatible(format!("photo row {row_id}: unknown kind {kind}"))
        })?;
        let availability = text(row, 4)?;
        let availability = FileAvailability::parse(availability).ok_or_else(|| {
            Error::incompatible(format!(
                "photo row {row_id}: unknown availability {availability}"
            ))
        })?;
        let developed_ms: i64 = row.get(5)?;
        let instant: Option<i64> = row.get(6)?;
        let offset: Option<i16> = row.get(7)?;
        let position = position(row, 8)?;
        let body = names.body(
            optional_text(row, 11)?,
            optional_text(row, 12)?,
            optional_text(row, 13)?,
        );
        let lens = names.lens(optional_text(row, 14)?);
        let exposure = exposure(row, 15)?;
        let place = names.place(optional_text(row, 21)?);
        let last_edit: Option<i64> = row.get(22)?;
        let item = ViewItem::Photo(AssetRowId(row_id));
        let extra = Extra {
            kind,
            len: None,
            lens,
            place,
            picked: false,
            in_catalog: true,
            edited: last_edit.is_some(),
            developed_ms,
            last_edited_ms: last_edit.unwrap_or(developed_ms),
            availability,
            decided: false,
        };
        let fact = FrameFacts {
            merged: kind == SourceTag::Derived,
            item,
            folder,
            name,
            instant_ms: instant,
            local_day: instant.map(|instant| local_day(instant, offset)),
            position,
            body,
            exposure,
        };
        candidates.push(fact, extra);
    }
    Ok(())
}

// ── Columns ──────────────────────────────────────────────────────────────────────────────────

fn too_many(limit: usize) -> Error {
    Error::resource_limit(format!(
        "the source holds more than the {limit} items a view may hold"
    ))
}

fn text<'r>(row: &'r Row<'_>, index: usize) -> Result<&'r str, Error> {
    optional_text(row, index)?
        .ok_or_else(|| Error::incompatible(format!("a stored row has no value in column {index}")))
}

fn optional_text<'r>(row: &'r Row<'_>, index: usize) -> Result<Option<&'r str>, Error> {
    match row.get_ref(index)? {
        ValueRef::Null => Ok(None),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map(Some)
            .map_err(|_| Error::incompatible(format!("column {index} is not UTF-8 text"))),
        _ => Err(Error::incompatible(format!("column {index} is not text"))),
    }
}

/// A position from latitude, longitude and altitude at `first`, `first + 1` and `first + 2`.
pub(super) fn position(row: &Row<'_>, first: usize) -> Result<Option<GeoPosition>, Error> {
    let lat: Option<f64> = row.get(first)?;
    let lon: Option<f64> = row.get(first + 1)?;
    let alt_m: Option<f64> = row.get(first + 2)?;
    Ok(lat
        .zip(lon)
        .map(|(lat, lon)| GeoPosition { lat, lon, alt_m }))
}

/// An exposure from its six columns from `first`: time, f-number, ISO, bias, focal length and its
/// 35 mm equivalent.
pub(super) fn exposure(row: &Row<'_>, first: usize) -> Result<Exposure, Error> {
    Ok(Exposure {
        time_s: row.get(first)?,
        f_number: row.get(first + 1)?,
        iso: row.get(first + 2)?,
        bias_ev: row.get(first + 3)?,
        focal_mm: row.get(first + 4)?,
        focal_35mm_mm: row.get(first + 5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browse_outermost_folders_cover_their_subfolders_once() {
        let folders: Vec<String> = ["/a/b/c", "/a/b", "/a/b-x", "/d", "/a/b/c/e"]
            .map(String::from)
            .to_vec();
        assert_eq!(outermost(&folders), ["/a/b", "/a/b-x", "/d"]);
    }

    #[test]
    fn browse_a_folder_is_named_absolutely() {
        assert_eq!(folder_text(Path::new("/a/b/")).unwrap(), "/a/b");
        assert_eq!(folder_text(Path::new("/a/./b")).unwrap(), "/a/b");
        assert!(folder_text(Path::new("a/b")).is_err());
        assert!(folder_text(Path::new("/a/../b")).is_err());
    }
}
