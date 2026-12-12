//! Reading a connected camera's or phone's file for a Develop (`docs/design/connected-cameras.md`,
//! "Developing picks"), on the develop lane's worker: the device's file as a [`CopySource`], read
//! once by the port's ranged reads, so the copy engine (`copy.rs`) streams its fingerprint, writes,
//! flushes and verifies the copy exactly as it does a card's file.
//!
//! - **The devices** a Develop reads are the ones the owner found connected and ready as the job
//!   started ([`DeviceReaders`]), each by the port's handle, which asks the device nothing. A pick on
//!   a device that was not ready then, or that left or locked during the job, fails
//!   `source-unavailable` at once and stays picked: once one read finds its device gone, the job's
//!   later picks on it fail without asking it again.
//! - **The read** ([`DeviceSource`]) asks for at most [`MAX_READ`] bytes at a time at
//!   [`PRIORITY`], above the index's background headers and below the previews a person is looking
//!   at, holding one range at a time. It waits for each answer on the worker, never on the owner or
//!   the UI thread, looking at the job's cancel while it waits; a cancel withdraws the range and
//!   stops the read between ranges. A full device queue is asked again once the job's own wait
//!   passes.
//! - **What it trusts.** A device's file has no identity beyond its place, length and dates: its
//!   length is the index's, which the port's listing gave, and a read that ends before it is
//!   refused as a file that changed (`read_source`). The copy keeps the device's modification
//!   time.
//!
//! Nothing is sent to a device but reads. The port's whole-file fetch is not used: it does not
//! flush, and the copy must be durable and hashed as it is read.
use super::read::{CopySource, read_source};
use crate::{
    Error, ErrorKind,
    catalog_types::{DeviceKey, DeviceLocator},
    device_source::device_gone,
    jobs::JobControl,
    library::locate::Phase,
};
use luxforge_devices::{Device, DeviceError, MAX_READ, Priority};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io::{self, Read},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The priority a Develop reads a device's files at: above the index's background headers, below
/// the previews on screen.
pub(crate) const PRIORITY: Priority = Priority::Normal;

/// How often a read waiting on a device looks at the job's cancel, and how long a read refused by
/// a full device queue waits before it asks again.
const WAIT: Duration = Duration::from_millis(50);

/// The connected devices a Develop reads, as the owner found them when the job started, and those
/// that left during it.
#[derive(Default)]
pub(crate) struct DeviceReaders {
    devices: HashMap<DeviceKey, Reachable>,
    /// Devices a read found gone (disconnected, locked or failed) during this job.
    left: RefCell<HashSet<DeviceKey>>,
}

/// A device as the job found it when it started.
enum Reachable {
    /// Connected and ready: the port's handle and the device's name.
    Ready { device: Device, name: String },
    /// Connected but not readable, saying why ("X100VI is locked").
    Unready(String),
}

impl DeviceReaders {
    /// The device `key`, connected and ready, by the port's handle on it and its name.
    pub(crate) fn ready(&mut self, key: DeviceKey, device: Device, name: String) {
        self.devices.insert(key, Reachable::Ready { device, name });
    }

    /// The device `key`, connected but not readable, with why.
    pub(crate) fn unready(&mut self, key: DeviceKey, why: String) {
        self.devices.insert(key, Reachable::Unready(why));
    }

