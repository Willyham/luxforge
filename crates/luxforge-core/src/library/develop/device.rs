//! Reading a connected camera's or phone's file for a Develop (`docs/design/connected-cameras.md`,
//! "Developing picks"), on the develop lane's worker: the device's file as a [`CopySource`], read
//! once by the port's ranged reads, or from its whole copy in the device spool where the device
//! answers no part reads, so the copy engine (`copy.rs`) streams its fingerprint, writes, flushes
//! and verifies the copy exactly as it does a card's file.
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
//! - **A device without part reads** (as its ready notification said, or as a ranged read finds)
//!   is read whole: the file is fetched into the preview lane's device spool ([`Spool::fetch`]) at
//!   [`PRIORITY`], or taken from it when the spool holds it already, without asking the device,
//!   and read from the spooled file while a lease holds it. The spool is a cache and is not
//!   flushed: the durable copy is still the copy engine's, written and verified from the bytes it
//!   hashed. A file larger than the spool's budget is refused as the spool refuses it; a cancel
//!   withdraws the fetch, and a fetch that fails leaves no file in the spool.
//! - **What it trusts.** A device's file has no identity beyond its place, length and dates: its
//!   length is the index's, which the port's listing gave, and a read that ends before it is
//!   refused as a file that changed (`read_source`). The copy keeps the device file's name and
//!   modification time, whichever way it was read.
//!
//! Nothing is sent to a device but reads and whole-file fetches.
use super::read::{CopySource, read_source};
use crate::{
    Error, ErrorKind,
    catalog_types::{DeviceKey, DeviceLocator, FileSignature},
    device_source::device_gone,
    jobs::JobControl,
    library::locate::Phase,
    previews::{Spool, SpoolLease},
};
use luxforge_devices::{Device, DeviceError, MAX_READ, Priority};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    sync::Arc,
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
    /// Devices a ranged read found to answer no part reads during this job: read whole from now on.
    whole: RefCell<HashSet<DeviceKey>>,
    /// The preview lane's device spool, through which a device without part reads is read whole.
    spool: Option<Arc<Spool>>,
}

/// A device as the job found it when it started.
enum Reachable {
    /// Connected and ready: the port's handle, the device's name and whether it answers part
    /// reads, when that is known.
    Ready {
        device: Device,
        name: String,
        part_reads: Option<bool>,
    },
    /// Connected but not readable, saying why ("X100VI is locked").
    Unready(String),
}

impl DeviceReaders {
    /// The device `key`, connected and ready, by the port's handle on it, its name and whether it
    /// answers part reads.
    pub(crate) fn ready(
        &mut self,
        key: DeviceKey,
        device: Device,
        name: String,
        part_reads: Option<bool>,
    ) {
        self.devices.insert(
            key,
            Reachable::Ready {
                device,
                name,
                part_reads,
            },
        );
    }

    /// The device `key`, connected but not readable, with why.
    pub(crate) fn unready(&mut self, key: DeviceKey, why: String) {
        self.devices.insert(key, Reachable::Unready(why));
    }

