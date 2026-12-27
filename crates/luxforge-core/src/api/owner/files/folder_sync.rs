//! `device.sync` and `card.sync` on the owner (`docs/design/connected-cameras.md`, "Copying
//! everything to a folder", and `docs/design/catalog.md`, "Copying a card to a folder"): the
//! refusals, the folder made ready on the index lane's query thread, and the running `device-sync`
//! and `card-sync` jobs, at most one per device or card, each on a thread of its own running
//! [`crate::folder_sync::FolderSync`]. Their `targets` are resolved here, from the caller's view and
//! the index, to the files they copy. The owner never calls a device, waits on one, or touches the
//! card or the folder. The catalog and the index are not touched: the job's end is announced as one
//! event naming its request and job, and no revision.
use super::{FilesMessage, Owner, absolute, ask, devices};
use crate::{
    Error, JobId, SourceTag,
    activity::ActivitySpec,
    api::{
        ClientId, Origin, announce_once,
        methods::value,
        owner::{Call, views},
    },
    catalog_types::{
        DeviceKey, FileId, FilePlace, JobStarted, SyncReport, SyncTargets, Targets, ViewItem,
        VolumeId,
        api::{CardSyncParams, DeviceSyncParams},
        jobs::{CARD_SYNC, DEVICE_SYNC},
    },
    editor::now_ms,
    folder_sync::{FolderSync, SyncSource, card::CardFiles, device::DeviceFiles},
    index::volumes::card_of,
    jobs::{CatalogOpened, JobControl, Output},
    library::{
        develop::{self, copy},
        targets,
    },
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Component, PathBuf},
    sync::Arc,
    thread::JoinHandle,
};

/// The files a sync copies; `None` copies every file.
type Only = Option<Arc<BTreeSet<String>>>;

/// What a sync copies from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    Device(DeviceKey),
    Card(VolumeId),
}

/// What a request asked to be copied, and where to: the same again is the same job.
#[derive(Clone, Debug)]
struct Asked {
    from: Source,
    folder: PathBuf,
    /// The files its targets came to: paths on the device, or on disk for a card.
    only: Only,
}

/// A sync running on its own thread.
pub(in crate::api::owner) struct Running {
    job_id: JobId,
    asked: Asked,
    /// What the device or card is called.
    label: String,
    control: Arc<JobControl>,
    origin: Origin,
    thread: JoinHandle<()>,
}

impl Running {
    /// Stop as the owner stops: cancelled at its next range, its temporary file removed.
    pub(super) fn stop(self) {
        self.control.cancel("the catalog closed");
        let _ = self.thread.join();
    }
}

/// `device.sync`: refused at once for a relative folder, a device that cannot be read or targets that
/// are not its files, then once the folder cannot be made or written; otherwise the job, or the one
/// already copying the same files of this device to this folder.
pub(in crate::api) fn device_sync(
    owner: &mut Owner,
    call: &Call<'_>,
    params: DeviceSyncParams,
) -> Result<Value, Error> {
    absolute(&params.folder)?;
    devices::ensure(owner);
    let key = params.device_id;
    devices::reachable(owner, key)?;
    let only = match &params.targets {
        Some(targets) => Some(Arc::new(
            named(owner, call.client, targets)?
                .into_iter()
                .map(|place| match place.device() {
                    Some(locator) if locator.device == key => Ok(locator.path.clone()),
                    _ => Err(foreign(&place, &owner.catalog.files.devices.name(key))),
                })
                .collect::<Result<BTreeSet<_>, Error>>()?,
        )),
        None => None,
    };
    let asked = Asked {
        from: Source::Device(key),
        folder: params.folder,
        only,
    };
    if let Some(started) = live(owner, &asked)? {
        return value(started);
    }
    let origin = call.origin.clone();
    ask(owner, move || {
        let ready = copy::preflight_folder("the folder", &asked.folder, 0, None);
        Box::new(move |owner| {
            ready?;
            // Another request may have started one, or the device left, while the folder was made.
            if let Some(started) = live(owner, &asked)? {
                return value(started);
            }
            let (device, label, part_reads) = devices::reachable(owner, key)?;
            let source = DeviceFiles {
                device,
                key,
                part_reads,
            };
            let only = asked.only.clone();
            value(start(owner, asked, label, only, source, origin)?)
        })
    })
}

