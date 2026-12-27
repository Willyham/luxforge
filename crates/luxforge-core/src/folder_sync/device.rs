//! A connected camera or phone as what a `device-sync` job copies from ([`FolderSync`]).
//!
//! - **The files** are the device's own listing, waited for until the device has reported them all.
//! - **Reading.** One range of at most [`MAX_READ`] is held at a time, asked at background priority,
//!   behind everything a person is looking at; a full device queue is asked again after a pause.
//!   What was written is held to the SHA-256 of the bytes the device sent. A device without part
//!   reads fetches each whole file straight to the temporary file; its bytes never pass through
//!   here, so that copy is held to the listed length alone.
//! - **Leaving.** A device that leaves or locks ends the job with what it copied.
//!
//! Nothing is sent to the device but its listing, reads and whole-file fetches.
use super::{FolderSync, Listing, SyncFile, SyncSource, Trouble, grouped};
use crate::{
    Error,
    catalog_types::{DeviceKey, VolumeId},
    device_source::{DeviceFileReader, device_gone},
    export::metadata::header::PositionalRead,
    library::develop::copy::Partial,
};
use luxforge_devices::{Device, DeviceError, DeviceFile, MAX_READ, Pending, Priority};
use sha2::{Digest, Sha256};
use std::{
    io::{ErrorKind as IoErrorKind, Write},
    time::Duration,
};

/// Behind the previews on screen, the loupe and a Develop's own reads.
const PRIORITY: Priority = Priority::Background;

/// How often a wait on the device looks at the job's cancel.
const POLL: Duration = Duration::from_millis(50);

/// How often a sync waiting for the device to report all of its files looks how far it has come.
const LISTING_POLL: Duration = Duration::from_millis(200);

/// How long a withdrawn fetch is waited for, so its file is not placed after its name was cleaned.
const WITHDRAWN: Duration = Duration::from_secs(5);

/// The connected device a sync copies.
pub(crate) struct DeviceFiles {
    pub device: Device,
    pub key: DeviceKey,
    /// Whether the device answers part reads, as the port last said; `None` before it said.
    pub part_reads: Option<bool>,
}

impl SyncSource for DeviceFiles {
    fn identity(&self) -> (Option<DeviceKey>, Option<VolumeId>) {
        (Some(self.key), None)
    }

    /// The device's whole listing. What is to be copied is decided once, so a device still
    /// reporting its files is waited for, saying how many it has so far; its thread serves
    /// everything else meanwhile.
    fn list(&self, sync: &FolderSync) -> Result<Listing, Error> {
        let files = self.whole_listing(sync).map_err(|error| match error {
            DeviceError::Cancelled => sync.control.cancelled_error(),
            error if device_gone(&error) => {
                Error::source_unavailable(format!("{} is not available: {error}", sync.label))
            }
            error => Error::file_access(format!("{} could not be listed: {error}", sync.label)),
        })?;
        Ok(Listing {
            files: files
                .iter()
                .map(|file| SyncFile {
                    path: file.path(),
                    length: file.length,
                    modified: file.modified.or(file.created),
                })
                .collect(),
            unlisted: Vec::new(),
        })
    }

    fn fill(
        &mut self,
        sync: &FolderSync,
        file: &SyncFile,
        partial: &Partial,
        buffer: &mut Vec<u8>,
        progress: &dyn Fn(u64),
    ) -> Result<(), Trouble> {
        if self.part_reads != Some(false) {
            match self.read(sync, file, partial, buffer, progress) {
                Err(Failed::NoPartReads) => self.part_reads = Some(false),
                Err(Failed::Trouble(trouble)) => return Err(trouble),
                Ok(()) => return Ok(()),
            }
            // A fetch writes to a name nothing is at.
            std::fs::remove_file(partial.temp())
                .map_err(|error| sync.local(partial.failed(error)))?;
        }
        self.fetch(sync, file, partial, progress)
    }
}

impl DeviceFiles {
    fn whole_listing(&self, sync: &FolderSync) -> Result<Vec<DeviceFile>, DeviceError> {
        loop {
            // A listing asked for before the device is complete could only be partial, but a
            // device that has reported nothing yet, or is locked, answers how it stands.
            let now = self.device.progress()?;
            if now.complete || now.files == 0 {
                let pending = self.ask(sync, || self.device.list(PRIORITY))?;
                let listing = self.answer(sync, &pending)?;
                if listing.complete {
                    return Ok(listing.files);
                }
            } else {
                sync.control.set_progress(
                    None,
                    &format!(
                        "Listing {}, {} files so far",
                        sync.label,
                        grouped(now.files)
                    ),
                );
            }
            if sync.control.wait_cancelled(LISTING_POLL) {
                return Err(DeviceError::Cancelled);
            }
        }
    }

