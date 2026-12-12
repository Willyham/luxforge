//! Reading files on connected cameras and phones (`docs/design/connected-cameras.md`, "Reading
//! from a device"): what the index lane's header workers and the preview lane's workers read a
//! device file through. Nothing here runs on the UI thread or the catalog owner: every call but
//! [`DeviceReads::new`] and [`DeviceReads::wake`] waits on a device or on the disk, on the
//! worker that makes it.
//!
//! - `queue.rs`: one bounded priority queue per device, in the lane's order — the loupe's
//!   look-ahead, visible cells, headers, the background — feeding the port one request at a
//!   time; a request nobody wants leaves it, and a range is at most 4 MiB.
//! - `source.rs`: a device file as the positional reads the header reader, `luxforge-raw`'s
//!   preview listing and the JPEG decodes take a file as ([`FileBytes`]), over a few ranges kept
//!   in memory.
//! - `spool.rs`: whole files under `<catalog>.index/devices/spool/`, bounded and evicted least
//!   recently used, for the work that needs a file as a path — a development — and for every
//!   read of a device that does not read parts of files.
//!
//! **Which way a file is read.** [`DeviceFile::open`] asks the device for the file's first block.
//! A device that answers is read by ranges; one that refuses part reads hands each file over
//! whole into the spool, and the file is then read from there as a file on disk. The queue
//! remembers which, so the question is asked once a device.
//!
//! **A device that leaves.** A read the device fails — it left, locked or errored — is
//! `source-unavailable`, and nothing here remembers it: the next read asks the port again, which
//! answers once the device is back. A queue is kept while its device is connected and dropped
//! with the first read after it left, which ends the device's thread and closes its session.
mod queue;
mod source;
mod spool;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use queue::DEVICE_QUEUE_CAPACITY;
pub(crate) use queue::{DeviceQueue, ReadClass, Stop};
pub(crate) use source::{DeviceSource, FileBytes, Positioned, ReadFailure};
pub(crate) use spool::{SPOOL_BYTES, Spooled};

use crate::{
    Error,
    atomic_file::file_error,
    catalog_types::{DeviceLocator, FileSignature, VolumeId, device_volume},
};
use luxforge_devices::{DeviceError, DevicePort, MAX_READ};
use spool::Spool;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// The connected devices' read queues and the spool, shared by the index and preview lanes.
pub(crate) struct DeviceReads {
    port: Arc<dyn DevicePort>,
    queues: Mutex<HashMap<VolumeId, Arc<DeviceQueue>>>,
    spool: Arc<Spool>,
}

impl std::fmt::Debug for DeviceReads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceReads").finish_non_exhaustive()
    }
}

impl DeviceReads {
    /// Reads through `port`, spooling under the index directory `index_dir`. It asks the port
    /// for nothing and touches no file.
    pub(crate) fn new(port: Arc<dyn DevicePort>, index_dir: &Path) -> Arc<Self> {
        Self::with_spool(port, index_dir, SPOOL_BYTES)
    }

    /// [`Self::new`] with a spool of `bytes`.
    pub(crate) fn with_spool(port: Arc<dyn DevicePort>, index_dir: &Path, bytes: u64) -> Arc<Self> {
        Arc::new(Self {
            port,
            queues: Mutex::new(HashMap::new()),
            spool: Spool::new(spool::spool_dir(index_dir), bytes),
        })
    }

    /// The port the devices are read through.
    pub(crate) fn port(&self) -> &Arc<dyn DevicePort> {
        &self.port
    }

    /// The read queue of the connected, unlocked device `volume`, opening it on first use, and
    /// drop the queues of the devices that have left. `source-unavailable` for a device that is
    /// not connected or is locked. It reads the port's device list, which waits on nothing.
    pub(crate) fn queue(&self, volume: &VolumeId) -> Result<Arc<DeviceQueue>, Error> {
        let connected: Vec<(VolumeId, luxforge_devices::DeviceInfo)> = self
            .port
            .devices()
            .into_iter()
            .map(|device| (device_volume(device.id.as_str()), device))
            .collect();
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        queues.retain(|held, _| connected.iter().any(|(id, _)| id == held));
        let Some((_, device)) = connected.iter().find(|(id, _)| id == volume) else {
            return Err(Error::source_unavailable(format!(
                "no device {volume} is connected"
            )));
        };
        if device.locked {
            return Err(Error::source_unavailable(format!(
                "{} is locked: unlock it and trust this computer",
                device.name
            )));
        }
        Ok(queues
            .entry(volume.clone())
            .or_insert_with(|| {
                Arc::new(DeviceQueue::new(
                    self.port.open(&device.id),
                    device.name.clone(),
                ))
            })
            .clone())
    }

    /// Wake every caller waiting on a device's queue or on the spool to look at its work's
    /// cancellation again: called after a cancel, as the development's waiters are woken.
    pub(crate) fn wake(&self) {
        let queues: Vec<Arc<DeviceQueue>> = self
            .queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for queue in queues {
            queue.wake();
        }
        self.spool.wake();
    }

    /// The device file at `locator`, known by `signature`, read in `class`'s order for work
    /// `stop` cancels.
    pub(crate) fn file(
        self: &Arc<Self>,
        locator: &DeviceLocator,
        signature: FileSignature,
        class: ReadClass,
        stop: Stop,
    ) -> DeviceFile {
        DeviceFile {
            reads: self.clone(),
            locator: locator.clone(),
            signature,
            class,
            stop,
        }
    }

    /// The spool's bytes now, the most it ever held, and how many files it filled.
    #[cfg(test)]
    pub(crate) fn spool_usage(&self) -> (u64, u64, u64) {
        self.spool.usage()
    }

