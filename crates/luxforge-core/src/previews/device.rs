//! Previews of a connected camera's or phone's files (`docs/design/connected-cameras.md`,
//! "Reading from a device"): the same tiers, from the same extraction, as a file on disk, read
//! through the device port's ranged reads instead of a file.
//!
//! - **The reader.** A tier reads the device's file through [`DeviceRanges`] as the extraction's
//!   [`SourceFile`]: small reads coalesced into 256 KiB windows (at most four kept), large ones in
//!   ranges of at most 4 MiB, each checking the task's cancel before it is asked, so a task nobody
//!   wants stops after the one range the device is answering. A JPEG original is read whole into
//!   memory by ranges, within the JPEG byte limit; a whole RAW never is, but goes to the device
//!   spool ([`Spool`]) when a tier or a region needs the file itself.
//! - **The grid's thumbnail stage** is the thumbnail the device keeps for the file
//!   (`Device::thumbnail`) when it gives one that decodes; else the file's own, as on disk.
//! - **No part reads.** A device that answers no part reads (`part_reads == false`) has every
//!   embedded or loupe read served from its file in the spool, and the header its listing left
//!   pending is read from that copy and written to the file's row ([`complete_header`]).
//! - **Priorities.** The lane's order maps onto the device's: look-ahead is `Urgent`, visible
//!   `High`, background `Background`.
//! - **Failures.** A device that left, locked or failed, or a file it no longer has, is
//!   `source-unavailable`, which the lane never remembers, so the next request after it reconnects
//!   reads again. A device whose queue is full (`Busy`) is asked again after a cancellable pause,
//!   doubling from 5 ms to 200 ms, for at most 30 s; nothing waits or wakes while nothing is asked.
//!
//! Everything here runs on the device preview worker or the region worker, never the owner or a
//! UI thread.
use super::{extract::SourceFile, spool::Spool};
use crate::{
    Error,
    catalog_types::{DeviceLocator, FileRecord, HeaderState, PreviewPriority},
    device_source::{DeviceFileReader, DeviceRanges, device_gone},
    jobs::JobControl,
};
use luxforge_devices::{Device, DeviceError, Pending, Priority};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

/// How often a wait on a device's answer looks at the task's cancel.
const ANSWER_POLL: Duration = Duration::from_millis(50);
/// The first pause before a busy device is asked again, doubling up to [`BUSY_PAUSE_MAX`].
const BUSY_PAUSE_FIRST: Duration = Duration::from_millis(5);
const BUSY_PAUSE_MAX: Duration = Duration::from_millis(200);
/// How long a busy device is asked again before the read gives up, `source-unavailable`.
const BUSY_GIVE_UP: Duration = Duration::from_secs(30);

/// What a task of a connected device's file reads it through, resolved by the owner when it hands
/// the task out: the port's handle on the device when it is connected and ready (none otherwise,
/// and the task is `source-unavailable`), whether it answers part reads, the priority its reads
/// are asked at, and the spool.
#[derive(Clone)]
pub(crate) struct DeviceAccess {
    pub device: Option<Device>,
    pub part_reads: bool,
    pub priority: Priority,
    pub spool: Arc<Spool>,
}

impl std::fmt::Debug for DeviceAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceAccess")
            .field("connected", &self.device.is_some())
            .field("part_reads", &self.part_reads)
            .field("priority", &self.priority)
            .finish()
    }
}

/// The device priority a task of the lane's `priority` asks at.
pub(crate) fn device_priority(priority: PreviewPriority) -> Priority {
    match priority {
        PreviewPriority::LookAhead => Priority::Urgent,
        PreviewPriority::Visible => Priority::High,
        PreviewPriority::Background => Priority::Background,
    }
}

impl DeviceAccess {
    /// The device, or `source-unavailable` naming the file when it is not connected and ready.
    pub(crate) fn device(&self, locator: &DeviceLocator) -> Result<&Device, Error> {
        self.device.as_ref().ok_or_else(|| {
            Error::source_unavailable(format!(
                "{} is on a camera or phone that is not connected",
                locator.name()
            ))
        })
    }

    /// `locator`'s file, `len` bytes long, read by ranges at this access's priority, stopping when
    /// `control` is cancelled; with the flag set once a read of the device fails.
    pub(crate) fn source(
        &self,
        locator: &DeviceLocator,
        len: u64,
        control: &Arc<JobControl>,
    ) -> Result<(SourceFile, Arc<AtomicBool>), Error> {
        let device = self.device(locator)?.clone();
        let ranges = ranges(device, locator, len, self.priority, control);
        let failed = ranges.failed();
        Ok((SourceFile::Device(Box::new(ranges)), failed))
    }
}

