//! Planning a Develop, on the owner: which event each file is in and which moment, the catalog
//! folder each event is proposed for, which files are on removable media and which have a copy,
//! and which are offline. `pick.plan` answers it; `pick.develop` plans exactly the same way and
//! then takes each event's folder from its `into`.
//!
//! Events and moments are `crate::organize`'s over every file the index lists in the planned
//! files' folders, not over the planned files alone, so an event has the span and identity it has
//! among its own files and a burst or bracket its own frames: a later Develop from the same event
//! finds the folder this one made, and a bracket's developed frames record the moment they share.
//! A file the index does not list is an undated frame of its folder.
//!
//! A pick on a connected camera or phone is planned as a card's is, from the index's rows of the
//! device's folders (its folders and files named by their stored locator text, which the organizer
//! takes as it takes a folder's path): it is on the device's volume, removable, with the copies in
//! indexed folders its name and length find, and its RAW+JPEG pair's JPEG by the index's row. It
//! is offline while its device is not connected. Nothing on the device is read to plan it.
use super::{
    copy,
    filing::{Destination, made_from},
    frames::{self, Frames, unlisted_item},
};
use crate::{
    Error,
    catalog_types::{
        CatalogFolderId, DEVICE_SCHEME, DevelopInto, DevelopPlan, DeviceKey, EventId, EventSpan,
        FilePlace, FolderChoice, FrameFacts, Grouping, LocalDay, MAX_LIBRARY_NAME, MomentId,
        NoProbe, PlannedEvent, RemovableKind, RemovablePicks, Thresholds, ViewItem, Volume,
        VolumeId,
    },
    editor::library_rows,
    index::volume_of,
    library::{availability::mounted, targets::NamedPlace},
    organize::{self, Gazetteer},
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
};

/// The place a dated event with no place and no user-named folder is proposed for.
pub(crate) const UNKNOWN_PLACE: &str = "Unknown place";

/// What developing some files would do, per event.
#[derive(Debug)]
pub(crate) struct Plan {
    /// The files, event by event, each event's in its order.
    pub files: Vec<PlannedFile>,
    /// The events that hold them, in [`organize::events`]'s order: chronological, undated last.
    pub events: Vec<PlanEvent>,
}

/// One file of a plan.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct PlannedFile {
    /// Its place, as a pick names it: a path on disk, or a connected device's file.
    pub place: FilePlace,
    /// The event it is in: an index into [`Plan::events`].
    pub event: usize,
    /// The burst or bracket it is a frame of, which its photograph records.
    pub moment: Option<MomentId>,
    /// The removable volume it is on, when it is on one: a card's, or a connected device's.
    pub removable: Option<VolumeId>,
    /// Files of its name and length in indexed folders on other, fixed volumes: the copies a card's
    /// pick may be developed from, once one proves to hold its bytes. Only for a removable file.
    pub copies: Vec<PathBuf>,
    /// The label of its volume, when its file is not there because that volume is not connected.
    pub offline: Option<String>,
    /// Its length in bytes, as the index or its pick records it; 0 when neither does.
    pub bytes: u64,
    /// Its modification time as the index or its pick records it, in nanoseconds since the epoch:
    /// what a copy of a device's file keeps.
    pub modified_ns: Option<i64>,
    /// Its camera-local capture day, as the index records it: the dated folder a copy of it
    /// would go into. None when undated or unlisted.
    pub day: Option<LocalDay>,
    /// The camera's JPEG beside a RAW file on removable media, which the RAW file's pick stands
    /// for as a RAW+JPEG pair and which is not itself planned: copied with it.
    pub companion: Option<Companion>,
}

/// The JPEG of a RAW+JPEG pair on removable media, copied with its RAW file's pick.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct Companion {
    pub place: FilePlace,
    /// Its length in bytes.
    pub bytes: u64,
    /// Its modification time, in nanoseconds since the epoch, when the index records it.
    pub modified_ns: Option<i64>,
}

