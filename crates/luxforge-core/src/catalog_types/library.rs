//! The library: picks, catalog folders, collections, the journal of library changes, developing
//! picks, availability and resolving missing originals, removal and batch jobs.
//!
//! Every pick and clear, folder and collection change, Develop, relink, removal and indexed-folder
//! change is one **library change**: a numbered journal row naming the actor, request, method and a
//! label, with each item's value before and after (`library_changes`, `library_change_rows`), at
//! most [`MAX_LIBRARY_BATCH`] items, never split silently. Library changes sit beside each
//! photograph's history, never inside it.
use super::{
    CatalogFolderId, CollectionId, EventId, FileId, FilePlace, FileSignature, LibraryChangeSeq,
    MergeId, ViewQuery, VolumeId,
};
use crate::{AssetId, Error, JobId, MutationOutcome};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// The most items one library change covers: provisionally 50,000, to be set by measuring the owner
/// transaction. A larger request is refused with `resource-limit`.
pub const MAX_LIBRARY_BATCH: usize = 50_000;
/// The longest catalog folder or collection name, in characters, after trimming.
pub const MAX_LIBRARY_NAME: usize = 128;
/// The most changes one `library.journal` page answers.
pub const MAX_JOURNAL_PAGE: usize = 500;
/// The most picks one `pick.list` page answers.
pub const MAX_PICK_PAGE: usize = 5000;

/// A picked file (`picks`): kept by path and signature with who picked it and when, until it is
/// developed or cleared, so a culling session survives a crash or a restart. A picked file whose
/// signature changes keeps its pick and loses its cached previews. A pick on a connected device's
/// file is kept at its device place (`device:<id>/<path>`), which is never a path on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub path: FilePlace,
    pub signature: FileSignature,
    pub volume_id: VolumeId,
    pub actor: String,
    pub request_id: String,
    pub picked_ms: i64,
    /// The file's row in the index when it has one, for a client that holds a view; answers only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<FileId>,
}

/// What a library method acts on: files by path or index row, photographs by identity, or the
/// items selected in the calling session's view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Targets {
    /// Files by place: absolute paths, or a connected device's `device:<id>/<path>`.
    Paths {
        paths: Vec<FilePlace>,
    },
    Files {
        file_ids: Vec<FileId>,
    },
    Assets {
        asset_ids: Vec<AssetId>,
    },
    /// The session's selection in its current view; refused when the view is stale.
    Selection,
}

impl Targets {
    /// How many items the request names, or none for the selection, whose size the owner knows.
    pub fn len(&self) -> Option<usize> {
        match self {
            Self::Paths { paths } => Some(paths.len()),
            Self::Files { file_ids } => Some(file_ids.len()),
            Self::Assets { asset_ids } => Some(asset_ids.len()),
            Self::Selection => None,
        }
    }

    /// Whether the request names nothing (never the selection).
    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// Refuse an empty list and one over [`MAX_LIBRARY_BATCH`].
    pub fn check(&self) -> Result<(), Error> {
        match self.len() {
            Some(0) => Err(Error::validation("targets name nothing")),
            Some(count) if count > MAX_LIBRARY_BATCH => Err(Error::resource_limit(format!(
                "{count} targets exceed the {MAX_LIBRARY_BATCH} a library change covers"
            ))),
            _ => Ok(()),
        }
    }
}

/// The files of a connected device `device.sync`, or of a card `card.sync`, copies in place of all
/// of them: files by index
/// row, exactly those; or the rows selected in the calling session's view, or every row its filter
/// leaves in it, each RAW file with the JPEG of its RAW+JPEG pair unless the view's filter keeps
/// RAW files only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SyncTargets {
    Files { file_ids: Vec<FileId> },
    Selection,
    View,
}

/// One library change as the journal lists it (`library_changes`). `undone_by` is not stored: it is
/// the change whose `undoes` names this one, if any.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryChange {
    pub sequence: LibraryChangeSeq,
    pub actor: String,
    pub request_id: String,
    pub method: String,
    /// What a person reads: "Picked L1003206.DNG", "Added 5 to Portfolio › Landscapes",
    /// "Developed 18".
    pub label: String,
    pub time_ms: i64,
    pub item_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoes: Option<LibraryChangeSeq>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redoes: Option<LibraryChangeSeq>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone_by: Option<LibraryChangeSeq>,
}

