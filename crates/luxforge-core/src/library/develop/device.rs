//! A Develop's picks on a connected camera or phone, on the develop lane's worker
//! (`docs/design/connected-cameras.md`, "Developing picks"). A device file has no path, so its
//! photograph is always made of a copy.
//!
//! - **The fetch.** The device's own thread fetches the whole file ([`Device::fetch_then`]) into a
//!   staged file ([`copy::Staged`]) under the originals folder, a range at a time; the worker
//!   only waits, on its job's control, for the fetch's answer or the job's cancel, and a cancel
//!   stops the fetch after the range it is reading. Nothing polls. The device is asked for
//!   nothing else: no listing, no thumbnail and nothing that writes.
//! - **Then a card's path.** The staged file is read once, as a card's file is — hashed as it is
//!   read, its header taken from the same bytes — and handed to the copy engine as the temporary
//!   copy ([`copy::CopyBytes::Fetched`]): flushed, read back, held to that hash, given the device
//!   file's modification time and its name, and put in place without replacing anything. The
//!   fingerprint the catalog stores is the one hash of that read.
//! - **Copies in indexed folders.** With `use_copies`, a pick with a file of its name and length
//!   in an indexed folder is fetched and read the same way, and developed from the first such
//!   copy that holds its bytes; the staged file is then removed. With no originals folder to
//!   copy into, it is staged in the system's temporary folder instead.
//! - **Failure.** A device that leaves, locks or errors fails the pick with `source-unavailable`;
//!   the port removes what the fetch wrote, and the staged file is removed on every other way
//!   out, so nothing partial stays.
use super::{PlannedFile, ReadFile, Removable, copy, from_copy, read, read_copying};
use crate::{
    EditorService, Error,
    atomic_file::file_error,
    catalog_types::{DeviceLocator, VolumeId},
    editor::now_ms,
    index::volume_of,
    jobs::JobControl,
    library::locate::Phase,
};
use luxforge_devices::{Device, DeviceError, DeviceId, DevicePort};
use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{TryRecvError, sync_channel},
    },
    time::{Duration, SystemTime},
};

/// The longest a worker waits for a fetch before it looks again whether the device's thread is
/// still there to answer. The answer and a cancel both wake it at once.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// The request queues of the devices a Develop's picks are on, by their volumes, and the job
/// that waits on them.
#[derive(Default)]
pub(crate) struct Devices {
    queues: HashMap<VolumeId, Device>,
    /// The job's control, which a device's thread wakes as a fetch is answered.
    job: Option<Arc<JobControl>>,
}

impl Devices {
    /// Open the queue of each of `devices` through `port`, which waits on nothing: a device that
    /// has left fails its requests. Each queue, and its device's thread if nothing else holds
    /// it, lasts until this is dropped. `job` is the control of the job that reads from them.
    pub(crate) fn open(
        port: &dyn DevicePort,
        devices: &[(VolumeId, DeviceId)],
        job: Arc<JobControl>,
    ) -> Self {
        Self {
            queues: devices
                .iter()
                .map(|(volume, id)| (volume.clone(), port.open(id)))
                .collect(),
            job: Some(job),
        }
    }

    fn of(&self, locator: &DeviceLocator) -> Result<(&Device, &Arc<JobControl>), Error> {
        self.queues
            .get(locator.device())
            .zip(self.job.as_ref())
            .ok_or_else(|| {
                Error::source_unavailable(format!(
                    "{} is on a device that is not connected",
                    locator.name()
                ))
            })
    }

    /// Fetch the whole file at `locator` into `to`, which does not exist, on the device's thread,
    /// waiting on the job's control for its answer, which the device's thread wakes it with, or
    /// for the job's cancel, which cancels the fetch. The answer is waited for either way, so
    /// nothing is left at `to` unless every byte arrived.
    fn fetch(
        &self,
        locator: &DeviceLocator,
        to: &Path,
        control: &JobControl,
    ) -> Result<u64, Error> {
        let (device, job) = self.of(locator)?;
        control.checkpoint()?;
        let (sender, answer) = sync_channel(1);
        let wake = job.clone();
        let ticket = device.fetch_then(locator.object(), to, None, move |result| {
            let _ = sender.try_send(result);
            wake.wake_waiters();
        });
        let ended = || {
            Error::source_unavailable(format!(
                "{} cannot be read: its device's thread has ended",
                locator.name()
            ))
        };
        let fetched = loop {
            let observed = job.wait_generation();
            match answer.try_recv() {
                Ok(result) => break result,
                Err(TryRecvError::Disconnected) => return Err(ended()),
                Err(TryRecvError::Empty) => {}
            }
            if job.wait_for_change(observed, LOOK_AGAIN) {
                ticket.cancel();
                break answer.recv().map_err(|_| ended())?;
            }
        };
        fetched.map_err(|error| failed(locator, &error, control))
    }
}