    /// Stream the file into `partial` by ranged reads, and verify what was written against the
    /// SHA-256 of what the device sent.
    fn read(
        &self,
        sync: &FolderSync,
        file: &SyncFile,
        partial: &Partial,
        buffer: &mut Vec<u8>,
        progress: &dyn Fn(u64),
    ) -> Result<(), Failed> {
        let length = file.length;
        let mut copy = partial.create().map_err(|error| sync.local(error))?;
        let (cancelled, waiting) = (sync.control.clone(), sync.control.clone());
        let mut reader = DeviceFileReader::new(
            self.device.clone(),
            file.path.clone(),
            PRIORITY,
            move || cancelled.is_cancelled(),
        )
        .pausing_when_busy(move |pause| waiting.wait_cancelled(pause));
        let mut hash = Sha256::new();
        let mut at = 0;
        while at < length {
            let range = MAX_READ.min(length - at) as usize;
            buffer.resize(range, 0);
            if let Err(error) = reader.read_exact_at(at, buffer) {
                return Err(match reader.failure() {
                    Some(DeviceError::NoPartReads) => Failed::NoPartReads,
                    Some(failure) => self.device_trouble(sync, failure).into(),
                    None => Trouble::File(error.to_string()).into(),
                });
            }
            hash.update(&*buffer);
            copy.write_all(buffer)
                .map_err(|error| sync.local(partial.failed(error)))?;
            at += range as u64;
            progress(at);
        }
        partial
            .settle(copy, file.modified)
            .and_then(|()| partial.verify(&format!("{:x}", hash.finalize()), &sync.control))
            .map_err(|error| sync.local(error).into())
    }

    /// Have the device's thread copy the whole file to `partial`'s temporary name, and hold it to
    /// the listed length.
    fn fetch(
        &self,
        sync: &FolderSync,
        file: &SyncFile,
        partial: &Partial,
        progress: &dyn Fn(u64),
    ) -> Result<(), Trouble> {
        let pending = self
            .ask(sync, || {
                self.device.fetch(&file.path, partial.temp(), PRIORITY)
            })
            .map_err(|error| self.device_trouble(sync, &error))?;
        let answer = loop {
            if let Some(answer) = pending.wait_timeout(POLL) {
                break answer;
            }
            if sync.control.is_cancelled() {
                pending.cancel();
                let _ = pending.wait_timeout(WITHDRAWN);
                return Err(Trouble::Cancelled);
            }
            progress(pending.progress());
        };
        let written = answer.map_err(|error| self.device_trouble(sync, &error))?;
        let copy = std::fs::File::options()
            .write(true)
            .open(partial.temp())
            .map_err(|error| sync.local(partial.failed(error)))?;
        let held = copy
            .metadata()
            .map_err(|error| sync.local(partial.failed(error)))?
            .len();
        if written != file.length || held != file.length {
            return Err(Trouble::File(format!(
                "{} sent {held} bytes of {}",
                sync.label, file.length
            )));
        }
        partial
            .settle(copy, file.modified)
            .map_err(|error| sync.local(error))
    }

    /// Ask the device, again after a pause while its queue is full, until the job is cancelled.
    fn ask<T>(
        &self,
        sync: &FolderSync,
        request: impl Fn() -> Result<Pending<T>, DeviceError>,
    ) -> Result<Pending<T>, DeviceError> {
        loop {
            if sync.control.is_cancelled() {
                return Err(DeviceError::Cancelled);
            }
            match request() {
                Err(DeviceError::Busy) => {
                    sync.control.wait_cancelled(POLL);
                }
                answer => return answer,
            }
        }
    }

    /// Wait for an answer, looking at the job's cancel, which withdraws the request.
    fn answer<T>(&self, sync: &FolderSync, pending: &Pending<T>) -> Result<T, DeviceError> {
        loop {
            if let Some(answer) = pending.wait_timeout(POLL) {
                return answer;
            }
            if sync.control.is_cancelled() {
                pending.cancel();
                return Err(DeviceError::Cancelled);
            }
        }
    }

    /// What a device's refusal means for the job.
    fn device_trouble(&self, sync: &FolderSync, error: &DeviceError) -> Trouble {
        if sync.control.is_cancelled() || *error == DeviceError::Cancelled {
            return Trouble::Cancelled;
        }
        match error {
            DeviceError::Locked => Trouble::Stop(format!("{} was locked", sync.label)),
            error if device_gone(error) => {
                Trouble::Stop(format!("{} was disconnected", sync.label))
            }
            DeviceError::Io {
                kind: IoErrorKind::StorageFull | IoErrorKind::QuotaExceeded,
                ..
            } => sync.full(),
            error => Trouble::File(error.to_string()),
        }
    }
}

/// Why filling a temporary file failed.
enum Failed {
    /// The device answers no part reads: the file is fetched whole instead.
    NoPartReads,
    Trouble(Trouble),
}

impl From<Trouble> for Failed {
    fn from(trouble: Trouble) -> Self {
        Self::Trouble(trouble)
    }
}

#[cfg(test)]
mod tests;