    /// The queues open now, by device.
    #[cfg(test)]
    pub(crate) fn queues(&self) -> Vec<(VolumeId, Arc<DeviceQueue>)> {
        self.queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(volume, queue)| (volume.clone(), queue.clone()))
            .collect()
    }
}

/// A device file opened for reading.
pub(crate) enum Opened {
    /// Read by ranges, through the device's queue.
    Ranged(DeviceSource),
    /// Handed over whole, by a device that does not read parts of files: the spooled file.
    Whole(Spooled),
}

/// One file on a connected device, for one piece of work.
pub(crate) struct DeviceFile {
    reads: Arc<DeviceReads>,
    locator: DeviceLocator,
    signature: FileSignature,
    class: ReadClass,
    stop: Stop,
}

impl DeviceFile {
    /// The file's name, for messages.
    fn name(&self) -> &str {
        self.locator.name()
    }

    /// The device's name, when its queue is open; it asks the port for nothing.
    fn device_name(&self) -> String {
        self.reads
            .queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(self.locator.device())
            .map_or_else(|| "its device".to_owned(), |queue| queue.name().to_owned())
    }

    /// A device's failure as this file's error: a cancelled read `cancelled`, the spool's disk
    /// its own error, and everything the device did — left, locked, errored, lost the file —
    /// `source-unavailable`.
    pub(crate) fn failed(&self, error: &DeviceError) -> Error {
        match error {
            DeviceError::Cancelled => Error::cancelled("the device read was cancelled"),
            DeviceError::NotFound => Error::source_unavailable(format!(
                "{} is no longer on {}",
                self.name(),
                self.device_name()
            )),
            DeviceError::Io { kind, .. } => file_error(self.name(), *kind),
            other => Error::source_unavailable(format!(
                "{} cannot be read from {}: {other}",
                self.name(),
                self.device_name()
            )),
        }
    }

    /// The file's thumbnail as the device stores it, or none when it has none.
    pub(crate) fn thumbnail(&self) -> Result<Option<Vec<u8>>, Error> {
        let queue = self.reads.queue(self.locator.device())?;
        match queue.thumbnail(self.locator.object(), self.class, &self.stop) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(DeviceError::NoThumbnail) => Ok(None),
            Err(error) => Err(self.failed(&error)),
        }
    }

    /// Open the file: by ranges where the device reads parts of files, which its first block
    /// tells, else whole through the spool.
    pub(crate) fn open(&self) -> Result<Opened, Error> {
        let queue = self.reads.queue(self.locator.device())?;
        if queue.part_reads() != Some(false) {
            let source = DeviceSource::new(
                queue.clone(),
                self.locator.object(),
                self.signature.len,
                self.class,
                self.stop.clone(),
            );
            match source.prime() {
                Ok(()) => return Ok(Opened::Ranged(source)),
                Err(DeviceError::PartReadsUnsupported) => {}
                Err(error) => return Err(self.failed(&error)),
            }
        }
        self.spooled().map(Opened::Whole)
    }

    /// Where the file is spooled, whether or not it is there now: what names its development.
    pub(crate) fn spool_path(&self) -> PathBuf {
        self.reads
            .spool
            .path(&Spool::name(&self.locator, &self.signature))
    }

    /// The whole file in the spool, held until the answer is dropped: the one there already,
    /// else read from the device, by ranges where it reads them and handed over whole where it
    /// does not.
    pub(crate) fn spooled(&self) -> Result<Spooled, Error> {
        let queue = self.reads.queue(self.locator.device())?;
        let name = Spool::name(&self.locator, &self.signature);
        self.reads
            .spool
            .hold(&name, &self.signature, &self.stop, |path| {
                if queue.part_reads() != Some(false) {
                    match self.read_to(&queue, path) {
                        Err(DeviceError::PartReadsUnsupported) => {}
                        Ok(written) => return written,
                        Err(error) => return Err(self.failed(&error)),
                    }
                }
                queue
                    .fetch(self.locator.object(), path, self.class, &self.stop)
                    .map(drop)
                    .map_err(|error| self.failed(&error))
            })
    }

    /// Write the file to `path` a range at a time, through a temporary file beside it. The
    /// device's failure is the outer error; the disk's the inner.
    fn read_to(&self, queue: &DeviceQueue, path: &Path) -> Result<Result<(), Error>, DeviceError> {
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".part");
        let temporary = PathBuf::from(temporary);
        let failed = |error: std::io::Error| file_error(temporary.display(), error.kind());
        let mut file = match fs::File::create(&temporary) {
            Ok(file) => file,
            Err(error) => return Ok(Err(failed(error))),
        };
        let mut offset = 0;
        let written = loop {
            let rest = self.signature.len - offset;
            if rest == 0 {
                break Ok(());
            }
            let length = usize::try_from(rest).map_or(MAX_READ, |rest| rest.min(MAX_READ));
            let bytes = match queue.read(
                self.locator.object(),
                offset,
                length,
                self.class,
                &self.stop,
            ) {
                Ok(bytes) => bytes,
                Err(error) => {
                    drop(file);
                    let _ = fs::remove_file(&temporary);
                    return Err(error);
                }
            };
            if bytes.is_empty() {
                // The device holds fewer bytes than it listed: the spool refuses the file.
                break Ok(());
            }
            if let Err(error) = file.write_all(&bytes) {
                break Err(failed(error));
            }
            offset += bytes.len() as u64;
        };
        drop(file);
        let written = written.and_then(|()| fs::rename(&temporary, path).map_err(failed));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        Ok(written)
    }
}
