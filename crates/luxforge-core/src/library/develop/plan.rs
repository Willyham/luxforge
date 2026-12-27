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
use super::{
    copy,
    filing::{Destination, made_from},
    frames::{self, Frames, unlisted_item},
};
use crate::{
    Error,
    catalog_types::{
        CatalogFolderId, DevelopInto, DevelopPlan, EventId, EventSpan, FileLocation, FolderChoice,
        FrameFacts, Grouping, LocalDay, MAX_LIBRARY_NAME, MomentId, NoProbe, PlannedEvent,
        RemovableKind, RemovablePicks, Thresholds, ViewItem, Volume, VolumeId,
    },
    editor::library_rows,
    index::volume_of,
    library::{availability::mounted, targets::NamedFile},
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
    /// Where it is, as a pick names it: its path, or its locator on a connected device.
    pub path: FileLocation,
    /// The event it is in: an index into [`Plan::events`].
    pub event: usize,
    /// The burst or bracket it is a frame of, which its photograph records.
    pub moment: Option<MomentId>,
    /// The removable volume it is on, when it is on one: a card, or a connected device.
    pub removable: Option<VolumeId>,
    /// Files of its name and length in indexed folders on other, fixed volumes: the copies a card's
    /// or device's pick may be developed from, once one proves to hold its bytes. Only for a
    /// removable file.
    pub copies: Vec<PathBuf>,
    /// The label of its volume, when its file is not there because that volume is not connected:
    /// a card that is not mounted, or a device that is not connected or is locked.
    pub offline: Option<String>,
    /// Its length, when it is there: the file's, or what the index lists for a device's.
    pub bytes: u64,
    /// The modification time the index lists for a device's file, which its copy is given; a
    /// file on disk gives its own as it is copied.
    pub modified_ns: Option<i64>,
    /// The camera-local day the index says it was captured on, which names the folder a copy of
    /// it is planned for; its Develop reads the day from its header.
    pub day: Option<LocalDay>,
    /// The camera's JPEG beside a RAW file on removable media, when the plan does not hold that
    /// JPEG itself: a Develop that copies the RAW file copies it too.
    pub pair: Option<PairedJpeg>,
}

/// The JPEG of a RAW+JPEG pair, which is copied with its RAW file and not developed.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PairedJpeg {
    pub path: FileLocation,
    pub bytes: u64,
    /// As [`PlannedFile::modified_ns`].
    pub modified_ns: Option<i64>,
}

impl PlannedFile {
    /// Whether it is on a connected camera or phone, which has no path: it is developed only
    /// from a copy.
    pub(crate) fn on_device(&self) -> bool {
        self.path.device().is_some()
    }