/// What one row of a library change touched (`library_change_rows.item_kind` and `item_key`), and
/// what its `before` and `after` values hold, `null` meaning absent:
///
/// | Kind | Key | Value |
/// | --- | --- | --- |
/// | `pick` | the file's path | the [`Pick`], without its `file_id` |
/// | `asset-folder` | the asset | [`AssetFolderValue`] `{folder_id}` |
/// | `asset-removal` | the asset | [`AssetRemovalValue`] `{removed_ms}`, `null` while not removed |
/// | `asset-source` | the asset | [`AssetSourceValue`] `{locator, source_folder, volume_id, file_identity}` |
/// | `catalog-folder` | the folder | [`FolderValue`], the [`CatalogFolder`] without its counts |
/// | `collection` | the collection | [`CollectionValue`], the [`Collection`] without its count |
/// | `membership` | `collection-…/asset-…` | [`MembershipValue`] `{added_ms}` |
/// | `indexed-folder` | the folder's path | the [`IndexedFolder`](super::IndexedFolder) |
/// | `developed-asset` | the asset | [`DevelopedAssetValue`] `{path}` of the file it was developed from; a Develop's undo sends it back |
/// | `merge-stack` | the merge | [`MergeStackValue`](super::MergeStackValue) `{state}`: `active`, `removed` or `undone`; `null` once Empty Removed deleted it |
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum LibraryItem {
    Pick {
        path: FilePlace,
    },
    AssetFolder {
        asset_id: AssetId,
    },
    AssetRemoval {
        asset_id: AssetId,
    },
    AssetSource {
        asset_id: AssetId,
    },
    CatalogFolder {
        folder_id: CatalogFolderId,
    },
    Collection {
        collection_id: CollectionId,
    },
    Membership {
        collection_id: CollectionId,
        asset_id: AssetId,
    },
    IndexedFolder {
        path: PathBuf,
    },
    DevelopedAsset {
        asset_id: AssetId,
    },
    MergeStack {
        merge_id: MergeId,
    },
}

impl LibraryItem {
    /// Every `item_kind` the journal stores, in the order the table documents them.
    pub const KINDS: [&'static str; 10] = [
        "pick",
        "asset-folder",
        "asset-removal",
        "asset-source",
        "catalog-folder",
        "collection",
        "membership",
        "indexed-folder",
        "developed-asset",
        "merge-stack",
    ];

    /// The row's `item_kind`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Pick { .. } => "pick",
            Self::AssetFolder { .. } => "asset-folder",
            Self::AssetRemoval { .. } => "asset-removal",
            Self::AssetSource { .. } => "asset-source",
            Self::CatalogFolder { .. } => "catalog-folder",
            Self::Collection { .. } => "collection",
            Self::Membership { .. } => "membership",
            Self::IndexedFolder { .. } => "indexed-folder",
            Self::DevelopedAsset { .. } => "developed-asset",
            Self::MergeStack { .. } => "merge-stack",
        }
    }

    /// The row's `item_key`: what an intervening change to the same item is found by.
    pub fn key(&self) -> String {
        match self {
            Self::Pick { path } => path.to_stored(),
            Self::IndexedFolder { path } => path.to_string_lossy().into(),
            Self::AssetFolder { asset_id }
            | Self::AssetRemoval { asset_id }
            | Self::AssetSource { asset_id }
            | Self::DevelopedAsset { asset_id } => asset_id.to_string(),
            Self::CatalogFolder { folder_id } => folder_id.to_string(),
            Self::Collection { collection_id } => collection_id.to_string(),
            Self::Membership {
                collection_id,
                asset_id,
            } => format!("{collection_id}/{asset_id}"),
            Self::MergeStack { merge_id } => merge_id.to_string(),
        }
    }

    /// The item a stored row names, refused when the kind or key is not one this build writes.
    pub fn from_row(kind: &str, key: &str) -> Result<Self, Error> {
        let path = || PathBuf::from(key);
        Ok(match kind {
            "pick" => Self::Pick {
                path: FilePlace::from_stored(key),
            },
            "indexed-folder" => Self::IndexedFolder { path: path() },
            "asset-folder" => Self::AssetFolder {
                asset_id: AssetId::parse(key)?,
            },
            "asset-removal" => Self::AssetRemoval {
                asset_id: AssetId::parse(key)?,
            },
            "asset-source" => Self::AssetSource {
                asset_id: AssetId::parse(key)?,
            },
            "developed-asset" => Self::DevelopedAsset {
                asset_id: AssetId::parse(key)?,
            },
            "catalog-folder" => Self::CatalogFolder {
                folder_id: CatalogFolderId::parse(key)?,
            },
            "collection" => Self::Collection {
                collection_id: CollectionId::parse(key)?,
            },
            "merge-stack" => Self::MergeStack {
                merge_id: MergeId::parse(key)?,
            },
            "membership" => {
                let (collection, asset) = key
                    .split_once('/')
                    .ok_or_else(|| Error::incompatible("a membership key names no asset"))?;
                Self::Membership {
                    collection_id: CollectionId::parse(collection)?,
                    asset_id: AssetId::parse(asset)?,
                }
            }
            other => {
                return Err(Error::incompatible(format!(
                    "library item kind {other} is not supported"
                )));
            }
        })
    }
}