    /// The file at `locator`, `len` bytes long and modified at `modified_ns` as the index records
    /// it, ready to be read: `source-unavailable` when its device was not ready as the job started
    /// or has left since.
    pub(crate) fn open<'a>(
        &self,
        locator: &DeviceLocator,
        len: u64,
        modified_ns: Option<i64>,
        control: &'a JobControl,
    ) -> Result<DeviceSource<'a>, Error> {
        let (device, device_name) = match self.devices.get(&locator.device) {
            Some(Reachable::Ready { device, name }) => (device.clone(), name.clone()),
            Some(Reachable::Unready(why)) => return Err(Error::source_unavailable(why.clone())),
            None => {
                return Err(Error::source_unavailable(format!(
                    "the device {} is not connected",
                    locator.device
                )));
            }
        };
        if self.left.borrow().contains(&locator.device) {
            return Err(gone(&device_name, locator.name()));
        }
        let modified = modified_ns
            .and_then(|ns| u64::try_from(ns).ok())
            .map_or(UNIX_EPOCH, |ns| UNIX_EPOCH + Duration::from_nanos(ns));
        Ok(DeviceSource {
            device,
            key: locator.device,
            device_name,
            path: locator.path.clone(),
            name: OsString::from(locator.name()),
            len,
            modified,
            control,
            position: 0,
            range: Vec::new(),
            at: 0,
            failure: None,
        })
    }

    /// All of `source`'s bytes and their SHA-256, as [`read_source`] reads a file's: a device that
    /// left, locked or failed meanwhile fails it `source-unavailable` and is gone for the rest of
    /// the job; a file the device no longer holds is `source-unavailable`; a device that answers
    /// no part reads, `unsupported-input`; a cancel, `cancelled`.
    pub(crate) fn read(
        &self,
        source: &mut DeviceSource<'_>,
        control: &JobControl,
        pause: &dyn Fn(Phase),
    ) -> Result<(Vec<u8>, String), Error> {
        let error = match read_source(source, control, pause) {
            Ok(read) => return Ok(read),
            Err(error) => error,
        };
        if error.kind == ErrorKind::Cancelled || control.is_cancelled() {
            return Err(control.cancelled_error());
        }
        let name = source.name.to_string_lossy().into_owned();
        Err(match source.failure.take() {
            Some(DeviceError::Cancelled) => control.cancelled_error(),
            Some(failure) if device_gone(&failure) => {
                self.left.borrow_mut().insert(source.key);
                gone(&source.device_name, &name)
            }
            Some(DeviceError::NotFound) => {
                Error::source_unavailable(format!("{name} is no longer on {}", source.device_name))
            }
            Some(DeviceError::NoPartReads) => Error::unsupported_input(format!(
                "{} does not answer part reads, which copying its photographs needs",
                source.device_name
            )),
            _ => error,
        })
    }
}

/// A device that left, locked or failed while it was read, or before.
fn gone(device: &str, name: &str) -> Error {
    Error::source_unavailable(format!(
        "{device} was disconnected or locked before {name} was copied; connect it again and \
         develop again"
    ))
}

/// A connected device's file as a [`CopySource`]: read from its first byte, one range at a time.
pub(crate) struct DeviceSource<'a> {
    device: Device,
    key: DeviceKey,
    device_name: String,
    /// The file's place on the device, which names it to the port.
    path: String,
    name: OsString,
    len: u64,
    modified: SystemTime,
    control: &'a JobControl,
    /// The next byte to ask the device for.
    position: u64,
    /// The range the device last answered, and how much of it has been read.
    range: Vec<u8>,
    at: usize,
    /// Why the last range failed, as the device said.
    failure: Option<DeviceError>,
}

impl DeviceSource<'_> {
    /// One range of at most [`MAX_READ`] bytes at `offset`, waiting for the device's answer and
    /// looking at the job's cancel while it waits; a full queue is asked again after [`WAIT`].
    fn range(&self, offset: u64, length: u64) -> Result<Vec<u8>, DeviceError> {
        let pending = loop {
            if self.control.is_cancelled() {
                return Err(DeviceError::Cancelled);
            }
            match self.device.read(&self.path, offset, length, PRIORITY) {
                Err(DeviceError::Busy) => {
                    self.control.wait_cancelled(WAIT);
                }
                asked => break asked?,
            }
        };
        loop {
            if let Some(answer) = pending.wait_timeout(WAIT) {
                return answer;
            }
            if self.control.is_cancelled() {
                pending.cancel();
                return Err(DeviceError::Cancelled);
            }
        }
    }
}

impl Read for DeviceSource<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at == self.range.len() {
            if self.position >= self.len {
                return Ok(0);
            }
            let length = MAX_READ.min(self.len - self.position);
            match self.range(self.position, length) {
                Ok(bytes) if bytes.is_empty() => {
                    // The device's file ended before its listed length: `read_source` refuses the
                    // short read.
                    self.position = self.len;
                    return Ok(0);
                }
                Ok(bytes) => {
                    self.position += bytes.len() as u64;
                    self.range = bytes;
                    self.at = 0;
                }
                Err(error) => {
                    // Never `Interrupted`, which a reader retries: the failure is kept for
                    // `DeviceReaders::read` to report.
                    let message = error.to_string();
                    self.failure = Some(error);
                    return Err(io::Error::other(message));
                }
            }
        }
        let count = out.len().min(self.range.len() - self.at);
        out[..count].copy_from_slice(&self.range[self.at..self.at + count]);
        self.at += count;
        Ok(count)
    }
}

impl CopySource for DeviceSource<'_> {
    fn name(&self) -> &OsStr {
        &self.name
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn modified(&self) -> SystemTime {
        self.modified
    }

    fn shown(&self) -> String {
        format!("{} on {}", self.name.to_string_lossy(), self.device_name)
    }

    fn reader(&mut self) -> &mut dyn Read {
        self
    }

    /// A device's file has no signature to hold beyond its length, which the read itself checks.
    fn finish(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
