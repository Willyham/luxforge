//! Copying on Develop (`docs/design/connected-cameras.md`, "Developing picks"): a pick on a card
//! is copied into the originals folder and the photograph is made of the copy, on the develop
//! lane's worker, one file at a time.
//!
//! - **The read** is the Develop's own ([`read_source`](super::read::read_source)): the source's
//!   bytes are read once, in chunks, their SHA-256 streamed as they arrive. That hash is the
//!   catalog's fingerprint and the one the copy is verified against, so the source is read and
//!   hashed once.
//! - **The folder** is `<originals>/<YYYY>/<YYYY-MM-DD>` by the photograph's camera-local capture
//!   day, as its header records it and its catalog day folder is named from, or
//!   `<originals>/Undated` with no capture time ([`dated_folder`]).
//! - **The name** is the source's. A file already there with that name, its length and its bytes
//!   (length first, then SHA-256) is used as it is, with no copy. One with other bytes is never
//!   touched: the copy takes the next free suffix (`DSCF0001-2.RAF`, `-3`, …), and a suffixed file
//!   with the same bytes is used as it is too, so a Develop again finds the copy an earlier one made.
//! - **The copy** ([`stage`]) is written to a hidden temporary file in its folder in chunks,
//!   cancellable between them, flushed to disk, read back and its SHA-256 compared, and given the
//!   source's modification time. A copy that does not verify is deleted, refused with the
//!   file-access refusal (`read-error`). It is put in place ([`Staged::place`]) only once the pick
//!   is otherwise ready, by a rename that never replaces a file
//!   ([`luxforge_process::disk::rename_no_replace`]); a name taken meanwhile moves it to the next
//!   suffix. A temporary file is deleted when its copy is cancelled, fails or is not placed.
//! - **Room** ([`preflight`]): before the first copy, the originals folder is made and written to,
//!   and the bytes to copy are held to its volume's free space.
//!
//! Nothing here writes, renames or deletes anything but files it made in the folder copied to.
//! Copying everything off a connected device or a card (`folder_sync.rs`) writes its files through the same
//! [`Partial`], [`preflight_folder`] and verification.
use super::read::CopySource;
use crate::{
    Error,
    atomic_file::{file_error, flush, sync_dir},
    catalog_types::LocalDay,
    jobs::JobControl,
    library::locate::{CHUNK, Phase},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, FileTimes, OpenOptions},
    io::{ErrorKind as IoErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The folder copies with no capture time go into.
pub(crate) const UNDATED: &str = "Undated";

/// The most suffixes a name takes before a copy gives up looking for a free one.
const MAX_SUFFIX: u32 = 10_000;

/// The ending of a copy's temporary file, which is hidden and named after the copy.
const PARTIAL: &str = "luxforge-partial";

/// The folder a copy of a photograph captured on `day` goes into, under `originals`.
pub(crate) fn dated_folder(originals: &Path, day: Option<LocalDay>) -> PathBuf {
    match day {
        Some(day) => {
            let (year, month, date) = day.ymd();
            originals
                .join(format!("{year:04}"))
                .join(format!("{year:04}-{month:02}-{date:02}"))
        }
        None => originals.join(UNDATED),
    }
}

/// Make the originals folder and prove it can be written, then hold `bytes` to its volume's free
/// space: [`preflight_folder`] of it.
pub(crate) fn preflight(originals: &Path, bytes: u64, available: Option<u64>) -> Result<(), Error> {
    preflight_folder("the originals folder", originals, bytes, available)
}

/// Make the folder copies go to and prove it can be written, then hold `bytes` to its volume's free
/// space (`available`, when a test says it, else the volume's own): the file-access refusal
/// (`read-error`) naming the folder, called `role`, when it cannot be made or written,
/// `resource-limit` naming both figures when the bytes do not fit. Writes nothing but a probe it
/// deletes.
pub(crate) fn preflight_folder(
    role: &str,
    originals: &Path,
    bytes: u64,
    available: Option<u64>,
) -> Result<(), Error> {
    let unwritable = |what: &str, error: std::io::Error| {
        Error::file_access(format!(
            "{role} {} cannot be {what}: {}",
            originals.display(),
            error.kind()
        ))
        .with_data(json!({"folder": originals}))
    };
    fs::create_dir_all(originals).map_err(|error| unwritable("created", error))?;
    let probe = originals.join(format!(".luxforge-probe-{}", uuid::Uuid::new_v4().simple()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|error| unwritable("written", error))?;
    let _ = fs::remove_file(&probe);
    let available = match available {
        Some(available) => available,
        None => luxforge_process::disk::available_bytes(originals)
            .map_err(|error| file_error("cannot read the free disk space", error.kind()))?,
    };
    if bytes > available {
        return Err(Error::resource_limit(format!(
            "the copies need {} and the volume of {} has {} free",
            size(bytes),
            originals.display(),
            size(available)
        ))
        .with_data(json!({
            "copy_bytes": bytes,
            "available_bytes": available,
            "folder": originals,
        })));
    }
    Ok(())
}

/// A byte count as a person reads it: "1.4 GB", "820 MB".
fn size(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    let mb = bytes as f64 / MB;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else if mb >= 1.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{bytes} bytes")
    }
}

/// One file's bytes as a Develop read them, with what a copy of them keeps.
pub(crate) struct Bytes<'a> {
    pub bytes: &'a [u8],
    /// Their SHA-256, as fingerprints are stored.
    pub fingerprint: &'a str,
    /// The source's file name.
    pub name: &'a OsStr,
    /// The source's modification time.
    pub modified: SystemTime,
}