/// An `asset-folder` row's value: the catalog folder a photograph is in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetFolderValue {
    pub folder_id: CatalogFolderId,
}

/// An `asset-removal` row's value: when a photograph was removed; absent while it is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRemovalValue {
    pub removed_ms: i64,
}

/// An `asset-source` row's value: where the catalog looks for a photograph's original. The source
/// root and file name follow from the locator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetSourceValue {
    pub locator: PathBuf,
    /// The folder on disk the photograph was developed from, or relinked into.
    pub source_folder: PathBuf,
    pub volume_id: VolumeId,
    /// The file's identity as the catalog records it (`assets.file_identity`).
    pub file_identity: String,
}

/// A `catalog-folder` row's value: the [`CatalogFolder`] without its counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderValue {
    pub id: CatalogFolderId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<CatalogFolderId>,
    pub created_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<EventSpan>,
}

impl From<CatalogFolder> for FolderValue {
    fn from(folder: CatalogFolder) -> Self {
        Self {
            id: folder.id,
            name: folder.name,
            parent_id: folder.parent_id,
            created_ms: folder.created_ms,
            event: folder.event,
        }
    }
}

impl From<FolderValue> for CatalogFolder {
    fn from(folder: FolderValue) -> Self {
        Self {
            id: folder.id,
            name: folder.name,
            parent_id: folder.parent_id,
            created_ms: folder.created_ms,
            event: folder.event,
            count: 0,
            year: None,
        }
    }
}

/// A `collection` row's value: the [`Collection`] without its count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionValue {
    pub id: CollectionId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<CollectionId>,
    pub kind: CollectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<ViewQuery>,
    pub created_ms: i64,
}

impl From<Collection> for CollectionValue {
    fn from(collection: Collection) -> Self {
        Self {
            id: collection.id,
            name: collection.name,
            parent_id: collection.parent_id,
            kind: collection.kind,
            query: collection.query,
            created_ms: collection.created_ms,
        }
    }
}

impl From<CollectionValue> for Collection {
    fn from(collection: CollectionValue) -> Self {
        Self {
            id: collection.id,
            name: collection.name,
            parent_id: collection.parent_id,
            kind: collection.kind,
            query: collection.query,
            created_ms: collection.created_ms,
            count: None,
        }
    }
}

/// A `membership` row's value: when the photograph joined the collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MembershipValue {
    pub added_ms: i64,
}

/// A `developed-asset` row's value: the file a photograph was developed from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopedAssetValue {
    pub path: PathBuf,
}

/// One item of a library change with its value before and after (`null` for absent), exactly as
/// undo restores it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryChangeRow {
    pub item: LibraryItem,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

/// What every library mutation answers: whether it changed anything, the change it recorded, how
/// many items it touched, and whether this is a retry's answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryAnswer {
    pub outcome: MutationOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<LibraryChangeSeq>,
    pub items: u32,
    pub deduplicated: bool,
}

/// What `library.journal` answers: changes after the cursor, oldest first, and the cursor that
/// continues it when the page is full.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryJournal {
    pub changes: Vec<LibraryChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_after: Option<LibraryChangeSeq>,
}

