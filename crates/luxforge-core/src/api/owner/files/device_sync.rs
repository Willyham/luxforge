//! `device.sync` on the owner (`docs/design/connected-cameras.md`, "Copying everything to a
//! folder"): the refusals, the folder made ready on the index lane's query thread, and the running
//! `device-sync` jobs, at most one per device, each on a thread of its own running
//! [`crate::device_sync::DeviceSync`]. The owner never calls a device, waits on one or touches the
//! folder. The catalog and the index are not touched: the job's end is announced as one event
//! naming its request and job, and no revision.
use super::{FilesMessage, Owner, absolute, ask, devices};
use crate::{
    Error, JobId,
    activity::ActivitySpec,
    api::{Origin, announce_once, methods::value, owner::Call},
    catalog_types::{DeviceKey, JobStarted, SyncReport, api::DeviceSyncParams, jobs::DEVICE_SYNC},
    device_sync,
    jobs::{CatalogOpened, JobControl, JobKind, Output},
    library::develop::copy,
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, thread::JoinHandle};

/// A sync running on its own thread.
pub(in crate::api::owner) struct Running {
    job_id: JobId,
    device: DeviceKey,
    folder: PathBuf,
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

/// `device.sync`: refused at once for a relative folder or a device that cannot be read, then once
/// the folder cannot be made or written; otherwise the job, or the one already copying this device
/// to this folder.
pub(in crate::api) fn device_sync(
    owner: &mut Owner,
    call: &Call<'_>,
    params: DeviceSyncParams,
) -> Result<Value, Error> {
    absolute(&params.folder)?;
    devices::ensure(owner);
    devices::reachable(owner, params.device_id)?;
    if let Some(started) = live(owner, &params)? {
        return value(started);
    }
    let origin = call.origin.clone();
    ask(owner, move || {
        let ready = copy::preflight_folder("the folder", &params.folder, 0, None);
        Box::new(move |owner| {
            ready?;
            // Another request may have started one, or the device left, while the folder was made.
            if let Some(started) = live(owner, &params)? {
                return value(started);
            }
            value(start(owner, params, origin)?)
        })
    })
}

/// The live sync of the device: answered when it copies to the same folder, else a conflict.
fn live(owner: &Owner, params: &DeviceSyncParams) -> Result<Option<JobStarted>, Error> {
    let files = &owner.catalog.files;
    let Some(running) = files
        .syncs
        .iter()
        .find(|running| running.device == params.device_id)
    else {
        return Ok(None);
    };
    if running.folder != params.folder {
        return Err(Error::conflict(format!(
            "{} is already being copied to {}",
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

fn start(owner: &mut Owner, params: DeviceSyncParams, origin: Origin) -> Result<JobStarted, Error> {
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
