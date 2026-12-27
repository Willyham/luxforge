//! Copying everything off a connected camera or phone, or off a camera card, into a folder
//! (`docs/design/connected-cameras.md`, "Copying everything to a folder", and
//! `docs/design/catalog.md`, "Copying a card to a folder"): the work of a `device-sync` or a
//! `card-sync` job, on a thread of its own, never the owner's. What the files are read from is a
//! [`SyncSource`]: a connected device ([`device`]) or a mounted card ([`card`]); everything else is
//! the same for both, here.
//!
//! - **What.** Every file the source lists (not the index's supported kinds alone), photographs,
//!   videos and anything else, but names starting with `.`, each at its own place on the source
//!   under the folder: `<folder>/DCIM/100_FUJI/DSCF0001.RAF`.
//! - **Or only some.** The files the request's `targets` came to, resolved by the owner, in place of
//!   all of them; one the source no longer lists is a failure, never left out silently.
//! - **A sync.** A file already there with the source file's length is skipped without reading the
//!   source. Anything else already there is a conflict: reported, never read, replaced or renamed
//!   over.
//! - **The copy** is the Develop copy engine's ([`copy::Partial`]): a hidden temporary file beside
//!   the destination, filled by the source, flushed, given the file's date, read back and held to
//!   the SHA-256 of the bytes read, then renamed without replacing anything.
//! - **Ends.** A file that fails is reported and the rest carry on. A source that leaves, or a
//!   destination that fills up or goes away, ends the job with what it copied and says why. A
//!   cancel stops at the next range and keeps every finished copy.
//!
//! Nothing here touches the catalog or the index, and nothing is written to a source.
pub(crate) mod card;
pub(crate) mod device;

use crate::{
    Error, ErrorKind,
    catalog_types::{DeviceKey, SyncFailure, SyncReport, VolumeId},
    jobs::JobControl,
    library::develop::copy::{self, Partial},
};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    io::ErrorKind as IoErrorKind,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

/// The most conflicts, and the most failures, a report names; it counts every one.
pub(crate) const MAX_REPORTED: usize = 100;

/// One sync: everything a source lists, or the files of `only`, into `folder`.
pub(crate) struct FolderSync {
    pub control: Arc<JobControl>,
    /// What the source is called, for the messages.
    pub label: String,
    pub folder: PathBuf,
    /// The only files to copy, by their paths on the source; `None` copies every file.
    pub only: Option<Arc<BTreeSet<String>>>,
}

/// What a sync copies from.
pub(crate) trait SyncSource {
    /// What the report names it by: a device, or a card's volume.
    fn identity(&self) -> (Option<DeviceKey>, Option<VolumeId>);

    /// Everything it holds, cancellable.
    fn list(&self, sync: &FolderSync) -> Result<Listing, Error>;

    /// Write `file`'s bytes to `partial`'s temporary name, settled and verified, reporting the
    /// bytes written so far. `buffer` is kept from one file to the next.
    fn fill(
        &mut self,
        sync: &FolderSync,
        file: &SyncFile,
        partial: &Partial,
        buffer: &mut Vec<u8>,
        progress: &dyn Fn(u64),
    ) -> Result<(), Trouble>;

    /// Whether `folder`, which need not exist, is on the source itself, where nothing is written.
    fn holds(&self, _folder: &Path) -> bool {
        false
    }
}

/// What a source lists.
#[derive(Default)]
pub(crate) struct Listing {
    pub files: Vec<SyncFile>,
    /// The places that could not be listed, and why.
    pub unlisted: Vec<(String, String)>,
}

/// One file of a source.
pub(crate) struct SyncFile {
    /// Its path on the source, `/`-separated.
    pub path: String,
    pub length: u64,
    /// The date its copy is given.
    pub modified: Option<SystemTime>,
}

impl SyncFile {
    /// Its folder on the source and its name.
    fn parts(&self) -> (&str, &str) {
        self.path.rsplit_once('/').unwrap_or(("", &self.path))
    }
}

/// What one file came to.
enum Done {
    Copied,
    Skipped,
    Conflict,
}

/// Why a file was not copied.
pub(crate) enum Trouble {
    /// This file's own failure: the rest carry on.
    File(String),
    /// Nothing more can be copied, and why.
    Stop(String),
    /// The job was cancelled.
    Cancelled,
}