/// What `library.inspect` answers: one change with every row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryChangeDetail {
    pub change: LibraryChange,
    pub rows: Vec<LibraryChangeRow>,
}

/// Where a developed photograph's original is, as last observed (`assets.availability`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileAvailability {
    /// At its locator, with its recorded signature.
    #[default]
    Available,
    /// Its volume is not mounted.
    Offline,
    /// Its volume is mounted and the file is not at its locator.
    Missing,
    /// A file is at its locator but it is not the recorded one.
    Changed,
}

impl FileAvailability {
    pub const ALL: [Self; 4] = [Self::Available, Self::Offline, Self::Missing, Self::Changed];

    /// The value as the catalog stores it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Offline => "offline",
            Self::Missing => "missing",
            Self::Changed => "changed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }
}

/// One photograph's availability and when it was checked, as `source.check` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AvailabilityRow {
    pub asset_id: AssetId,
    pub availability: FileAvailability,
    pub checked_ms: i64,
}

/// The event span a catalog folder was made from (`catalog_folders.event_*`), so a later pick from
/// the same event finds the folder: the event's first and last capture instants and its identity
/// then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSpan {
    pub start_ms: i64,
    pub end_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<EventId>,
}

/// A catalog folder (`catalog_folders`). Names are unique among siblings, ignoring case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogFolder {
    pub id: CatalogFolderId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<CatalogFolderId>,
    pub created_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<EventSpan>,
    /// Photographs directly in it, removed ones excepted; answers only.
    #[serde(default)]
    pub count: u32,
    /// The capture year of its earliest photograph, which the sources panel groups folders by;
    /// answers only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
}

/// What `folder.list` answers: every catalog folder, parents before children.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogFolders {
    pub folders: Vec<CatalogFolder>,
}

/// What a collection row is (`collections.kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollectionKind {
    /// A set of photographs a person adds to and removes from.
    Collection,
    /// A saved [`ViewQuery`] over photographs, which may not refer to another smart collection.
    Smart,
    /// A group that holds collections, smart collections and groups, and no photographs.
    Group,
}

impl CollectionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Collection => "collection",
            Self::Smart => "smart",
            Self::Group => "group",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Collection, Self::Smart, Self::Group]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

/// A collection, smart collection or group (`collections`). Names are unique among siblings,
/// ignoring case; only a group has children, and only a plain collection has members.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collection {
    pub id: CollectionId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<CollectionId>,
    pub kind: CollectionKind,
    /// Present exactly for a smart collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<ViewQuery>,
    pub created_ms: i64,
    /// Members of a plain collection; answers only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
}

/// What `collection.list` answers: every collection and group, parents before children.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collections {
    pub collections: Vec<Collection>,
}

/// The catalog folder an event's picks are developed into, each photograph resolved by its own
/// camera-local capture day as it is developed: a place, an existing folder, or a new one with
/// this name (and parent).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum FolderChoice {
    /// Year › place › day: the top-level folder named after its capture day's year ("2026"), the
    /// folder `name` in it, and the day's folder in that ("12 Sep"); a photograph with no capture
    /// time goes to the top-level "Undated", then `name`. Each folder is found by its name among
    /// its siblings, ignoring case, or made.
    Place { name: String },
    /// That folder; with `days`, the folder of a photograph's capture day inside it ("12 Sep"),
    /// and the folder itself for one with no capture time.
    Existing {
        folder_id: CatalogFolderId,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        days: bool,
    },
    New {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_id: Option<CatalogFolderId>,
    },
}

/// Where one event's picks go (`pick.develop`'s `into`). Picks in no event (a single opened file)
/// name no event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopInto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<EventId>,
    pub folder: FolderChoice,
}

/// What holds removable picks: a card (a removable volume) or a connected device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemovableKind {
    /// A removable volume, mounted: a memory card in a reader, or a camera that mounts as one.
    Card,
    /// A camera or phone connected by cable, read over its connection.
    Device,
}