/// A fetch's failure as its pick reports it.
fn failed(locator: &DeviceLocator, error: &DeviceError, control: &JobControl) -> Error {
    let name = locator.name();
    match error {
        DeviceError::Cancelled if control.is_cancelled() => control.cancelled_error(),
        DeviceError::Cancelled => Error::cancelled("the copy was cancelled"),
        DeviceError::NotFound => {
            Error::source_unavailable(format!("{name} is no longer on its device"))
        }
        DeviceError::DestinationExists => Error::file_access(format!(
            "cannot copy {name}: its temporary file already exists"
        )),
        DeviceError::Io { kind, message } => {
            file_error(format!("cannot copy {name}: {message}"), *kind)
        }
        other => Error::source_unavailable(format!("{name} cannot be read: {other}")),
    }
}

/// The time the index lists for a device file, as a copy takes it; none for 0, which the index
/// keeps for a file whose device gives no date.
fn modified(ns: Option<i64>) -> Option<SystemTime> {
    let ns = ns.filter(|ns| *ns != 0)?;
    let span = Duration::from_nanos(ns.unsigned_abs());
    if ns > 0 {
        SystemTime::UNIX_EPOCH.checked_add(span)
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(span)
    }
}

/// Develop the planned pick `file`, which is at `locator` on a device: the module documents the
/// steps. Answers the file its photograph is made of, the copy in an indexed folder used for it
/// if one was, and otherwise the copy made of it in the originals folder.
pub(super) fn develop(
    file: &PlannedFile,
    locator: &DeviceLocator,
    removable: &Removable,
    devices: &Devices,
    keep: bool,
    control: &JobControl,
    pause: &dyn Fn(Phase),
) -> Result<(ReadFile, Option<PathBuf>, Option<PathBuf>), Error> {
    let name = OsStr::new(locator.name());
    let originals = removable.copy_to.as_deref();
    let use_copy = removable.may_use_copy(file);
    if originals.is_none() && !use_copy {
        // The Develop's start refused it; a pick is never developed from the device itself.
        return Err(Error::conflict(format!(
            "{} is on a connected device: copy_to_originals copies it to the originals folder",
            locator.name()
        )));
    }
    if file.bytes > luxforge_raw::MAX_SOURCE_BYTES as u64 {
        return Err(Error::resource_limit(format!(
            "{} is larger than an original Luxforge reads",
            locator.name()
        )));
    }
    let staging = originals.map_or_else(std::env::temp_dir, Path::to_path_buf);
    let staged = copy::Staged::new(&staging, name)?;
    devices.fetch(locator, staged.path(), control)?;
    let time = modified(file.modified_ns);
    if use_copy {
        let fetched = read(staged.path(), keep, control, pause)?;
        if let Some(copy) = from_copy(&fetched, &file.copies, control, pause)? {
            let used = copy.path.clone();
            return Ok((copy, Some(used), None));
        }
        let Some(originals) = originals else {
            return Err(Error::conflict(format!(
                "no copy of {} in an indexed folder holds its bytes; copy_to_originals copies it",
                locator.name()
            )));
        };
        let dir = copy::folder(originals, super::capture_day(&fetched));
        let stored = copy::store(
            &dir,
            copy::CopySource {
                name,
                bytes: copy::CopyBytes::Fetched(staged.path()),
                len: fetched.signature.byte_len(),
                modified: time,
                fingerprint: Some(&fetched.fingerprint),
            },
            control,
            pause,
        )?;
        pair(&dir, originals, file, devices, control, pause)?;
        let (path, signature) = EditorService::request_signature(&stored.path)?;
        let volume = volume_of(&path, now_ms())?;
        let copied = ReadFile {
            path: path.clone(),
            signature,
            volume,
            ..fetched
        };
        return Ok((copied, None, Some(path)));
    }
    let Some(originals) = originals else {
        return Err(Error::internal("a device's pick has no folder to copy to"));
    };
    let copied = read_copying(staged.path(), keep, control, pause, &|bytes| {
        let dir = copy::folder(originals, bytes.day);
        let stored = copy::store(
            &dir,
            copy::CopySource {
                name,
                bytes: copy::CopyBytes::Fetched(bytes.path),
                len: bytes.bytes.len() as u64,
                modified: time,
                fingerprint: Some(bytes.fingerprint),
            },
            control,
            pause,
        )?;
        pair(&dir, originals, file, devices, control, pause)?;
        Ok(stored.path)
    })?;
    let path = copied.path.clone();
    Ok((copied, None, Some(path)))
}

/// Copy a device's RAW file's paired JPEG beside its copy in `dir`, when its plan found one on
/// the device: fetched, verified and placed as its RAW file is, hashed once, and not developed.
fn pair(
    dir: &Path,
    originals: &Path,
    file: &PlannedFile,
    devices: &Devices,
    control: &JobControl,
    pause: &dyn Fn(Phase),
) -> Result<(), Error> {
    let Some(pair) = &file.pair else {
        return Ok(());
    };
    let Some(locator) = pair.path.device() else {
        return Ok(());
    };
    let name = OsStr::new(locator.name());
    let staged = copy::Staged::new(originals, name)?;
    let len = devices.fetch(locator, staged.path(), control)?;
    copy::store(
        dir,
        copy::CopySource {
            name,
            bytes: copy::CopyBytes::Fetched(staged.path()),
            len,
            modified: modified(pair.modified_ns),
            fingerprint: None,
        },
        control,
        pause,
    )
    .map(|_| ())
}