/// One event of a plan and the folder proposed for it.
#[derive(Clone, Debug)]
pub(crate) struct PlanEvent {
    pub id: EventId,
    pub name: String,
    /// Its first and last capture instants and identity; none for an Undated event.
    pub span: Option<EventSpan>,
    /// Its files: a range of [`Plan::files`].
    pub files: Range<usize>,
    /// An existing folder made from it, or its place.
    pub proposal: FolderChoice,
    /// The proposed existing folder's name.
    pub folder_name: Option<String>,
    /// The distinct camera-local days of its files, ascending.
    pub days: Vec<LocalDay>,
    /// How many of its files have no capture time the index knows.
    pub undated: u32,
}

impl PlannedFile {
    /// The bytes copying it to the originals folder writes: its own and its companion's.
    pub(crate) fn copied_bytes(&self) -> u64 {
        self.bytes
            + self
                .companion
                .as_ref()
                .map_or(0, |companion| companion.bytes)
    }
}

impl Plan {
    /// What `pick.plan` answers, with the folders copies into `originals` (when there is an
    /// originals folder) would fill.
    pub(crate) fn answer(
        &self,
        volumes: &HashMap<VolumeId, Volume>,
        originals: Option<&Path>,
    ) -> DevelopPlan {
        let events = self
            .events
            .iter()
            .map(|event| {
                let mut removable: Vec<RemovablePicks> = Vec::new();
                for file in &self.files[event.files.clone()] {
                    let (Some(volume), None) = (&file.removable, &file.offline) else {
                        continue;
                    };
                    let at = match removable
                        .iter()
                        .position(|group| group.volume_id == *volume)
                    {
                        Some(at) => at,
                        None => {
                            removable.push(RemovablePicks {
                                volume_id: volume.clone(),
                                label: volumes.get(volume).map_or_else(
                                    || volume.to_string(),
                                    |known| known.label.clone(),
                                ),
                                kind: match DeviceKey::of_volume(volume) {
                                    Some(_) => RemovableKind::Device,
                                    None => RemovableKind::Card,
                                },
                                count: 0,
                                with_copy: 0,
                                bytes: 0,
                                copy_to: Vec::new(),
                            });
                            removable.len() - 1
                        }
                    };
                    let group = &mut removable[at];
                    group.count += 1;
                    group.with_copy += u32::from(!file.copies.is_empty());
                    group.bytes += file.copied_bytes();
                    if let Some(originals) = originals {
                        let folder = copy::dated_folder(originals, file.day);
                        if let Err(at) = group.copy_to.binary_search(&folder) {
                            group.copy_to.insert(at, folder);
                        }
                    }
                }
                PlannedEvent {
                    event_id: Some(event.id.clone()),
                    name: event.name.clone(),
                    count: event.files.len() as u32,
                    folder: event.proposal.clone(),
                    folder_name: event.folder_name.clone(),
                    days: event.days.clone(),
                    undated: event.undated,
                    removable,
                }
            })
            .collect();
        DevelopPlan {
            events,
            count: self.files.len() as u32,
            offline: self
                .files
                .iter()
                .filter(|file| file.offline.is_some())
                .count() as u32,
        }
    }
}