/// Picks on a removable volume or a connected device: how many, and how many have a file of the
/// same name and size in an indexed folder (a copied card), which the develop job confirms by
/// fingerprint before using it;
/// the bytes copying them to the originals folder writes (with the JPEGs of RAW+JPEG pairs) and the
/// dated folders those copies would fill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovablePicks {
    pub volume_id: VolumeId,
    pub label: String,
    pub kind: RemovableKind,
    pub count: u32,
    pub with_copy: u32,
    pub bytes: u64,
    /// `<originals>/<YYYY>/<YYYY-MM-DD>` per capture day, and `<originals>/Undated`, ascending;
    /// empty when there is no originals folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copy_to: Vec<PathBuf>,
}

/// One event's share of a Develop, as `pick.plan` proposes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<EventId>,
    /// The event's name ("Konstanz · 12–13 Sep").
    pub name: String,
    pub count: u32,
    /// The proposal: the folder an earlier Develop of the same event made, with day folders in
    /// it, or the event's place (its place, else the user-named folder on disk that names it,
    /// else "Unknown place"); for an undated event, the folder the newest photograph developed
    /// from its folder on disk is in, or a place named after that folder.
    pub folder: FolderChoice,
    /// The proposed existing folder's name, for the confirmation to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    /// The distinct camera-local capture days of its picks, ascending: the day folders a place
    /// or `days` choice files them in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<super::LocalDay>,
    /// How many of its picks have no capture time the index knows.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub undated: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removable: Vec<RemovablePicks>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// What `pick.plan` answers: what a Develop of these picks would do, per event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopPlan {
    pub events: Vec<PlannedEvent>,
    pub count: u32,
    /// Picks whose file is offline, which a Develop waits for.
    pub offline: u32,
}

/// How one pick became a photograph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DevelopOutcome {
    /// A new photograph.
    Created,
    /// Its bytes are already a photograph's: linked, not duplicated.
    Linked,
    /// A photograph whose original was missing is relinked to it, the fingerprint matching.
    Relinked,
}

/// One developed pick, in a `pick.develop` job's result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopedPick {
    /// The pick: a path on disk, or a connected device's file by its locator.
    pub path: FilePlace,
    /// The file actually used: a verified copy in an indexed folder instead of a card's file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<PathBuf>,
    /// The copy in the originals folder the photograph was made of, when a card's pick was copied
    /// there (or its bytes found there already).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_to: Option<PathBuf>,
    pub asset_id: AssetId,
    pub outcome: DevelopOutcome,
    /// The catalog folder the photograph is in after the Develop: the one it was filed in, or a
    /// linked or relinked photograph's own.
    pub folder_id: CatalogFolderId,
    /// The catalog folder its choice named, which Develop holds after it: the place or existing
    /// folder whose day folder it was filed in ("2026 › Konstanz" over "12 Sep"), else
    /// `folder_id`.
    pub chosen_folder_id: CatalogFolderId,
}

/// One pick a Develop did not bring in, with the refusal's code and words; it stays picked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemFailure {
    /// The pick: a path on disk, or a connected device's file by its locator.
    pub path: FilePlace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<AssetId>,
    pub code: String,
    pub message: String,
}

/// A `pick.develop` job's result: what it committed, in batches, and what it did not; a cancelled
/// job keeps what it committed and reports the rest as not done.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopReport {
    pub developed: Vec<DevelopedPick>,
    pub failed: Vec<ItemFailure>,
    /// The library changes its batches recorded.
    pub changes: Vec<LibraryChangeSeq>,
}

/// Why a group of photographs is missing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MissingReason {
    /// The volume is not connected: connecting it resolves the group.
    VolumeOffline { label: String },
    /// The folder is gone from its volume.
    FolderGone,
    /// The folder is there and these files are not.
    FilesGone,
    /// Files are at the locators but they are not the recorded ones.
    Changed,
}

/// A catalog folder as another answer names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderRef {
    pub id: CatalogFolderId,
    pub name: String,
}

/// One group of `source.missing`: the photographs developed from one folder on disk whose
/// originals are not where they were.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingGroup {
    pub source_folder: PathBuf,
    pub volume_id: VolumeId,
    pub count: u32,
    /// The catalog folders its photographs are in now.
    pub catalog_folders: Vec<FolderRef>,
    pub reason: MissingReason,
}

/// What `source.missing` answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingOriginals {
    pub groups: Vec<MissingGroup>,
    pub count: u32,
}

