//! Copying everything off a connected camera or phone into a folder (`docs/design/connected-cameras.md`,
//! "Copying everything to a folder"): the work of a `device-sync` job, on a thread of its own, never
//! the owner's.
//!
//! - **What.** Every file the device's listing reports (the port's own, not the index's supported
//!   kinds), photographs, videos and anything else, but names starting with `.`, each at its own
//!   place on the device under the folder: `<folder>/DCIM/100_FUJI/DSCF0001.RAF`.
//! - **Or only some.** The files the request's `targets` came to, resolved by the owner, in place of
//!   all of them; one the device no longer lists is a failure, never left out silently.
//! - **A sync.** A file already there with the device file's length is skipped without reading the
//!   device. Anything else already there is a conflict: reported, never read, replaced or renamed
//!   over.
//! - **The copy** is the Develop copy engine's ([`copy::Partial`]): a hidden temporary file beside
//!   the destination, flushed, given the device's date, read back and held to the SHA-256 of the
//!   bytes the device sent, then renamed without replacing anything. A device without part reads
//!   fetches each whole file straight to the temporary file; its bytes never pass through here, so
//!   that copy is held to the listed length alone.
//! - **Manners.** One range of at most [`MAX_READ`] is held at a time, asked at background priority,
//!   behind everything a person is looking at; a full device queue is asked again after a pause.
//! - **Ends.** A file that fails is reported and the rest carry on. A device that leaves or locks, or
//!   a destination that fills up or goes away, ends the job with what it copied and says why. A
//!   cancel stops at the next range and keeps every finished copy.
//!
//! Nothing here touches the catalog or the index, and nothing is sent to the device but its listing,
//! reads and whole-file fetches.
use crate::{
    Error, ErrorKind,
    catalog_types::{DeviceKey, DeviceLocator, SyncFailure, SyncReport},
    device_source::{DeviceFileReader, device_gone},
    export::metadata::header::PositionalRead,
    jobs::JobControl,
    library::develop::copy::{self, Partial},
};
use luxforge_devices::{Device, DeviceError, DeviceFile, MAX_READ, Pending, Priority};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    io::{ErrorKind as IoErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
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

/// The most conflicts, and the most failures, a report names; it counts every one.
pub(crate) const MAX_REPORTED: usize = 100;

/// One sync: everything on `device`, or the files of `only`, into `folder`.
pub(crate) struct DeviceSync {
    pub control: Arc<JobControl>,
    pub device: Device,
    pub key: DeviceKey,
    /// What the device calls itself, for its messages.
    pub label: String,
    /// Whether the device answers part reads, as the port last said; `None` before it said.
    pub part_reads: Option<bool>,
    pub folder: PathBuf,
    /// The only files to copy, by their paths on the device; `None` copies every file.
    pub only: Option<Arc<BTreeSet<String>>>,
}

/// What one file came to.
enum Done {
    Copied,
    Skipped,
    Conflict,
}

/// Why a file was not copied.
enum Trouble {
    /// This file's own failure: the rest carry on.
    File(String),
    /// Nothing more can be copied, and why.
    Stop(String),
    /// The job was cancelled.
    Cancelled,
}

/// A file still to be copied, and where to.
struct Wanted {
    file: DeviceFile,
    to: PathBuf,
}

/// What is at a file's destination now.
enum There {
    Nothing,
    Same,
    Other,
}

fn there(to: &Path, length: u64) -> std::io::Result<There> {
    match to.symlink_metadata() {
        Ok(metadata) if metadata.is_file() && metadata.len() == length => Ok(There::Same),
        Ok(_) => Ok(There::Other),
        Err(error) if error.kind() == IoErrorKind::NotFound => Ok(There::Nothing),
        Err(error) => Err(error),
    }
}

impl DeviceSync {
    /// Copy everything, blocking the calling thread: the job's work.
    pub(crate) fn run(mut self) -> Result<SyncReport, Error> {
        self.control.set_phase("listing");
        self.control
            .set_progress(None, &format!("Listing {}", self.label));
        let mut files = self.list()?;
        files.retain(|file| !file.name.starts_with('.'));
        let mut gone = Vec::new();
        if let Some(only) = &self.only {
            files.retain(|file| only.contains(&file.path()));
            let listed: BTreeSet<String> = files.iter().map(DeviceFile::path).collect();
            gone.extend(only.difference(&listed).cloned());
        }
        files.sort_by(|a, b| (&a.folder, &a.name).cmp(&(&b.folder, &b.name)));

        let mut report = SyncReport {
            device_id: self.key,
            folder: self.folder.clone(),
            files: count(files.len() + gone.len()),
            copied: 0,
            skipped: 0,
            not_copied: 0,
            conflict_count: 0,
            conflicts: Vec::new(),
            failed_count: 0,
            failed: Vec::new(),
            bytes: 0,
            stopped: None,
        };
        for path in gone {
            failed(
                &mut report,
                path,
                format!("it is no longer on {}", self.label),
            );
        }
        let mut wanted = Vec::new();
        for file in files {
            self.control.checkpoint()?;
            let path = file.path();
            let to = match self.destination(&path) {
                Ok(to) => to,
                Err(error) => {
                    failed(&mut report, path, error.detail);
                    continue;
                }
            };
            match there(&to, file.length) {
                Ok(There::Nothing) => wanted.push(Wanted { file, to }),
                Ok(There::Same) => report.skipped += 1,
                Ok(There::Other) => conflict(&mut report, path),
                // Such as a file where a folder is to be: the copy says what is wrong.
                Err(_) => wanted.push(Wanted { file, to }),
            }
        }
        let total: u64 = wanted.iter().map(|wanted| wanted.file.length).sum();
        copy::preflight_folder("the folder", &self.folder, total, None)?;

        self.control.set_phase("copying");
        let mut buffer = Vec::new();
        let mut before = 0_u64;
        let of = wanted.len();
        for (at, wanted) in wanted.into_iter().enumerate() {
            self.control.checkpoint()?;
            let message = format!("Copying {} of {}", grouped(at + 1), grouped(of));
            let progress = |bytes: u64| {
                let fraction = (total > 0).then(|| (before + bytes) as f64 / total as f64);
                self.control.set_progress(fraction, &message);
            };
            progress(0);
            let (done, whole) = self.copy(&wanted, &mut buffer, &progress);
            match done {
                Ok(Done::Copied) => {
                    report.copied += 1;
                    report.bytes += wanted.file.length;
                }
                Ok(Done::Skipped) => report.skipped += 1,
                Ok(Done::Conflict) => conflict(&mut report, wanted.file.path()),
                Err(Trouble::File(error)) => failed(&mut report, wanted.file.path(), error),
                Err(Trouble::Stop(why)) => {
                    report.stopped = Some(why);
                    break;
                }
                Err(Trouble::Cancelled) => return Err(self.control.cancelled_error()),
            }
            before += wanted.file.length;
            if whole {
                self.part_reads = Some(false);
            }
        }
        report.not_copied = report.files - report.copied - report.skipped;
        Ok(report)
    }

    /// The device's whole listing. What is to be copied is decided once, so a device still
    /// reporting its files is waited for, saying how many it has so far; its thread serves
    /// everything else meanwhile.
    fn list(&self) -> Result<Vec<DeviceFile>, Error> {
        self.whole_listing().map_err(|error| match error {
            DeviceError::Cancelled => self.control.cancelled_error(),
            error if device_gone(&error) => {
                Error::source_unavailable(format!("{} is not available: {error}", self.label))
            }
            error => Error::file_access(format!("{} could not be listed: {error}", self.label)),
        })
    }

    fn whole_listing(&self) -> Result<Vec<DeviceFile>, DeviceError> {
        loop {
            // A listing asked for before the device is complete could only be partial, but a
            // device that has reported nothing yet, or is locked, answers how it stands.
            let now = self.device.progress()?;
            if now.complete || now.files == 0 {
                let pending = self.ask(|| self.device.list(PRIORITY))?;
                let listing = self.answer(&pending)?;
                if listing.complete {
                    return Ok(listing.files);
                }
            } else {
                self.control.set_progress(
                    None,
                    &format!(
                        "Listing {}, {} files so far",
                        self.label,
                        grouped(now.files)
                    ),
                );
            }
            if self.control.wait_cancelled(LISTING_POLL) {
                return Err(DeviceError::Cancelled);
            }
        }
    }

    /// Where the device's file at `path` goes: its own place under the folder, never outside it.
    fn destination(&self, path: &str) -> Result<PathBuf, Error> {
        let locator = DeviceLocator::new(self.key, path)?;
        let mut to = self.folder.clone();
        for part in locator.path.split('/') {
            let mut components = Path::new(part).components();
            match (components.next(), components.next()) {
                (Some(std::path::Component::Normal(name)), None) if name == OsStr::new(part) => {
                    to.push(name)
                }
                _ => {
                    return Err(Error::validation(format!(
                        "{path} names no file this computer can hold"
                    )));
                }
            }
        }
        Ok(to)
    }

    /// Copy one file, and say whether the device was found to answer no part reads.
    fn copy(
        &self,
        wanted: &Wanted,
        buffer: &mut Vec<u8>,
        progress: &dyn Fn(u64),
    ) -> (Result<Done, Trouble>, bool) {
        if self.part_reads != Some(false) {
            match self.copy_with(wanted, |partial| {
                self.read(wanted, partial, buffer, progress)
            }) {
                Err(Failed::NoPartReads) => {}
                Err(Failed::Trouble(trouble)) => return (Err(trouble), false),
                Ok(done) => return (Ok(done), false),
            }
        }
        let done = self.copy_with(wanted, |partial| self.fetch(wanted, partial, progress));
        (
            done.map_err(|failed| match failed {
                Failed::Trouble(trouble) => trouble,
                Failed::NoPartReads => Trouble::File(DeviceError::NoPartReads.to_string()),
            }),
            true,
        )
    }

    /// Fill a temporary file beside the destination with `fill`, and put it in place. It is deleted
    /// unless it is placed.
    fn copy_with(
        &self,
        wanted: &Wanted,
        fill: impl FnOnce(&Partial) -> Result<(), Failed>,
    ) -> Result<Done, Failed> {
        // A folder that went away (its volume was taken out) is not made again elsewhere.
        if !self.folder.is_dir() {
            return Err(
                Trouble::Stop(format!("{} is no longer there", self.folder.display())).into(),
            );
        }
        // Looked at again: the device may list one place twice, and the folder is the person's.
        match there(&wanted.to, wanted.file.length) {
            Ok(There::Same) => return Ok(Done::Skipped),
            Ok(There::Other) => return Ok(Done::Conflict),
            Ok(There::Nothing) | Err(_) => {}
        }
        let parent = wanted.to.parent().unwrap_or(&self.folder);
        let partial = Partial::reserve(parent, OsStr::new(&wanted.file.name))
            .map_err(|error| self.local(error))?;
        fill(&partial)?;
        self.control
            .checkpoint()
            .map_err(|error| self.local(error))?;
        if partial.place_exactly().map_err(|error| self.local(error))? {
            return Ok(Done::Copied);
        }
        Ok(match there(&wanted.to, wanted.file.length) {
            Ok(There::Same) => Done::Skipped,
            _ => Done::Conflict,
        })
    }

    /// Stream the file into `partial` by ranged reads, and verify what was written against the
    /// SHA-256 of what the device sent.
    fn read(
        &self,
        wanted: &Wanted,
        partial: &Partial,
        buffer: &mut Vec<u8>,
        progress: &dyn Fn(u64),
    ) -> Result<(), Failed> {
        let length = wanted.file.length;
        let mut file = partial.create().map_err(|error| self.local(error))?;
        let (cancelled, waiting) = (self.control.clone(), self.control.clone());
        let mut reader = DeviceFileReader::new(
            self.device.clone(),
            wanted.file.path(),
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
                    Some(failure) => self.device_trouble(failure).into(),
                    None => Trouble::File(error.to_string()).into(),
                });
            }
            hash.update(&*buffer);
            file.write_all(buffer)
                .map_err(|error| self.local(partial.failed(error)))?;
            at += range as u64;
            progress(at);
        }
        partial
            .settle(file, wanted.file.modified.or(wanted.file.created))
            .and_then(|()| partial.verify(&format!("{:x}", hash.finalize()), &self.control))
            .map_err(|error| self.local(error).into())
    }

    /// Have the device's thread copy the whole file to `partial`'s temporary name, and hold it to
    /// the listed length.
    fn fetch(
        &self,
        wanted: &Wanted,
        partial: &Partial,
        progress: &dyn Fn(u64),
    ) -> Result<(), Failed> {
        let path = wanted.file.path();
        let pending = self
            .ask(|| self.device.fetch(&path, partial.temp(), PRIORITY))
            .map_err(|error| self.device_trouble(&error))?;
        let answer = loop {
            if let Some(answer) = pending.wait_timeout(POLL) {
                break answer;
            }
            if self.control.is_cancelled() {
                pending.cancel();
                let _ = pending.wait_timeout(WITHDRAWN);
                return Err(Trouble::Cancelled.into());
            }
            progress(pending.progress());
        };
        let written = answer.map_err(|error| self.device_trouble(&error))?;
        let file = std::fs::File::options()
            .write(true)
            .open(partial.temp())
            .map_err(|error| self.local(partial.failed(error)))?;
        let held = file
            .metadata()
            .map_err(|error| self.local(partial.failed(error)))?
            .len();
        if written != wanted.file.length || held != wanted.file.length {
            return Err(Trouble::File(format!(
                "{} sent {held} bytes of {}",
                self.label, wanted.file.length
            ))
            .into());
        }
        partial
            .settle(file, wanted.file.modified.or(wanted.file.created))
            .map_err(|error| self.local(error).into())
    }

    /// Ask the device, again after a pause while its queue is full, until the job is cancelled.
    fn ask<T>(
        &self,
        request: impl Fn() -> Result<Pending<T>, DeviceError>,
    ) -> Result<Pending<T>, DeviceError> {
        loop {
            if self.control.is_cancelled() {
                return Err(DeviceError::Cancelled);
            }
            match request() {
                Err(DeviceError::Busy) => {
                    self.control.wait_cancelled(POLL);
                }
                answer => return answer,
            }
        }
    }

    /// Wait for an answer, looking at the job's cancel, which withdraws the request.
    fn answer<T>(&self, pending: &Pending<T>) -> Result<T, DeviceError> {
        loop {
            if let Some(answer) = pending.wait_timeout(POLL) {
                return answer;
            }
            if self.control.is_cancelled() {
                pending.cancel();
                return Err(DeviceError::Cancelled);
            }
        }
    }

    /// What a device's refusal means for the job.
    fn device_trouble(&self, error: &DeviceError) -> Trouble {
        if self.control.is_cancelled() || *error == DeviceError::Cancelled {
            return Trouble::Cancelled;
        }
        match error {
            DeviceError::Locked => Trouble::Stop(format!("{} was locked", self.label)),
            error if device_gone(error) => {
                Trouble::Stop(format!("{} was disconnected", self.label))
            }
            DeviceError::Io {
                kind: IoErrorKind::StorageFull | IoErrorKind::QuotaExceeded,
                ..
            } => self.full(),
            error => Trouble::File(error.to_string()),
        }
    }

    /// What a failure to write the copy means for the job.
    fn local(&self, error: Error) -> Trouble {
        match error.kind {
            _ if self.control.is_cancelled() => Trouble::Cancelled,
            ErrorKind::Cancelled => Trouble::Cancelled,
            // `file_error`'s full disk or quota.
            ErrorKind::ResourceLimit => self.full(),
            _ => Trouble::File(error.detail),
        }
    }

    fn full(&self) -> Trouble {
        Trouble::Stop(format!("the volume of {} is full", self.folder.display()))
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

fn conflict(report: &mut SyncReport, path: String) {
    report.conflict_count += 1;
    if report.conflicts.len() < MAX_REPORTED {
        report.conflicts.push(path);
    }
}

fn failed(report: &mut SyncReport, path: String, error: String) {
    report.failed_count += 1;
    if report.failed.len() < MAX_REPORTED {
        report.failed.push(SyncFailure { path, error });
    }
}

fn count(files: usize) -> u32 {
    u32::try_from(files).unwrap_or(u32::MAX)
}

/// A count as a person reads it: "2,587".
fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests;