/// `card.sync`: refused at once for a relative folder and targets that name nothing, then, once the
/// query thread has looked, for a card that is not mounted, targets that are not its files, a folder
/// on the card itself, which is left untouched, and one that cannot be made or written; otherwise
/// the job, or the one already copying the same files of this card to this folder.
pub(in crate::api) fn card_sync(
    owner: &mut Owner,
    call: &Call<'_>,
    params: CardSyncParams,
) -> Result<Value, Error> {
    absolute(&params.folder)?;
    // A folder not made yet could lead anywhere through one.
    if (params.folder.components()).any(|part| part == Component::ParentDir) {
        return Err(Error::validation(format!(
            "{} has a .. part",
            params.folder.display()
        )));
    }
    let files = match &params.targets {
        Some(targets) => Some(
            named(owner, call.client, targets)?
                .into_iter()
                .map(|place| match place {
                    FilePlace::Disk(path) => Ok(path),
                    place => Err(foreign(&place, "a card")),
                })
                .collect::<Result<BTreeSet<_>, Error>>()?,
        ),
        None => None,
    };
    let asked = Asked {
        from: Source::Card(params.volume_id.clone()),
        folder: params.folder,
        only: files.as_ref().map(|files| {
            let paths = files.iter().map(|path| path.to_string_lossy().into_owned());
            Arc::new(paths.collect())
        }),
    };
    if let Some(started) = live(owner, &asked)? {
        return value(started);
    }
    let origin = call.origin.clone();
    let mounts = owner.catalog.files.mounts.clone();
    ask(owner, move || {
        let ready = (|| {
            let id = params.volume_id;
            let (volume, _) = card_of(&mounts.list(), &id, now_ms())
                .ok_or_else(|| Error::source_unavailable(format!("no card {id} is connected")))?;
            let source = CardFiles::at(id, &volume.mount_point)?;
            let only = files
                .map(|files| {
                    let paths = files.into_iter().map(|path| {
                        source
                            .relative(&path)
                            .ok_or_else(|| foreign(&FilePlace::Disk(path), &volume.label))
                    });
                    paths.collect::<Result<BTreeSet<_>, Error>>()
                })
                .transpose()?
                .map(Arc::new);
            if source.holds(&asked.folder) {
                return Err(Error::validation(format!(
                    "{} is on {} itself, where nothing is written; choose a folder elsewhere",
                    asked.folder.display(),
                    volume.label
                )));
            }
            copy::preflight_folder("the folder", &asked.folder, 0, None)?;
            Ok((source, volume.label, only))
        })();
        Box::new(move |owner| {
            let (source, label, only) = ready?;
            // Another request may have started one while the disk was read.
            if let Some(started) = live(owner, &asked)? {
                return value(started);
            }
            value(start(owner, asked, label, only, source, origin)?)
        })
    })
}

/// A target that is not a file of what is copied, called `label`.
fn foreign(place: &FilePlace, label: &str) -> Error {
    Error::validation(format!("{} is not a file of {label}", place.display()))
}

/// The files that `targets` names: a listed file by its row, exactly; a selection's or a view's
/// files with the JPEG of each RAW+JPEG pair, unless the view's filter keeps RAW files only.
/// Refused when it names nothing or too much.
fn named(
    owner: &mut Owner,
    client: ClientId,
    targets: &SyncTargets,
) -> Result<Vec<FilePlace>, Error> {
    let named = match targets {
        SyncTargets::Files { file_ids } => Targets::Files {
            file_ids: file_ids.clone(),
        },
        SyncTargets::Selection => Targets::Selection,
        SyncTargets::View => Targets::Files {
            file_ids: views::current_items(owner, client)?
                .into_iter()
                .map(|item| match item {
                    ViewItem::File(id) => Ok(id),
                    ViewItem::Photo(_) | ViewItem::Input(_) => Err(Error::validation(
                        "the view holds photographs, and only a device's or a card's files are copied",
                    )),
                })
                .collect::<Result<Vec<FileId>, Error>>()?,
        },
    };
    let files = targets::places(&owner.service, &named, || {
        owner.catalog.views.selected(client)
    })?;
    if files.is_empty() {
        return Err(Error::validation("targets name nothing"));
    }
    let raw_only = owner
        .sessions
        .get(&client)
        .and_then(|session| session.browse.query.as_ref())
        .is_some_and(|query| {
            !query.filter.kinds.is_empty()
                && query
                    .filter
                    .kinds
                    .iter()
                    .all(|kind| *kind == SourceTag::Raw)
        });
    let pairs = match targets {
        SyncTargets::Files { .. } => Vec::new(),
        SyncTargets::Selection | SyncTargets::View if raw_only => Vec::new(),
        SyncTargets::Selection | SyncTargets::View => {
            develop::companions(owner.service.index()?.connection(), &files)?
        }
    };
    Ok(files
        .into_iter()
        .map(|file| file.place)
        .chain(pairs)
        .collect())
}