/// What a search found for one photograph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum FindResult {
    /// The same bytes, verified by fingerprint.
    Found {
        path: PathBuf,
    },
    /// A file of the same name whose bytes differ: left as it was.
    DifferentBytes {
        path: PathBuf,
    },
    /// Several files with the same bytes, to choose between.
    SeveralIdentical {
        paths: Vec<PathBuf>,
    },
    NotFound,
    /// The same bytes, but another photograph already points at that file: reported, never taken.
    Claimed {
        path: PathBuf,
        by: AssetId,
    },
    /// Still checking.
    Checking,
}

/// One photograph's row in a `source.find` job's result. (Not `deny_unknown_fields`, which serde
/// does not support beside `flatten`.)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindRow {
    pub asset_id: AssetId,
    pub file_name: String,
    #[serde(flatten)]
    pub result: FindResult,
}

/// A `source.find` job's result, and its progress's partial answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindReport {
    pub rows: Vec<FindRow>,
}

/// One verified pair `source.relink` commits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelinkPair {
    pub asset_id: AssetId,
    pub path: PathBuf,
}

/// One photograph a batch job left out, and why; the rest are done exactly as N single calls would.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchSkip {
    pub asset_id: AssetId,
    pub code: String,
    pub reason: String,
    /// For a photograph skipped `stale-unacknowledged`: the entry the export would have written,
    /// which an acknowledgement names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<crate::EntryId>,
    /// For a photograph skipped `stale-unacknowledged`: its stale frozen patches with their
    /// reasons, which an acknowledgement names exactly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale: Vec<crate::StaleCorrection>,
}

/// A photograph a batch settings set was applied to without some of its settings, and which: the
/// settings `edit.apply-settings` reports skipped because they do not apply to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchSettingsSkipped {
    pub asset_id: AssetId,
    pub settings: Vec<crate::SkippedSetting>,
}

/// A file a batch export wrote: the photograph, the file, and the renderer that rendered it, as
/// `export.write`'s result names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchWritten {
    pub asset_id: AssetId,
    pub path: PathBuf,
    pub renderer: super::RenderedBy,
    /// The quality the file was encoded at, a size limit's choice included; none for a TIFF.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
}

/// A `batch.apply-settings` or `batch.export` job's result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchReport {
    /// The photographs done: each its own history entry, or its own exported file.
    pub done: Vec<AssetId>,
    /// The files a batch export wrote, in the order it wrote them, each with its renderer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub written: Vec<BatchWritten>,
    pub skipped: Vec<BatchSkip>,
    /// Photographs done without some of the set's settings, with those settings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings_skipped: Vec<BatchSettingsSkipped>,
}

/// What `pick.list` answers: picks in path order after the cursor, and the cursor that continues
/// it when the page is full.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PickPage {
    pub picks: Vec<Pick>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_after: Option<FilePlace>,
}

/// What `folder.create` answers: the change and the folder it made. `deduplicated` repeats the
/// change's, at the top level where the owner marks every retried answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderAnswer {
    pub change: LibraryAnswer,
    pub folder: CatalogFolder,
    #[serde(default)]
    pub deduplicated: bool,
}

/// What `collection.create` and `collection.create-smart` answer: the change and the collection.
/// `deduplicated` repeats the change's, at the top level where the owner marks every retried
/// answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionAnswer {
    pub change: LibraryAnswer,
    pub collection: Collection,
    #[serde(default)]
    pub deduplicated: bool,
}

/// What `catalog.empty-removed` answers: how many removed photographs' records it deleted, how many
/// of them were saved merges' results (their provenance and stacks deleted with them; never their
/// originals), and how many removed photographs past its bound ([`MAX_LIBRARY_BATCH`] a call) are
/// left for another call. It is not a library change: nothing it deletes can be restored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyRemovedAnswer {
    pub outcome: MutationOutcome,
    pub deleted: u32,
    pub merges: u32,
    pub remaining: u32,
    pub deduplicated: bool,
}

/// A `source.check` job's result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AvailabilityReport {
    pub rows: Vec<AvailabilityRow>,
}

/// How `source.missing` groups photographs: by the folder on disk each was developed from, the one
/// grouping there is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MissingGrouping {
    #[default]
    SourceFolder,
}