/// A file still to be copied, and where to.
struct Wanted {
    file: SyncFile,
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

impl FolderSync {
    /// Copy everything off `source`, blocking the calling thread: the job's work.
    pub(crate) fn run(self, mut source: impl SyncSource) -> Result<SyncReport, Error> {
        self.control.set_phase("listing");
        self.control
            .set_progress(None, &format!("Listing {}", self.label));
        let Listing {
            mut files,
            unlisted,
        } = source.list(&self)?;
        files.retain(|file| !file.parts().1.starts_with('.'));
        let mut lost = Vec::new();
        if let Some(only) = &self.only {
            files.retain(|file| only.contains(&file.path));
            let listed: BTreeSet<&String> = files.iter().map(|file| &file.path).collect();
            let gone = only.iter().filter(|path| !listed.contains(path));
            lost.extend(gone.map(|path| {
                let error = format!("it is no longer on {}", self.label);
                (path.clone(), error)
            }));
        } else {
            lost = unlisted;
        }
        files.sort_by(|a, b| a.parts().cmp(&b.parts()));

        let (device_id, volume_id) = source.identity();
        let mut report = SyncReport {
            device_id,
            volume_id,
            folder: self.folder.clone(),
            files: count(files.len() + lost.len()),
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
        for (path, error) in lost {
            failed(&mut report, path, error);
        }
        let mut wanted = Vec::new();
        for file in files {
            self.control.checkpoint()?;
            let Some(to) = self.destination(&file.path) else {
                let error = format!("{} names no file this computer can hold", file.path);
                failed(&mut report, file.path, error);
                continue;
            };
            match there(&to, file.length) {
                Ok(There::Nothing) => wanted.push(Wanted { file, to }),
                Ok(There::Same) => report.skipped += 1,
                Ok(There::Other) => conflict(&mut report, file.path),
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
            match self.copy(&mut source, &wanted, &mut buffer, &progress) {
                Ok(Done::Copied) => {
                    report.copied += 1;
                    report.bytes += wanted.file.length;
                }
                Ok(Done::Skipped) => report.skipped += 1,
                Ok(Done::Conflict) => conflict(&mut report, wanted.file.path),
                Err(Trouble::File(error)) => failed(&mut report, wanted.file.path, error),
                Err(Trouble::Stop(why)) => {
                    report.stopped = Some(why);
                    break;
                }
                Err(Trouble::Cancelled) => return Err(self.control.cancelled_error()),
            }
            before += wanted.file.length;
        }
        report.not_copied = report.files - report.copied - report.skipped;
        Ok(report)
    }

    /// Where the source's file at `path` goes: its own place under the folder, never outside it.
    fn destination(&self, path: &str) -> Option<PathBuf> {
        let mut to = self.folder.clone();
        for part in path.trim_matches('/').split('/') {
            let mut components = Path::new(part).components();
            match (components.next(), components.next()) {
                (Some(Component::Normal(name)), None) if name == OsStr::new(part) => to.push(name),
                _ => return None,
            }
        }
        Some(to)
    }

    /// Fill a temporary file beside the destination from the source, and put it in place. It is
    /// deleted unless it is placed.
    fn copy(
        &self,
        source: &mut impl SyncSource,
        wanted: &Wanted,
        buffer: &mut Vec<u8>,
        progress: &dyn Fn(u64),
    ) -> Result<Done, Trouble> {
        let Wanted { file, to } = wanted;
        // A folder that went away (its volume was taken out) is not made again elsewhere.
        if !self.folder.is_dir() {
            return Err(Trouble::Stop(format!(
                "{} is no longer there",
                self.folder.display()
            )));
        }
        // Looked at again: a device may list one place twice, and the folder is the person's.
        match there(to, file.length) {
            Ok(There::Same) => return Ok(Done::Skipped),
            Ok(There::Other) => return Ok(Done::Conflict),
            Ok(There::Nothing) | Err(_) => {}
        }
        let parent = to.parent().unwrap_or(&self.folder);
        // A link in the folder may lead back.
        if source.holds(parent) {
            return Err(Trouble::File(format!(
                "{} is on {} itself",
                parent.display(),
                self.label
            )));
        }
        let partial = Partial::reserve(parent, OsStr::new(file.parts().1))
            .map_err(|error| self.local(error))?;
        source.fill(self, file, &partial, buffer, progress)?;
        self.control
            .checkpoint()
            .map_err(|error| self.local(error))?;
        if partial.place_exactly().map_err(|error| self.local(error))? {
            return Ok(Done::Copied);
        }
        Ok(match there(to, file.length) {
            Ok(There::Same) => Done::Skipped,
            _ => Done::Conflict,
        })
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
mod tests {
    use super::*;

    #[test]
    fn folder_sync_groups_its_counts() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(120), "120");
        assert_eq!(grouped(2587), "2,587");
        assert_eq!(grouped(1_000_000), "1,000,000");
    }
}
