//! `device.sync` on the owner (`docs/design/connected-cameras.md`, "Copying everything to a
//! folder"): the refusals, the folder made ready on the index lane's query thread, and the running
//! `device-sync` jobs, at most one per device, each on a thread of its own running
//! [`crate::device_sync::DeviceSync`]. Its `targets` are resolved here, from the caller's view and the
//! index, to the paths it copies. The owner never calls a device, waits on one or touches the
//! folder. The catalog and the index are not touched: the job's end is announced as one event
//! naming its request and job, and no revision.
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
        DeviceKey, FileId, JobStarted, SyncReport, SyncTargets, Targets, ViewItem,
        api::DeviceSyncParams, jobs::DEVICE_SYNC,
    },
    device_sync,
    jobs::{CatalogOpened, JobControl, JobKind, Output},
    library::{
        develop::{self, copy},
        targets,
    },
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc, thread::JoinHandle};

/// The paths on the device a sync copies; `None` copies every file.
type Only = Option<Arc<BTreeSet<String>>>;

/// A sync running on its own thread.
pub(in crate::api::owner) struct Running {
    job_id: JobId,
    device: DeviceKey,
    folder: PathBuf,
    only: Only,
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
    devices::reachable(owner, params.device_id)?;
    let only = match &params.targets {
        Some(targets) => Some(Arc::new(only(
            owner,
            call.client,
            params.device_id,
            targets,
        )?)),
        None => None,
    };
    if let Some(started) = live(owner, &params, &only)? {
        return value(started);
    }
    let origin = call.origin.clone();
    ask(owner, move || {
        let ready = copy::preflight_folder("the folder", &params.folder, 0, None);
        Box::new(move |owner| {
            ready?;
            // Another request may have started one, or the device left, while the folder was made.
            if let Some(started) = live(owner, &params, &only)? {
                return value(started);
            }
            value(start(owner, params, only, origin)?)
        })
    })
}

/// The paths on `device` that `targets` names: a listed file by its row, exactly; a selection's or a
/// view's files with the JPEG of each RAW+JPEG pair, unless the view's filter keeps RAW files only.
/// Refused when it names nothing, too much, or a file that is not the device's, by name.
fn only(
    owner: &mut Owner,
    client: ClientId,
    device: DeviceKey,
    targets: &SyncTargets,
) -> Result<BTreeSet<String>, Error> {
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
                        "the view holds photographs, and only a device's files are copied",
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
    files
        .into_iter()
        .map(|file| file.place)
        .chain(pairs)
        .map(|place| match place.device() {
            Some(locator) if locator.device == device => Ok(locator.path.clone()),
            _ => Err(Error::validation(format!(
                "{} is not a file of {}",
                place.display(),
                owner.catalog.files.devices.name(device)
            ))),
        })
        .collect()
}

/// The live sync of the device: answered when it copies the same files to the same folder, else a
/// conflict.
fn live(
    owner: &Owner,
    params: &DeviceSyncParams,
    only: &Only,
) -> Result<Option<JobStarted>, Error> {
    let files = &owner.catalog.files;
    let Some(running) = files
        .syncs
        .iter()
        .find(|running| running.device == params.device_id)
    else {
        return Ok(None);
    };
    if running.folder != params.folder || running.only != *only {
        return Err(Error::conflict(format!(
            "{}{} is already being copied to {}",
            if running.folder == params.folder {
                "another set of files on "
            } else {
                ""
            },
            files.devices.name(params.device_id),
            running.folder.display()
        ))
        .with_data(json!({"job_id": running.job_id, "folder": running.folder})));
    }
    Ok(Some(JobStarted {
        job_id: running.job_id.clone(),
        status: crate::JobStatus::Running,
        deduplicated: true,
    }))
}

fn start(
    owner: &mut Owner,
    params: DeviceSyncParams,
    only: Only,
    origin: Origin,
) -> Result<JobStarted, Error> {
    let (device, label, part_reads) = devices::reachable(owner, params.device_id)?;
    let job_id = JobId::new();
    let control = JobControl::new();
    let sync = device_sync::DeviceSync {
        control: control.clone(),
        device,
        key: params.device_id,
        label: label.clone(),
        part_reads,
        folder: params.folder.clone(),
        only: only.clone(),
    };
    owner.jobs.open_catalog(CatalogOpened {
        job_id: job_id.clone(),
        kind: JobKind::DeviceSync,
        asset_id: None,
        origin: Some(origin.clone()),
        control: control.clone(),
    });
    owner.jobs.start(&job_id);
    let files = &mut owner.catalog.files;
    control.begin_activity(files.board.begin(ActivitySpec {
        kind: DEVICE_SYNC.activity,
        label: DEVICE_SYNC.label,
        detail: Some(label),
        asset_id: None,
        job_id: Some(job_id.to_string()),
    }));
    let (poster, posted) = (files.poster.clone(), job_id.clone());
    let spawned = std::thread::Builder::new()
        .name("luxforge-device-sync".into())
        .spawn(move || {
            let result = sync.run();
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
            device: params.device_id,
            folder: params.folder,
            only,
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