/// What a method that starts a job answers at once: the job to read with `job.read` and cancel
/// with `job.cancel`, and whether this is a retry's answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobStarted {
    pub job_id: JobId,
    pub status: crate::JobStatus,
    #[serde(default)]
    pub deduplicated: bool,
}

/// Counts `catalog.info` reports: the sizes of the Catalog sources (All photographs, Recently
/// developed, Missing originals, Removed) and of the tables behind the rest.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogCounts {
    /// Photographs not removed: All photographs.
    pub photographs: u64,
    /// Photographs developed in the last [`DEFAULT_RECENT_DAYS`](super::DEFAULT_RECENT_DAYS)
    /// days, not removed: Recently developed.
    pub recently_developed: u64,
    pub removed: u64,
    /// Removed photographs that are saved merges' results, undone or removed: what emptying
    /// Removed would discard with no undo to restore them.
    pub removed_merges: u64,
    /// Photographs not removed whose original was last seen offline, missing or changed.
    pub unavailable: u64,
    pub folders: u64,
    pub collections: u64,
    pub picks: u64,
    pub indexed_folders: u64,
    pub library_changes: u64,
}

/// A cache directory's size, for `catalog.info`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheSize {
    pub path: PathBuf,
    pub bytes: u64,
    pub files: u64,
}

/// What `catalog.info` answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogInfo {
    pub path: PathBuf,
    pub catalog_id: String,
    pub format: i64,
    pub index_format: i64,
    pub counts: CatalogCounts,
    /// The index database, and the files it lists; zero before the index is first used.
    pub index: CacheSize,
    /// The preview cache: the bytes and files its rows record.
    pub previews: CacheSize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_library_item_round_trips_through_its_row() {
        let asset = AssetId::new();
        let collection = CollectionId::new();
        let items = [
            LibraryItem::Pick {
                path: "/card/DSC_0001.NEF".into(),
            },
            LibraryItem::AssetFolder {
                asset_id: asset.clone(),
            },
            LibraryItem::AssetRemoval {
                asset_id: asset.clone(),
            },
            LibraryItem::AssetSource {
                asset_id: asset.clone(),
            },
            LibraryItem::CatalogFolder {
                folder_id: CatalogFolderId::new(),
            },
            LibraryItem::Collection {
                collection_id: collection.clone(),
            },
            LibraryItem::Membership {
                collection_id: collection,
                asset_id: asset.clone(),
            },
            LibraryItem::IndexedFolder {
                path: "/Users/a/Pictures".into(),
            },
            LibraryItem::DevelopedAsset { asset_id: asset },
            LibraryItem::MergeStack {
                merge_id: MergeId::new(),
            },
        ];
        for (item, kind) in items.iter().zip(LibraryItem::KINDS) {
            assert_eq!(item.kind(), kind);
            assert_eq!(&LibraryItem::from_row(kind, &item.key()).unwrap(), item);
            assert_eq!(serde_json::to_value(item).unwrap()["kind"], kind);
        }
        assert!(LibraryItem::from_row("rating", "x").is_err());
    }

    #[test]
    fn targets_refuse_nothing_and_too_much() {
        assert!(
            Targets::Paths { paths: vec![] }.check().is_err(),
            "an empty list names nothing"
        );
        let many = Targets::Files {
            file_ids: vec![FileId(1); MAX_LIBRARY_BATCH + 1],
        };
        assert_eq!(
            many.check().unwrap_err().kind,
            crate::ErrorKind::ResourceLimit
        );
        Targets::Selection.check().unwrap();
        let parsed: Targets =
            serde_json::from_value(json!({"kind": "files", "file_ids": [3, 4]})).unwrap();
        assert_eq!(parsed.len(), Some(2));
    }

    #[test]
    fn a_find_row_reads_flat() {
        let row = FindRow {
            asset_id: AssetId::new(),
            file_name: "L1003206.DNG".into(),
            result: FindResult::Found {
                path: "/Volumes/Photos SSD/2026/L1003206.DNG".into(),
            },
        };
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["result"], "found");
        assert_eq!(serde_json::from_value::<FindRow>(json).unwrap(), row);
        for state in FileAvailability::ALL {
            assert_eq!(FileAvailability::parse(state.as_str()), Some(state));
        }
    }
}