/// `locator`'s file on `device`, `len` bytes long, read in windows at `priority`, stopping when
/// `control` is cancelled and pausing on a busy device while it is not.
pub(crate) fn ranges(
    device: Device,
    locator: &DeviceLocator,
    len: u64,
    priority: Priority,
    control: &Arc<JobControl>,
) -> DeviceRanges {
    let cancelled = Arc::clone(control);
    let paused = Arc::clone(control);
    let reader = DeviceFileReader::new(device, locator.path.clone(), priority, move || {
        cancelled.is_cancelled()
    })
    .pausing_when_busy(move |pause| paused.wait_cancelled(pause));
    DeviceRanges::new(reader, len)
}

/// Ask the device through `submit`, asking again after a cancellable pause while its queue is full
/// (`Busy`), for at most 30 s.
pub(super) fn priority_wait<T>(
    control: &JobControl,
    submit: impl Fn() -> Result<Pending<T>, DeviceError>,
) -> Result<Pending<T>, DeviceError> {
    let mut pause = BUSY_PAUSE_FIRST;
    let mut waited = Duration::ZERO;
    loop {
        if control.is_cancelled() {
            return Err(DeviceError::Cancelled);
        }
        match submit() {
            Err(DeviceError::Busy) if waited < BUSY_GIVE_UP => {
                if control.wait_cancelled(pause) {
                    return Err(DeviceError::Cancelled);
                }
                waited += pause;
                pause = (pause * 2).min(BUSY_PAUSE_MAX);
            }
            answer => return answer,
        }
    }
}

/// Wait for `pending`'s answer, withdrawing it once `control` is cancelled.
pub(super) fn await_answer<T>(pending: Pending<T>, control: &JobControl) -> Result<T, DeviceError> {
    loop {
        if let Some(answer) = pending.wait_timeout(ANSWER_POLL) {
            return answer;
        }
        if control.is_cancelled() {
            pending.cancel();
            return Err(DeviceError::Cancelled);
        }
    }
}

/// What a device's error means for a task of `locator`'s file: a cancellation is the task's, a
/// device that left, locked, is busy past bearing or no longer has the file is
/// `source-unavailable` (never remembered, so the file is read again after a reconnect), and
/// anything else is the file's own I/O failure, `source-unavailable` too, naming it.
pub(super) fn device_failure(
    locator: &DeviceLocator,
    error: DeviceError,
    control: &JobControl,
) -> Error {
    match error {
        DeviceError::Cancelled if control.is_cancelled() => control.cancelled_error(),
        error if device_gone(&error) => Error::source_unavailable(format!(
            "{} cannot be read: the camera or phone {error}",
            locator.name()
        )),
        error => Error::source_unavailable(format!("{} cannot be read: {error}", locator.name())),
    }
}

/// The thumbnail `device` keeps for `locator`'s file, encoded, or none when it keeps none or
/// cannot give it. A device that left or locked, or a cancellation, stops the task.
pub(super) fn device_thumbnail(
    access: &DeviceAccess,
    locator: &DeviceLocator,
    control: &JobControl,
) -> Result<Option<Vec<u8>>, Error> {
    let device = access.device(locator)?;
    let answer = priority_wait(control, || device.thumbnail(&locator.path, access.priority))
        .and_then(|pending| await_answer(pending, control));
    match answer {
        Ok(bytes) if !bytes.is_empty() => Ok(Some(bytes)),
        Ok(_) => Ok(None),
        Err(error)
            if matches!(error, DeviceError::Cancelled | DeviceError::NotYetListed)
                || device_gone(&error) =>
        {
            Err(device_failure(locator, error, control))
        }
        Err(_) => Ok(None),
    }
}

/// `record`'s row with the header read from its whole copy at `copy` (its file in the device
/// spool), for a device that answers no part reads whose listing left the header pending: the row
/// keeps its place on the device and the listing's signature. None when the header is not pending.
pub(crate) fn complete_header(record: &FileRecord, copy: &std::path::Path) -> Option<FileRecord> {
    if !matches!(record.header, HeaderState::Pending) {
        return None;
    }
    let mut completed = record.clone();
    completed.header = crate::index::header_of_copy(copy);
    Some(completed)
}