/// Plan developing `files`, reading the catalog, the index and one stat per file on disk: the
/// files by event and moment, each event's proposed folder, and each file's volume, removability,
/// copies and whether it is offline; a connected device's file is offline unless `connected` says
/// its device is. The volumes it saw are kept in `volumes`, by identity; a volume already there is
/// taken as it is.
pub(crate) fn plan(
    catalog: &Connection,
    index: &Connection,
    files: Vec<NamedPlace>,
    connected: &dyn Fn(DeviceKey) -> bool,
    volumes: &mut HashMap<VolumeId, Volume>,
) -> Result<Plan, Error> {
    // Every file the index lists in the planned files' folders, and the unlisted ones themselves,
    // each named as organizing names it: a path, or a device's stored locator text.
    let mut folders = Vec::new();
    let mut unlisted = Vec::new();
    let mut items = Vec::with_capacity(files.len());
    for file in &files {
        match file.file_id {
            Some(id) => {
                folders.push(parent(&organized(&file.place)).to_path_buf());
                items.push(ViewItem::File(id));
            }
            None => {
                items.push(unlisted_item(unlisted.len()));
                unlisted.push(organized(&file.place));
            }
        }
    }
    let mut frames = frames::frames(index, &folders, &unlisted)?;
    // A listed file its folder's rows did not hold (its row moved since) is an undated frame too.
    let listed: HashSet<ViewItem> = frames.frames.iter().map(|frame| frame.item).collect();
    let missing: Vec<usize> = (0..files.len())
        .filter(|&at| !listed.contains(&items[at]))
        .collect();
    if !missing.is_empty() {
        for at in missing {
            items[at] = unlisted_item(unlisted.len());
            unlisted.push(organized(&files[at].place));
        }
        frames = frames::frames(index, &folders, &unlisted)?;
    }

    let set = organize::events(
        &frames.frames,
        &frames.tables,
        &Thresholds::default(),
        &Gazetteer,
    );
    let moments = moments(&frames);
    // Each RAW file's JPEG of a RAW+JPEG pair, by the RAW file's item.
    let companions = companions_in(&frames);
    let planned_paths: HashSet<FilePlace> = files.iter().map(|file| file.place.clone()).collect();
    // Each frame's event and its position in the events' order.
    let mut placed = vec![(usize::MAX, usize::MAX); frames.frames.len()];
    for (event, group) in set.events.iter().enumerate() {
        let start = group.start as usize;
        for (at, &frame) in set.order[start..start + group.len as usize]
            .iter()
            .enumerate()
        {
            placed[frame as usize] = (event, start + at);
        }
    }
    let frame_of: HashMap<ViewItem, usize> = frames
        .frames
        .iter()
        .enumerate()
        .map(|(at, frame)| (frame.item, at))
        .collect();
    let mut order: Vec<(usize, usize, usize)> = items
        .iter()
        .enumerate()
        .map(|(file, item)| {
            let (event, position) = placed[frame_of[item]];
            (event, position, file)
        })
        .collect();
    order.sort_unstable();

    let indexed: Vec<PathBuf> = catalog
        .prepare_cached("SELECT path FROM indexed_folders")?
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|path| path.map(PathBuf::from))
        .collect::<Result<_, _>>()?;
    let mut resolver = Resolver {
        catalog,
        volumes,
        folders: HashMap::new(),
        connected,
    };
    let mut plan = Plan {
        files: Vec::with_capacity(files.len()),
        events: Vec::new(),
    };
    let mut named: Vec<Option<NamedPlace>> = files.into_iter().map(Some).collect();
    for (event, _, file) in order {
        let group = &set.events[event];
        if plan.events.last().is_none_or(|last| last.id != group.id) {
            let start = plan.files.len();
            let first_folder = frames.tables.folder_path(group.folders[0]).clone();
            let (proposal, folder_name) = propose(catalog, group, &first_folder, &frames)?;
            plan.events.push(PlanEvent {
                id: group.id.clone(),
                name: group.name.clone(),
                span: group
                    .start_ms
                    .zip(group.end_ms)
                    .map(|(start_ms, end_ms)| EventSpan {
                        start_ms,
                        end_ms,
                        event_id: Some(group.id.clone()),
                    }),
                files: start..start,
                proposal,
                folder_name,
                days: Vec::new(),
                undated: 0,
            });
        }
        let event = plan.events.last_mut().expect("its event");
        let day = frames.frames[frame_of[&items[file]]].local_day;
        match day {
            Some(day) => {
                if let Err(at) = event.days.binary_search(&day) {
                    event.days.insert(at, day);
                }
            }
            None => event.undated += 1,
        }
        let named = named[file].take().expect("each file is planned once");
        let companion = companions
            .get(&items[file])
            .filter(|jpeg| !planned_paths.contains(*jpeg))
            .cloned();
        let planned = resolver.file(index, &indexed, named, plan.events.len() - 1, companion)?;
        let moment = moments.get(&items[file]).cloned();
        plan.files.push(PlannedFile {
            moment,
            day,
            ..planned
        });
        plan.events.last_mut().expect("its event").files.end += 1;
    }
    Ok(plan)
}