    /// Whether the Develop reads no device.
    pub(crate) fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Read a device without part reads whole through `spool`, the preview lane's device spool.
    pub(crate) fn with_spool(&mut self, spool: Arc<Spool>) {
        self.spool = Some(spool);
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
            Some(Reachable::Ready { device, name, .. }) => (device.clone(), name.clone()),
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
            device_name,
            locator: locator.clone(),
            name: OsString::from(locator.name()),
            len,
            modified_ns: modified_ns.unwrap_or(0),
            modified,
            control,
            position: 0,
            range: Vec::new(),
            at: 0,
            failure: None,
            spooled: None,
        })
    }

    /// Whether the device `key` is to be read whole: it said it answers no part reads, or a read
    /// of it found so during this job.
    fn reads_whole(&self, key: DeviceKey) -> bool {
        self.whole.borrow().contains(&key)
            || matches!(
                self.devices.get(&key),
                Some(Reachable::Ready {
                    part_reads: Some(false),
                    ..
                })
            )
    }

    /// All of `source`'s bytes and their SHA-256, as [`read_source`] reads a file's: by ranged
    /// reads, or, from a device that answers no part reads, from its whole copy in the spool. A
    /// device that left, locked or failed meanwhile fails it `source-unavailable` and is gone for
    /// the rest of the job; a file the device no longer holds is `source-unavailable`; a cancel,
    /// `cancelled`.
    pub(crate) fn read(
        &self,
        source: &mut DeviceSource<'_>,
        control: &JobControl,
        pause: &dyn Fn(Phase),
    ) -> Result<(Vec<u8>, String), Error> {
        if self.reads_whole(source.locator.device) {
            return self.read_whole(source, control, pause);
        }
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
                self.left.borrow_mut().insert(source.locator.device);
                gone(&source.device_name, &name)
            }
            Some(DeviceError::NotFound) => {
                Error::source_unavailable(format!("{name} is no longer on {}", source.device_name))
            }
            Some(DeviceError::NotYetListed) => Error::source_unavailable(format!(
                "{} is still being read by the Mac and has not reported {name} yet",
                source.device_name
            )),
            Some(DeviceError::NoPartReads) => {
                self.whole.borrow_mut().insert(source.locator.device);
                return self.read_whole(source, control, pause);
            }
            _ => error,
        })
    }

    /// [`Self::read`] of a device without part reads: the whole file fetched into the spool (or
    /// found there), then read from the spooled file while the lease holds it.
    fn read_whole(
        &self,
        source: &mut DeviceSource<'_>,
        control: &JobControl,
        pause: &dyn Fn(Phase),
    ) -> Result<(Vec<u8>, String), Error> {
        let Some(spool) = &self.spool else {
            return Err(Error::unsupported_input(format!(
                "{} does not answer part reads, and there is no device spool to copy its \
                 photographs through",
                source.device_name
            )));
        };
        // A file larger than an original Luxforge reads is refused by `read_source` before a byte
        // is read: it is not fetched first.
        if source.len <= luxforge_raw::MAX_SOURCE_BYTES as u64 {
            let signature = FileSignature {
                len: source.len,
                modified_ns: source.modified_ns,
                identity: None,
            };
            let lease = spool
                .fetch(
                    &source.device,
                    &source.locator,
                    &signature,
                    PRIORITY,
                    control,
                )
                .map_err(|error| match error.kind {
                    ErrorKind::Cancelled => control.cancelled_error(),
                    ErrorKind::SourceUnavailable => Error::source_unavailable(format!(
                        "{} could not be copied whole from {}, which answers no part reads: {}; \
                         connect it again and develop again",
                        source.locator.name(),
                        source.device_name,
                        error.detail
                    )),
                    _ => error,
                })?;
            let file = File::open(lease.path()).map_err(|error| {
                crate::atomic_file::file_error(
                    format!("cannot read the spooled copy of {}", source.locator.name()),
                    error.kind(),
                )
            })?;
            source.spooled = Some((lease, file));
        }
        read_source(source, control, pause).map_err(|error| {
            if error.kind == ErrorKind::Cancelled || control.is_cancelled() {
                control.cancelled_error()
            } else {
                error
            }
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

/// A connected device's file as a [`CopySource`]: read from its first byte, one range at a time,
/// or from its whole copy in the device spool.
pub(crate) struct DeviceSource<'a> {
    device: Device,
    device_name: String,
    /// The file's place on the device, which names it to the port and keys it in the spool.
    locator: DeviceLocator,
    name: OsString,
    len: u64,
    /// Its modification time as the index records it, which keys it in the spool.
    modified_ns: i64,
    modified: SystemTime,
    control: &'a JobControl,
    /// The next byte to ask the device for.
    position: u64,
    /// The range the device last answered, and how much of it has been read.
    range: Vec<u8>,
    at: usize,
    /// Why the last range failed, as the device said.
    failure: Option<DeviceError>,
    /// The whole file in the device spool, held while it is read, for a device that answers no
    /// part reads.
    spooled: Option<(SpoolLease, File)>,
}

impl DeviceSource<'_> {
    /// One range of at most [`MAX_READ`] bytes at `offset`, waiting for the device's answer and
    /// looking at the job's cancel while it waits; a full queue is asked again after [`WAIT`].
    fn range(&self, offset: u64, length: u64) -> Result<Vec<u8>, DeviceError> {
        let pending = loop {
            if self.control.is_cancelled() {
                return Err(DeviceError::Cancelled);
            }
            match self
                .device
                .read(&self.locator.path, offset, length, PRIORITY)
            {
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
        if let Some((_, file)) = &mut self.spooled {
            return file.read(out);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_devices::{
        DevicePort,
        scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest},
    };
    use sha2::{Digest, Sha256};
    use std::sync::mpsc::sync_channel;

    /// A device not known to lack part reads whose first range answers `NoPartReads` is read whole
    /// through the spool, keeping the device file's name, length and modification time, and the
    /// job's later reads of it go to the spool at once.
    #[test]
    fn device_develop_a_device_refusing_its_first_range_is_read_whole_through_the_spool() {
        let dir = luxforge_testbase::paths::temp_dir("develop-device-whole");
        let (events, _events) = sync_channel(64);
        let port = ScriptedDevices::new(events);
        let bytes: Vec<u8> = (0..300_000_u32).map(|at| (at % 251) as u8).collect();
        let id = port.connect(
            ScriptedDevice::camera("X100VI")
                .without_part_reads()
                .file(ScriptedFile::new("DCIM/DSCF0001.RAF", bytes.clone()))
                .file(ScriptedFile::new("DCIM/DSCF0002.RAF", bytes.clone())),
        );
        let key = DeviceKey(id);
        let mut readers = DeviceReaders::default();
        readers.ready(key, port.device(id).unwrap(), "X100VI".into(), None);
        readers.with_spool(Spool::with_budget(dir.join("spool"), 1 << 20));
        let control = JobControl::new();
        for name in ["DSCF0001.RAF", "DSCF0002.RAF"] {
            let locator = DeviceLocator::new(key, &format!("DCIM/{name}")).unwrap();
            let mut source = readers
                .open(&locator, bytes.len() as u64, Some(1_000_000_000), &control)
                .unwrap();
            let (read, fingerprint) = readers.read(&mut source, &control, &|_| {}).unwrap();
            assert_eq!(read, bytes);
            assert_eq!(fingerprint, format!("{:x}", Sha256::digest(&bytes)));
            assert_eq!(source.name(), name);
            assert_eq!(source.modified(), UNIX_EPOCH + Duration::from_secs(1));
        }
        assert!(readers.whole.borrow().contains(&key));
        let requests: Vec<ScriptedRequest> = port
            .requests(id)
            .into_iter()
            .filter(|request| *request != ScriptedRequest::List)
            .collect();
        assert_eq!(
            requests,
            [
                ScriptedRequest::Download {
                    path: "DCIM/DSCF0001.RAF".into()
                },
                ScriptedRequest::Download {
                    path: "DCIM/DSCF0002.RAF".into()
                },
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