    /// The bytes a copy of it takes: its own and its paired JPEG's.
    pub(crate) fn copy_bytes(&self) -> u64 {
        self.bytes + self.pair.as_ref().map_or(0, |pair| pair.bytes)
    }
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

impl Plan {
    /// What `pick.plan` answers. `originals` is the folder a copying Develop would copy into, when
    /// the host has one, which each removable group's `copy_to` is under.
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
                                kind: if volume.is_device() {
                                    RemovableKind::Device
                                } else {
                                    RemovableKind::Card
                                },
                                count: 0,
                                with_copy: 0,
                                bytes: 0,
                                with_copy_bytes: 0,
                                copy_to: Vec::new(),
                            });
                            removable.len() - 1
                        }
                    };
                    let group = &mut removable[at];
                    group.count += 1;
                    group.bytes += file.copy_bytes();
                    if !file.copies.is_empty() {
                        group.with_copy += 1;
                        group.with_copy_bytes += file.copy_bytes();
                    }
                    if let Some(originals) = originals {
                        let folder = copy::folder(originals, file.day);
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

/// A location as the index's folder tables and frames key it: its stored text. A device file's
/// is its locator's, which names nothing on a file system and is only ever compared.
fn key(location: &FileLocation) -> PathBuf {
    PathBuf::from(location.text().into_owned())
}

/// Plan developing `files`, reading the catalog, the index and one stat per file on disk: the
/// files by event and moment, each event's proposed folder, and each file's volume, removability,
/// copies and whether it is offline. A file on a device is planned from the index alone — nothing
/// is asked of the device — and is there when its device is one of `devices`, those connected and
/// unlocked now. The volumes it saw are kept in `volumes`, by identity.
pub(crate) fn plan(
    catalog: &Connection,
    index: &Connection,
    files: Vec<NamedFile>,
    volumes: &mut HashMap<VolumeId, Volume>,
    devices: &[Volume],
) -> Result<Plan, Error> {
    // Every file the index lists in the planned files' folders, and the unlisted ones themselves.
    let mut folders = Vec::new();
    let mut unlisted = Vec::new();
    let mut items = Vec::with_capacity(files.len());
    for file in &files {
        match file.file_id {
            Some(id) => {
                folders.push(key(&file.path.parent()));
                items.push(ViewItem::File(id));
            }
            None => {
                items.push(unlisted_item(unlisted.len()));
                unlisted.push(key(&file.path));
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
            unlisted.push(key(&files[at].path));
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
    // Each RAW file's paired JPEG, by the RAW file's item, and the items the plan holds.
    let jpeg_of: HashMap<ViewItem, usize> = organize::pairs(&frames.frames, |frame| {
        frames.kinds.get(&frame.item).copied()
    })
    .into_iter()
    .map(|(raw, jpeg)| (frames.frames[raw].item, jpeg))
    .collect();
    let planned: HashSet<ViewItem> = items.iter().copied().collect();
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
        devices,
        folders: HashMap::new(),
    };
    let mut plan = Plan {
        files: Vec::with_capacity(files.len()),
        events: Vec::new(),
    };
    let mut named: Vec<Option<NamedFile>> = files.into_iter().map(Some).collect();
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
        match frames.frames[frame_of[&items[file]]].local_day {
            Some(day) => {
                if let Err(at) = event.days.binary_search(&day) {
                    event.days.insert(at, day);
                }
            }
            None => event.undated += 1,
        }
        let named = named[file].take().expect("each file is planned once");
        let frame = &frames.frames[frame_of[&items[file]]];
        let pair = jpeg_of
            .get(&items[file])
            .map(|&jpeg| &frames.frames[jpeg])
            .filter(|jpeg| !planned.contains(&jpeg.item))
            .map(|jpeg| FileLocation::from(frames.path(jpeg)));
        let resolved = resolver.file(index, &indexed, named, plan.events.len() - 1, pair)?;
        let moment = moments.get(&items[file]).cloned();
        plan.files.push(PlannedFile {
            moment,
            day: frame.local_day,
            ..resolved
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

/// The parent folder of a path.
pub(crate) fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new(""))
}

/// What a plan reads of volumes, each once: the catalog's record of a volume by identity, and
/// the volume a folder is on now.
struct Resolver<'a> {
    catalog: &'a Connection,
    volumes: &'a mut HashMap<VolumeId, Volume>,
    /// The devices connected and unlocked now.
    devices: &'a [Volume],
    folders: HashMap<PathBuf, Option<Volume>>,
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
        file: NamedFile,
        event: usize,
        pair: Option<FileLocation>,
    ) -> Result<PlannedFile, Error> {
        let path = match &file.path {
            FileLocation::Disk(path) => path.clone(),
            FileLocation::Device(_) => return self.device_file(index, indexed, file, event, pair),
        };
        let found = path.metadata().ok().filter(|metadata| metadata.is_file());
        let present = found.is_some();
        let recorded_id = match &file.volume_id {
            Some(id) => Some(id.clone()),
            None => library_rows::pick_at(self.catalog, &file.path)?.map(|pick| pick.volume_id),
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
        let copies = match (&removable, &file.signature, path.file_name()) {
            (Some(volume), Some(signature), Some(name)) => self.copies(
                index,
                indexed,
                &name.to_string_lossy(),
                Some(&path),
                signature.len,
                volume,
            )?,
            _ => Vec::new(),
        };
        // Only a removable file's JPEG is copied with it, so only it is looked at.
        let pair = pair.filter(|_| removable.is_some()).and_then(|pair| {
            let found = pair.disk()?.metadata().ok()?;
            let bytes = Some(found.len()).filter(|_| found.is_file())?;
            Some(PairedJpeg {
                path: pair,
                bytes,
                modified_ns: None,
            })
        });
        Ok(PlannedFile {
            path: file.path,
            event,
            moment: None,
            removable,
            copies,
            offline,
            bytes: found.map_or(0, |found| found.len()),
            modified_ns: None,
            day: None,
            pair,
        })
    }

    /// One file of the plan on a device, from the index and the catalog alone: its volume is its
    /// device's, removable; it is there when the device is connected and unlocked now, and is
    /// otherwise offline, under the name the catalog recorded for the device; its length and
    /// modification time are what the index lists, or what its pick recorded; and its copies and
    /// its paired JPEG, also a file of the device, are found as a card's are.
    fn device_file(
        &mut self,
        index: &Connection,
        indexed: &[PathBuf],
        file: NamedFile,
        event: usize,
        pair: Option<FileLocation>,
    ) -> Result<PlannedFile, Error> {
        let Some(device) = file.path.device().map(|locator| locator.device().clone()) else {
            return Err(Error::internal("a device file has a locator"));
        };
        let connected = self.devices.iter().find(|volume| volume.id == device);
        let offline = match connected {
            Some(volume) => {
                // The name the device has now, over the one it was recorded with.
                self.volumes.insert(device.clone(), volume.clone());
                None
            }
            None => Some(
                self.recorded(&device)?
                    .map_or_else(|| device.to_string(), |volume| volume.label),
            ),
        };
        let signature = match file.signature {
            Some(signature) => Some(signature),
            None => library_rows::pick_at(self.catalog, &file.path)?.map(|pick| pick.signature),
        };
        let removable = offline.is_none().then(|| device.clone());
        let copies = match (&removable, &signature, file.path.file_name()) {
            (Some(volume), Some(signature), Some(name)) => {
                self.copies(index, indexed, &name, None, signature.len, volume)?
            }
            _ => Vec::new(),
        };
        let pair = match pair.filter(|_| removable.is_some()) {
            Some(pair) => index
                .prepare_cached("SELECT byte_len, modified_ns FROM files WHERE path = ?1")?
                .query_row([pair.text()], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })
                .optional()?
                .map(|(bytes, modified_ns)| PairedJpeg {
                    path: pair,
                    bytes: bytes.max(0) as u64,
                    modified_ns: Some(modified_ns),
                }),
            None => None,
        };
        Ok(PlannedFile {
            path: file.path,
            event,
            moment: None,
            removable,
            copies,
            bytes: signature
                .filter(|_| offline.is_none())
                .map_or(0, |signature| signature.len),
            modified_ns: signature.map(|signature| signature.modified_ns),
            offline,
            day: None,
            pair,
        })
    }

    /// The files the index lists with the name `name` and the length `len`, in an indexed folder,
    /// on a volume other than `volume` that is not removable, and not the file `at` itself: a
    /// card's or a device's copies. One indexed query (`files_by_name_and_length`).
    fn copies(
        &mut self,
        index: &Connection,
        indexed: &[PathBuf],
        name: &str,
        at: Option<&Path>,
        len: u64,
        volume: &VolumeId,
    ) -> Result<Vec<PathBuf>, Error> {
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
            // A file of that name and length on a connected device is no copy on disk.
            let FileLocation::Disk(copy) = FileLocation::stored(&copy) else {
                continue;
            };
            let Ok(on) = VolumeId::parse(on) else {
                continue;
            };
            if at == Some(copy.as_path())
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