impl<'a> Bytes<'a> {
    /// The bytes `source` answered, with its name and modification time.
    pub(crate) fn of(source: &'a dyn CopySource, bytes: &'a [u8], fingerprint: &'a str) -> Self {
        Self {
            bytes,
            fingerprint,
            name: source.name(),
            modified: source.modified(),
        }
    }
}

/// A copy ready to be put in place.
#[derive(Debug)]
pub(crate) enum Staged {
    /// A file already in its folder with its name, or a suffixed one, and its bytes.
    Existing(PathBuf),
    /// A verified temporary file, to be renamed to the first free name from `name`.
    Written(Partial),
}

/// A copy's temporary file, deleted when it is dropped before it is placed.
#[derive(Debug)]
pub(crate) struct Partial {
    temp: PathBuf,
    folder: PathBuf,
    name: OsString,
    placed: bool,
}

impl Drop for Partial {
    fn drop(&mut self) {
        if !self.placed {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

impl Partial {
    /// Name a hidden temporary file in `folder` for the copy to be called `name`, making the folder
    /// when it is not there. Nothing is at that name yet; whatever is written there is deleted
    /// unless it is placed.
    pub(crate) fn reserve(folder: &Path, name: &OsStr) -> Result<Self, Error> {
        fs::create_dir_all(folder).map_err(|error| {
            Error::file_access(format!(
                "cannot make the folder {} for {}: {}",
                folder.display(),
                Path::new(name).display(),
                error.kind()
            ))
            .with_data(json!({"folder": folder}))
        })?;
        Ok(Self {
            temp: folder.join(format!(
                ".{}.{}.{PARTIAL}",
                Path::new(name).display(),
                uuid::Uuid::new_v4().simple()
            )),
            folder: folder.to_path_buf(),
            name: name.to_os_string(),
            placed: false,
        })
    }

    /// The temporary file's path.
    pub(crate) fn temp(&self) -> &Path {
        &self.temp
    }

    /// Create the temporary file, to be written.
    pub(crate) fn create(&self) -> Result<File, Error> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.temp)
            .map_err(|error| {
                Error::file_access(format!(
                    "cannot write in {}: {}",
                    self.folder.display(),
                    error.kind()
                ))
                .with_data(json!({"folder": self.folder}))
            })
    }

    /// A failure to write the copy.
    pub(crate) fn failed(&self, error: std::io::Error) -> Error {
        file_error(
            format!(
                "cannot copy {} to {}",
                Path::new(&self.name).display(),
                self.folder.display()
            ),
            error.kind(),
        )
    }

    /// Flush the written `file` to disk and give it `modified`, when the source has one.
    pub(crate) fn settle(&self, file: File, modified: Option<SystemTime>) -> Result<(), Error> {
        flush(&file).map_err(|error| self.failed(error))?;
        if let Some(modified) = modified {
            file.set_times(FileTimes::new().set_modified(modified))
                .map_err(|error| self.failed(error))?;
        }
        Ok(())
    }

    /// Read the temporary file back and hold its SHA-256 to `fingerprint`, its source's.
    pub(crate) fn verify(&self, fingerprint: &str, control: &JobControl) -> Result<(), Error> {
        if digest(&self.temp, control)? == fingerprint {
            return Ok(());
        }
        Err(Error::file_access(format!(
            "the copy of {} to {} did not verify: its bytes differ from the source's",
            Path::new(&self.name).display(),
            self.folder.display()
        ))
        .with_data(json!({"folder": self.folder})))
    }

    /// Rename the copy to `name` in its folder, never replacing anything: `false`, leaving it
    /// temporary, when the name is taken.
    fn rename(&mut self, name: &OsStr) -> Result<bool, Error> {
        let to = self.folder.join(name);
        match luxforge_process::disk::rename_no_replace(&self.temp, &to) {
            Ok(()) => {
                self.placed = true;
                sync_dir(&self.folder).map_err(|error| {
                    file_error(
                        format!("cannot flush {}", self.folder.display()),
                        error.kind(),
                    )
                })?;
                Ok(true)
            }
            Err(error) if error.kind() == IoErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(file_error(
                format!("cannot put the copy {} in place", to.display()),
                error.kind(),
            )),
        }
    }

    /// Put the copy in place under its own name alone: `false`, deleting the temporary file, when
    /// something is there already.
    pub(crate) fn place_exactly(mut self) -> Result<bool, Error> {
        let name = self.name.clone();
        self.rename(&name)
    }
}

impl Staged {
    /// Put the copy in place and answer its path: an existing file as it is; a temporary file
    /// renamed, never replacing anything, to its name or the first suffix free when it is renamed.
    pub(crate) fn place(self) -> Result<PathBuf, Error> {
        let mut partial = match self {
            Self::Existing(path) => return Ok(path),
            Self::Written(partial) => partial,
        };
        for suffix in 1..=MAX_SUFFIX {
            let name = suffixed(&partial.name, suffix);
            if partial.rename(&name)? {
                return Ok(partial.folder.join(name));
            }
        }
        Err(no_free_name(&partial.folder, &partial.name))
    }
}

/// `name` with the suffix `n`, before its extension: the name itself for 1, `DSCF0001-2.RAF` for 2.
fn suffixed(name: &OsStr, n: u32) -> OsString {
    if n == 1 {
        return name.to_os_string();
    }
    let path = Path::new(name);
    let mut out = path.file_stem().unwrap_or(name).to_os_string();
    out.push(format!("-{n}"));
    if let Some(extension) = path.extension() {
        out.push(".");
        out.push(extension);
    }
    out
}

fn no_free_name(folder: &Path, name: &OsStr) -> Error {
    Error::resource_limit(format!(
        "{} holds {MAX_SUFFIX} files named after {}",
        folder.display(),
        Path::new(name).display()
    ))
}

/// Prepare the copy of `source` into `folder`, made when it is not there: the first file of its
/// name and its suffixes that has its length and bytes, used as it is; otherwise a temporary file
/// written from its bytes in [`CHUNK`]s, cancellable between them, flushed, given its modification
/// time, read back and compared with its fingerprint. `pause` hears [`Phase::Copying`] before each
/// chunk and [`Phase::Copied`] before the read back. A copy that does not verify is deleted and
/// refused with the file-access refusal; a folder that cannot be made or written is refused the
/// same way, naming it.
pub(crate) fn stage(
    source: Bytes<'_>,
    folder: &Path,
    control: &JobControl,
    pause: &dyn Fn(Phase),
) -> Result<Staged, Error> {
    // Whatever is written at its temporary name is deleted unless it is placed.
    let partial = Partial::reserve(folder, source.name)?;
    let len = source.bytes.len() as u64;
    for suffix in 1..=MAX_SUFFIX {
        control.checkpoint()?;
        let at = folder.join(suffixed(source.name, suffix));
        match at.symlink_metadata() {
            Err(error) if error.kind() == IoErrorKind::NotFound => break,
            Err(error) => {
                return Err(file_error(
                    format!("cannot read {}", at.display()),
                    error.kind(),
                ));
            }
            Ok(metadata) if metadata.is_file() && metadata.len() == len => {
                if digest(&at, control)? == source.fingerprint {
                    return Ok(Staged::Existing(at));
                }
            }
            Ok(_) => {}
        }
    }
    let mut file = partial.create()?;
    for chunk in source.bytes.chunks(CHUNK) {
        pause(Phase::Copying);
        control.checkpoint()?;
        file.write_all(chunk)
            .map_err(|error| partial.failed(error))?;
    }
    partial.settle(file, Some(source.modified))?;
    pause(Phase::Copied);
    control.checkpoint()?;
    partial.verify(source.fingerprint, control)?;
    Ok(Staged::Written(partial))
}

/// The SHA-256 of the file at `path`, read in [`CHUNK`]s, cancellable between them.
fn digest(path: &Path, control: &JobControl) -> Result<String, Error> {
    let unreadable =
        |error: std::io::Error| file_error(format!("cannot read {}", path.display()), error.kind());
    let mut file = File::open(path).map_err(unreadable)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        control.checkpoint()?;
        let count = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == IoErrorKind::Interrupted => continue,
            Err(error) => return Err(unreadable(error)),
        };
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_on_develop_names_dated_folders_and_suffixes() {
        let originals = Path::new("/o");
        let day = LocalDay::from_ymd(2026, 9, 3);
        assert_eq!(
            dated_folder(originals, day),
            Path::new("/o/2026/2026-09-03")
        );
        assert_eq!(dated_folder(originals, None), Path::new("/o/Undated"));
        assert_eq!(suffixed(OsStr::new("DSCF0001.RAF"), 1), "DSCF0001.RAF");
        assert_eq!(suffixed(OsStr::new("DSCF0001.RAF"), 2), "DSCF0001-2.RAF");
        assert_eq!(suffixed(OsStr::new("README"), 3), "README-3");
        assert_eq!(size(1_400_000_000), "1.4 GB");
        assert_eq!(size(820_000_000), "820 MB");
    }
}