/// The folder a Develop proposes for `event`. A dated event: the newest catalog folder made from
/// it — whose stored key is its identity, else whose stored span overlaps its span — with day
/// folders in it; otherwise its place ([`place_name`]). An Undated event, which has no span: the
/// folder the newest photograph developed from its folder on disk is in; otherwise a place named
/// after that folder.
fn propose(
    catalog: &Connection,
    event: &crate::catalog_types::EventGroup,
    folder: &Path,
    frames: &Frames,
) -> Result<(FolderChoice, Option<String>), Error> {
    let existing: Option<(String, String)> = match event.start_ms.zip(event.end_ms) {
        Some((start, end)) => {
            let by_key = catalog
                .prepare_cached(
                    "SELECT id, name FROM catalog_folders WHERE event_key = ?1
                     ORDER BY created_ms DESC, id DESC LIMIT 1",
                )?
                .query_row([event.id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?;
            match by_key {
                Some(found) => Some(found),
                None => catalog
                    .prepare_cached(
                        "SELECT id, name FROM catalog_folders
                         WHERE event_start_ms <= ?2 AND event_end_ms >= ?1
                         ORDER BY created_ms DESC, id DESC LIMIT 1",
                    )?
                    .query_row([start, end], |row| Ok((row.get(0)?, row.get(1)?)))
                    .optional()?,
            }
        }
        // Every availability, so the lookup reads `assets_by_availability` four times rather
        // than every photograph.
        None => catalog
            .prepare_cached(
                "SELECT f.id, f.name FROM assets a
                 JOIN catalog_folders f ON f.id = a.catalog_folder_id
                 WHERE a.availability IN ('available', 'offline', 'missing', 'changed')
                     AND a.source_folder = ?1 AND a.removed_ms IS NULL
                 ORDER BY a.developed_ms DESC, a.row_id DESC LIMIT 1",
            )?
            .query_row([folder.to_string_lossy()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?,
    };
    if let Some((id, name)) = existing {
        return Ok((
            FolderChoice::Existing {
                folder_id: CatalogFolderId::parse(id)?,
                days: !event.undated(),
            },
            Some(name),
        ));
    }
    Ok((
        FolderChoice::Place {
            name: place_name(event, folder, frames),
        },
        None,
    ))
}

/// The place a Develop files `event` under when no earlier Develop made its folder: its place
/// ("Konstanz"), else the user-named folder on disk that names it ("Lake"), else "Unknown place".
/// An Undated event's place is the name of the folder on disk its files are in ("From Anna"). As a
/// catalog name keeps it.
pub(crate) fn place_name(
    event: &crate::catalog_types::EventGroup,
    disk_folder: &Path,
    frames: &Frames,
) -> String {
    let named_by_folder = || {
        event
            .folders
            .iter()
            .any(|&folder| {
                organize::user_folder_name(frames.tables.folder_path(folder)).as_deref()
                    == Some(event.label.as_str())
            })
            .then(|| event.label.clone())
    };
    let name = if event.undated() {
        disk_folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    } else {
        event.place.clone().or_else(named_by_folder)
    };
    name.and_then(|name| catalog_name(&name))
        .unwrap_or_else(|| UNKNOWN_PLACE.to_owned())
}

/// `name` as a catalog name keeps it: control characters as spaces, trimmed, at most
/// [`MAX_LIBRARY_NAME`] characters; none when nothing is left.
fn catalog_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let name: String = name.trim().chars().take(MAX_LIBRARY_NAME).collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Every burst's, bracket's and panorama's identity by the items of its frames, over `frames`
/// grouped as a view groups them (day, camera, moment) with the recorded thresholds: a moment is
/// known by its first frame's path and capture instant. A RAW+JPEG pair is grouped as its RAW
/// file, and its JPEG is of the RAW file's moment.
fn moments(frames: &Frames) -> HashMap<ViewItem, MomentId> {
    let paired: HashMap<ViewItem, ViewItem> = organize::pairs(&frames.frames, |frame| {
        frames.kinds.get(&frame.item).copied()
    })
    .into_iter()
    .map(|(raw, jpeg)| (frames.frames[raw].item, frames.frames[jpeg].item))
    .collect();
    let jpegs: HashSet<ViewItem> = paired.values().copied().collect();
    let mut ordered: Vec<FrameFacts> = frames
        .frames
        .iter()
        .filter(|frame| !jpegs.contains(&frame.item))
        .cloned()
        .collect();
    organize::order(
        &mut ordered,
        &frames.tables,
        Grouping::DayCameraMoment,
        false,
    );
    let layout = organize::group(
        &ordered,
        &frames.tables,
        Grouping::DayCameraMoment,
        &Thresholds::default(),
        &NoProbe,
    );
    let mut of = HashMap::new();
    for moment in layout.moments {
        let members = &ordered[moment.start as usize..(moment.start + moment.len) as usize];
        let first = &members[0];
        let id = MomentId::of(&frames.path(first), first.instant_ms.unwrap_or(0));
        for frame in members {
            if let Some(jpeg) = paired.get(&frame.item) {
                of.insert(*jpeg, id.clone());
            }
            of.insert(frame.item, id.clone());
        }
    }
    of
}

/// The JPEG of each RAW+JPEG pair among `frames`, by its RAW file's item.
fn companions_in(frames: &Frames) -> HashMap<ViewItem, FilePlace> {
    organize::pairs(&frames.frames, |frame| {
        frames.kinds.get(&frame.item).copied()
    })
    .into_iter()
    .map(|(raw, jpeg)| {
        (
            frames.frames[raw].item,
            place_of(frames.path(&frames.frames[jpeg])),
        )
    })
    .collect()
}

/// The JPEGs of the RAW+JPEG pairs whose RAW file is among the listed `files`, by the index's rows
/// of their folders.
pub(crate) fn companions(
    index: &Connection,
    files: &[NamedPlace],
) -> Result<Vec<FilePlace>, Error> {
    let folders: Vec<PathBuf> = files
        .iter()
        .map(|file| parent(&organized(&file.place)).to_path_buf())
        .collect();
    let mut companions = companions_in(&frames::frames(index, &folders, &[])?);
    Ok(files
        .iter()
        .filter_map(|file| companions.remove(&ViewItem::File(file.file_id?)))
        .collect())
}

/// The parent folder of a path.
pub(crate) fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new(""))
}

/// A place as organizing names it: a path on disk as it is, a device's file by its stored locator
/// text, as the index's `folder` and `path` columns hold it. Only organizing and the index's
/// columns read it; no filesystem call does.
fn organized(place: &FilePlace) -> PathBuf {
    match place {
        FilePlace::Disk(path) => path.clone(),
        FilePlace::Device(locator) => PathBuf::from(locator.to_stored()),
    }
}

/// A place organizing named ([`organized`]) as the place it is.
fn place_of(path: PathBuf) -> FilePlace {
    match path.to_str() {
        Some(text) if text.starts_with(DEVICE_SCHEME) => FilePlace::from_stored(text),
        _ => FilePlace::Disk(path),
    }
}

/// What a plan reads of volumes, each once: the catalog's record of a volume by identity, and
/// the volume a folder is on now.
struct Resolver<'a> {
    catalog: &'a Connection,
    volumes: &'a mut HashMap<VolumeId, Volume>,
    folders: HashMap<PathBuf, Option<Volume>>,
    /// Whether a device is connected now.
    connected: &'a dyn Fn(DeviceKey) -> bool,
}

impl Resolver<'_> {
    /// The catalog's record of the volume `id`.
    fn recorded(&mut self, id: &VolumeId) -> Result<Option<Volume>, Error> {
        if let Some(volume) = self.volumes.get(id) {
            return Ok(Some(volume.clone()));
        }
        let volume = self
            .catalog
            .prepare_cached(
                "SELECT mount_point, label, removable, platform_id, last_seen_ms FROM volumes
                 WHERE id = ?1",
            )?
            .query_row([id.as_str()], |row| {
                Ok(Volume {
                    id: id.clone(),
                    mount_point: row.get::<_, String>(0)?.into(),
                    label: row.get(1)?,
                    removable: row.get(2)?,
                    platform_id: row.get(3)?,
                    last_seen_ms: row.get(4)?,
                })
            })
            .optional()?;
        if let Some(volume) = &volume {
            self.volumes.insert(id.clone(), volume.clone());
        }
        Ok(volume)
    }

    /// The volume the folder `folder` is on now, when it is there.
    fn mounted_at(&mut self, folder: &Path) -> Option<Volume> {
        let volume = self
            .folders
            .entry(folder.to_path_buf())
            .or_insert_with(|| volume_of(folder, crate::editor::now_ms()).ok())
            .clone();
        if let Some(volume) = &volume {
            self.volumes
                .entry(volume.id.clone())
                .or_insert_with(|| volume.clone());
        }
        volume
    }

    /// One file of the plan in event `event`: its volume, as the index or its pick records it or
    /// as it is mounted now, the catalog's record deciding whether it is removable; whether it is
    /// offline (not there, on a recorded volume that is not mounted); and its copies when it is
    /// on removable media.
    fn file(
        &mut self,
        index: &Connection,
        indexed: &[PathBuf],
        file: NamedPlace,
        event: usize,
        companion: Option<FilePlace>,
    ) -> Result<PlannedFile, Error> {
        let path = match &file.place {
            FilePlace::Disk(path) => path.clone(),
            FilePlace::Device(locator) => {
                let device = locator.device;
                return self.device_file(index, indexed, file, device, event, companion);
            }
        };
        let present = path.metadata().is_ok_and(|metadata| metadata.is_file());
        let recorded_id = match &file.volume_id {
            Some(id) => Some(id.clone()),
            None => library_rows::pick_at(self.catalog, &file.place)?.map(|pick| pick.volume_id),
        };
        let recorded = match &recorded_id {
            Some(id) => self.recorded(id)?,
            None => None,
        };
        let volume = match recorded {
            Some(volume) => Some(volume),
            None if present => self.mounted_at(parent(&path)),
            None => None,
        };
        let offline = match &volume {
            Some(volume) if !present && !mounted(volume) => Some(volume.label.clone()),
            _ => None,
        };
        let removable = volume
            .as_ref()
            .filter(|volume| volume.removable && offline.is_none())
            .map(|volume| volume.id.clone());
        let copies = match (&removable, &file.signature) {
            (Some(volume), Some(signature)) => {
                self.copies(index, indexed, &file.place, signature.len, volume)?
            }
            _ => Vec::new(),
        };
        // A removable RAW file's JPEG, when it is there: one stat.
        let companion = match (&removable, companion) {
            (Some(_), Some(FilePlace::Disk(jpeg))) => jpeg
                .metadata()
                .ok()
                .filter(std::fs::Metadata::is_file)
                .map(|metadata| Companion {
                    bytes: metadata.len(),
                    modified_ns: None,
                    place: FilePlace::Disk(jpeg),
                }),
            _ => None,
        };
        Ok(PlannedFile {
            bytes: file.signature.as_ref().map_or(0, |signature| signature.len),
            modified_ns: file
                .signature
                .as_ref()
                .map(|signature| signature.modified_ns),
            place: file.place,
            event,
            moment: None,
            removable,
            copies,
            offline,
            day: None,
            companion,
        })
    }

    /// One file on the connected device `device` in event `event`: on the device's volume, which
    /// is removable, and offline while the device is not connected; while it is, its copies in
    /// indexed folders and its pair's JPEG, by the index's rows. Nothing on the device is read.
    fn device_file(
        &mut self,
        index: &Connection,
        indexed: &[PathBuf],
        file: NamedPlace,
        device: DeviceKey,
        event: usize,
        companion: Option<FilePlace>,
    ) -> Result<PlannedFile, Error> {
        let volume_id = device.volume_id();
        // The device's volume as the caller gave it or as its picks recorded it, which names it.
        let label = self
            .recorded(&volume_id)?
            .map_or_else(|| format!("the device {device}"), |volume| volume.label);
        let online = (self.connected)(device);
        let (removable, offline) = match online {
            true => (Some(volume_id.clone()), None),
            false => (None, Some(label)),
        };
        let copies = match (online, &file.signature) {
            (true, Some(signature)) => {
                self.copies(index, indexed, &file.place, signature.len, &volume_id)?
            }
            _ => Vec::new(),
        };
        let companion = match (online, companion) {
            (true, Some(jpeg)) => index
                .prepare_cached("SELECT byte_len, modified_ns FROM files WHERE path = ?1")?
                .query_row([jpeg.to_stored()], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?))
                })
                .optional()?
                .map(|(bytes, modified_ns)| Companion {
                    place: jpeg,
                    bytes: bytes.max(0) as u64,
                    modified_ns,
                }),
            _ => None,
        };
        Ok(PlannedFile {
            bytes: file.signature.as_ref().map_or(0, |signature| signature.len),
            modified_ns: file
                .signature
                .as_ref()
                .map(|signature| signature.modified_ns),
            place: file.place,
            event,
            moment: None,
            removable,
            copies,
            offline,
            day: None,
            companion,
        })
    }

    /// The files the index lists with the name and length of the file at `place`, in an indexed
    /// folder, on a volume other than `volume` that is not removable: a card's or a device's
    /// copies. One indexed query (`files_by_name_and_length`).
    fn copies(
        &mut self,
        index: &Connection,
        indexed: &[PathBuf],
        place: &FilePlace,
        len: u64,
        volume: &VolumeId,
    ) -> Result<Vec<PathBuf>, Error> {
        let Some(name) = place.file_name() else {
            return Ok(Vec::new());
        };
        let found: Vec<(String, String)> = index
            .prepare_cached(
                "SELECT path, volume_id FROM files WHERE name = ?1 AND byte_len = ?2 ORDER BY path",
            )?
            .query_map(rusqlite::params![name, len as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<_, _>>()?;
        let mut copies = Vec::new();
        for (copy, on) in found {
            // Only a file on disk is a copy; another device's file never is.
            let FilePlace::Disk(copy) = FilePlace::from_stored(copy) else {
                continue;
            };
            let Ok(on) = VolumeId::parse(on) else {
                continue;
            };
            if place.disk() == Some(copy.as_path())
                || on == *volume
                || !indexed.iter().any(|folder| copy.starts_with(folder))
                || self.recorded(&on)?.is_some_and(|known| known.removable)
            {
                continue;
            }
            copies.push(copy);
        }
        Ok(copies)
    }
}

/// Where each event of `plan` goes: its own `into` entry (by `event_id`), else the entry that
/// names no event, else the plan's proposal. An existing folder must be in the catalog; a place's
/// and a new folder's name follow a folder's rules, and a new folder's name must be free among its
/// siblings. Events given the same existing folder with the same `days`, or the same new folder
/// (the same name, ignoring case, under the same parent) share it, and a new folder records the
/// span of the events it is made from, and their identity when it is made from one. Each event
/// given a place has its own destination, recording its span and identity for the place folder
/// its first batch may make; events of one place share their folders as they are found by name.
/// Answers the destinations and, per event, the index of its destination among them.
pub(crate) fn destinations(
    catalog: &Connection,
    plan: &Plan,
    into: &[DevelopInto],
    now_ms: i64,
) -> Result<(Vec<Destination>, Vec<usize>), Error> {
    let mut by_event: HashMap<&EventId, &FolderChoice> = HashMap::new();
    let mut default = None;
    for entry in into {
        match &entry.event_id {
            None if default.is_some() => {
                return Err(Error::validation(
                    "into names at most one folder with no event_id",
                ));
            }
            None => default = Some(&entry.folder),
            Some(event) => {
                if by_event.insert(event, &entry.folder).is_some() {
                    return Err(Error::validation(format!("into names event {event} twice")));
                }
                if !plan.events.iter().any(|planned| planned.id == *event) {
                    return Err(Error::conflict(format!(
                        "event {event} is not one of these picks' events; plan them again"
                    ))
                    .with_data(json!({"event_id": event})));
                }
            }
        }
    }
    let mut destinations: Vec<Destination> = Vec::new();
    let mut of_event = Vec::with_capacity(plan.events.len());
    for event in &plan.events {
        let choice = by_event
            .get(&event.id)
            .copied()
            .or(default)
            .unwrap_or(&event.proposal);
        let at = match destinations.iter().position(|known| known.shares(choice)) {
            Some(at) => {
                if let Destination::New { events, .. } = &mut destinations[at] {
                    events.push(event.span.clone());
                }
                at
            }
            // A place is each event's own: its folders are found by name as its photographs are
            // filed, so events of one place share them, and a place folder records the event
            // that made it.
            None => {
                let span = made_from(std::slice::from_ref(&event.span));
                destinations.push(Destination::chosen(catalog, choice, span, now_ms)?);
                destinations.len() - 1
            }
        };
        of_event.push(at);
    }
    for destination in &mut destinations {
        if let Destination::New { folder, events } = destination {
            folder.event = made_from(events);
        }
    }
    Ok((destinations, of_event))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SourceTag,
        catalog_types::{Exposure, FileId, FrameTables},
    };

    /// A RAW+JPEG pair is one frame of a moment: a burst of three pairs is a burst of its RAW
    /// files, each JPEG of its RAW file's burst, and a lone pair is no burst at all.
    #[test]
    fn develop_a_raw_and_its_jpeg_are_one_frame_of_a_moment() {
        let t = 1_789_000_000_000;
        let shots = [
            ("DSC_0001", t),
            ("DSC_0002", t + 200),
            ("DSC_0003", t + 400),
            ("DSC_0009", t + 60_000),
        ];
        let mut tables = FrameTables::default();
        let folder = tables.folder(PathBuf::from("/card"));
        let body = tables.body(None);
        let mut frames = Frames {
            frames: Vec::new(),
            tables,
            kinds: HashMap::new(),
        };
        for (name, instant) in shots {
            for (extension, kind) in [("NEF", SourceTag::Raw), ("JPG", SourceTag::Jpeg)] {
                let item = ViewItem::File(FileId(frames.frames.len() as i64 + 1));
                frames.kinds.insert(item, kind);
                frames.frames.push(FrameFacts {
                    item,
                    folder,
                    name: format!("{name}.{extension}").into(),
                    instant_ms: Some(instant),
                    local_day: Some(LocalDay(instant.div_euclid(86_400_000) as i32)),
                    position: None,
                    body,
                    exposure: Exposure::default(),
                    merged: false,
                });
            }
        }
        let of = moments(&frames);
        let burst = MomentId::of(Path::new("/card/DSC_0001.NEF"), t);
        for id in 1..=6 {
            assert_eq!(
                of.get(&ViewItem::File(FileId(id))),
                Some(&burst),
                "file {id}"
            );
        }
        assert_eq!(of.len(), 6, "the lone pair is no burst");
    }
}