/// The live sync of the same device or card: answered when it copies the same files to the same
/// folder, else a conflict.
fn live(owner: &Owner, asked: &Asked) -> Result<Option<JobStarted>, Error> {
    let Some(running) = (owner.catalog.files.syncs)
        .iter()
        .find(|running| running.asked.from == asked.from)
    else {
        return Ok(None);
    };
    let same_folder = running.asked.folder == asked.folder;
    if !same_folder || running.asked.only != asked.only {
        return Err(Error::conflict(format!(
            "{}{} is already being copied to {}",
            if same_folder {
                "another set of files on "
            } else {
                ""
            },
            running.label,
            running.asked.folder.display()
        ))
        .with_data(json!({"job_id": running.job_id, "folder": running.asked.folder})));
    }
    Ok(Some(JobStarted {
        job_id: running.job_id.clone(),
        status: crate::JobStatus::Running,
        deduplicated: true,
    }))
}

/// Start the job `asked` for, copying the files of `only`, by their paths on `source`, off what is
/// called `label`.
fn start(
    owner: &mut Owner,
    asked: Asked,
    label: String,
    only: Only,
    source: impl SyncSource + Send + 'static,
    origin: Origin,
) -> Result<JobStarted, Error> {
    let (job, thread) = match asked.from {
        Source::Device(_) => (DEVICE_SYNC, "luxforge-device-sync"),
        Source::Card(_) => (CARD_SYNC, "luxforge-card-sync"),
    };
    let job_id = JobId::new();
    let control = JobControl::new();
    let sync = FolderSync {
        control: control.clone(),
        label: label.clone(),
        folder: asked.folder.clone(),
        only,
    };
    owner.jobs.open_catalog(CatalogOpened {
        job_id: job_id.clone(),
        kind: job.kind,
        asset_id: None,
        origin: Some(origin.clone()),
        control: control.clone(),
    });
    owner.jobs.start(&job_id);
    let files = &mut owner.catalog.files;
    control.begin_activity(files.board.begin(ActivitySpec {
        kind: job.activity,
        label: job.label,
        detail: Some(label.clone()),
        asset_id: None,
        job_id: Some(job_id.to_string()),
    }));
    let (poster, posted) = (files.poster.clone(), job_id.clone());
    let spawned = std::thread::Builder::new()
        .name(thread.into())
        .spawn(move || {
            let result = sync.run(source);
            poster.post(super::super::catalog::CatalogMessage::Files(
                FilesMessage::Synced {
                    job_id: posted,
                    result,
                },
            ));
        });
    match spawned {
        Ok(thread) => files.syncs.push(Running {
            job_id: job_id.clone(),
            asked,
            label,
            control,
            origin,
            thread,
        }),
        Err(error) => {
            let error = Error::internal(format!("cannot start the copy: {error}"));
            owner.jobs.finish(&job_id, Err(error.clone()));
            return Err(error);
        }
    }
    Ok(JobStarted {
        job_id,
        status: crate::JobStatus::Running,
        deduplicated: false,
    })
}

/// A sync's thread reported its end.
pub(super) fn synced(owner: &mut Owner, job_id: &JobId, result: Result<SyncReport, Error>) {
    let output = result.and_then(|report| {
        serde_json::to_value(report)
            .map(Output::Value)
            .map_err(|error| Error::internal(error.to_string()))
    });
    owner.jobs.finish(job_id, output);
    let syncs = &mut owner.catalog.files.syncs;
    if let Some(at) = syncs.iter().position(|running| running.job_id == *job_id) {
        let running = syncs.swap_remove(at);
        // Its post was its last act.
        let _ = running.thread.join();
        announce_once(&mut owner.announced, &running.origin.job(job_id.clone()));
        owner.record_announced();
    }
}
