//! A camera card in a reader as what a `card-sync` job copies from ([`FolderSync`]): a mounted
//! volume, read with ordinary file I/O.
//!
//! - **The files** are every regular file under the volume's root, by its path from there: a walk
//!   that follows no link, leaves the volume for no other, and skips names starting with `.` and
//!   [`SYSTEM_FOLDER`]. It is bounded as the index's walk is. A folder that cannot be read is
//!   reported, never left out silently.
//! - **Reading.** A file is read once, in chunks of [`CHUNK`], one held at a time, each hashed and
//!   written as it is read; what was written is then held to that SHA-256. A file whose length is
//!   not the listed one was changed meanwhile, and fails.
//! - **Leaving.** A card taken out ends the job with what it copied.
//!
//! The card's files are opened for reading alone, and [`CardFiles::holds`] refuses a destination on
//! the card, however it is named.
use super::{FolderSync, Listing, SyncFile, SyncSource, Trouble, grouped};
use crate::{
    Error,
    atomic_file::file_error,
    catalog_types::{DeviceKey, VolumeId},
    index::{
        volumes::device_of,
        walk::{MAX_INDEX_FILES, MAX_WALK_DEPTH, MAX_WALK_FOLDERS},
    },
    library::develop::copy::Partial,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Error as IoError, ErrorKind as IoErrorKind, Read, Write},
    path::{Path, PathBuf},
};

/// How much of a file is read at a time.
const CHUNK: usize = 4 << 20;

/// How many directory entries, and how many files, the walk reads between looks at the job's cancel
/// and between the counts it reports.
const CHECK_EVERY: usize = 256;

/// The one system folder a card carries whose name does not start with `.` (as `.Spotlight-V100`,
/// `.fseventsd` and `.Trashes` do), compared without case.
const SYSTEM_FOLDER: &str = "System Volume Information";

/// The mounted card a sync copies.
pub(crate) struct CardFiles {
    volume_id: VolumeId,
    /// The volume's root, canonical.
    root: PathBuf,
    /// The device its files are on.
    device: Option<u64>,
    /// Whether the root is a mount point of its own, so whatever is on its device is on the card.
    mounted: bool,
    /// Called before each chunk is read, with its file's path: its error is the read's.
    #[cfg(test)]
    before_read: Option<BeforeRead>,
}

#[cfg(test)]
type BeforeRead = Box<dyn Fn(&str) -> std::io::Result<()> + Send>;

impl CardFiles {
    /// The card mounted at `mount_point`; refused when it is not there.
    pub(crate) fn at(volume_id: VolumeId, mount_point: &Path) -> Result<Self, Error> {
        let root = mount_point.canonicalize().map_err(|error| {
            Error::source_unavailable(format!(
                "the card at {} is not there: {}",
                mount_point.display(),
                error.kind()
            ))
        })?;
        let device = device_of(&root);
        let mounted = device.is_some()
            && root
                .parent()
                .is_some_and(|parent| device_of(parent) != device);
        Ok(Self {
            volume_id,
            root,
            device,
            mounted,
            #[cfg(test)]
            before_read: None,
        })
    }

    /// The path from the card's root of the file at `path`, as a sync names it; `None` when it is
    /// not on the card.
    pub(crate) fn relative(&self, path: &Path) -> Option<String> {
        named(path.strip_prefix(&self.root).ok()?)
    }

    /// Whether the card was taken out.
    fn gone(&self) -> bool {
        device_of(&self.root).is_none_or(|device| Some(device) != self.device)
    }

    /// What a failed read of the card means for the job.
    fn trouble(&self, sync: &FolderSync, file: &SyncFile, error: &IoError) -> Trouble {
        if sync.control.is_cancelled() {
            Trouble::Cancelled
        } else if device_lost(error) || self.gone() {
            Trouble::Stop(format!("{} was disconnected", sync.label))
        } else {
            Trouble::File(format!("{} could not be read: {}", file.path, error.kind()))
        }
    }

    /// List the folder at `at`, `depth` folders below the root, adding its files to `listing` and
    /// its folders to `folders`.
    fn list_folder(
        &self,
        sync: &FolderSync,
        at: &Path,
        depth: usize,
        listing: &mut Listing,
        folders: &mut Vec<(PathBuf, usize)>,
    ) -> Result<(), Error> {
        // A name that is not text can name no place in the report but as it reads.
        let shown = |path: &Path| {
            let relative = path.strip_prefix(&self.root).unwrap_or(path);
            relative.to_string_lossy().into_owned()
        };
        let entries = match std::fs::read_dir(at) {
            Ok(entries) => entries,
            Err(error) if depth == 0 || self.gone() => {
                return Err(self.unlistable(sync, &error));
            }
            Err(error) => {
                let why = format!("the folder could not be read: {}", error.kind());
                listing.unlisted.push((shown(at), why));
                return Ok(());
            }
        };
        for (seen, entry) in entries.enumerate() {
            if seen % CHECK_EVERY == 0 {
                sync.control.checkpoint()?;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if self.gone() => return Err(self.unlistable(sync, &error)),
                Err(error) => {
                    let why = format!("the folder could not be read: {}", error.kind());
                    listing.unlisted.push((shown(at), why));
                    return Ok(());
                }
            };
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b".") || name.eq_ignore_ascii_case(SYSTEM_FOLDER)
            {
                continue;
            }
            let path = entry.path();
            let metadata = match path.symlink_metadata() {
                Ok(metadata) => metadata,
                Err(error) if self.gone() => return Err(self.unlistable(sync, &error)),
                Err(error) => {
                    let why = format!("it could not be read: {}", error.kind());
                    listing.unlisted.push((shown(&path), why));
                    continue;
                }
            };
            if metadata.is_dir() {
                if device_of(&path) != self.device {
                    continue;
                }
                if depth + 1 > MAX_WALK_DEPTH {
                    let why = format!("it is more than {MAX_WALK_DEPTH} folders deep");
                    listing.unlisted.push((shown(&path), why));
                    continue;
                }
                folders.push((path, depth + 1));
            } else if metadata.is_file() {
                let Some(relative) = self.relative(&path) else {
                    let why = "its name is not text".to_owned();
                    listing.unlisted.push((shown(&path), why));
                    continue;
                };
                listing.files.push(SyncFile {
                    path: relative,
                    length: metadata.len(),
                    modified: metadata.modified().ok(),
                });
                if listing.files.len() > MAX_INDEX_FILES {
                    return Err(Error::resource_limit(format!(
                        "{} holds more than {} files",
                        sync.label,
                        grouped(MAX_INDEX_FILES)
                    )));
                }
                if listing.files.len().is_multiple_of(CHECK_EVERY) {
                    let so_far = grouped(listing.files.len());
                    sync.control.set_progress(
                        None,
                        &format!("Listing {}, {so_far} files so far", sync.label),
                    );
                }
            }
        }
        Ok(())
    }

    /// Why the card could not be listed at all.
    fn unlistable(&self, sync: &FolderSync, error: &IoError) -> Error {
        if device_lost(error) || self.gone() {
            Error::source_unavailable(format!("{} was disconnected", sync.label))
        } else {
            file_error(format!("{} could not be listed", sync.label), error.kind())
        }
    }
}

impl SyncSource for CardFiles {
    fn identity(&self) -> (Option<DeviceKey>, Option<VolumeId>) {
        (None, Some(self.volume_id.clone()))
    }

    fn list(&self, sync: &FolderSync) -> Result<Listing, Error> {
        let mut listing = Listing::default();
        let mut folders = vec![(self.root.clone(), 0)];
        let mut visited = 0;
        while let Some((at, depth)) = folders.pop() {
            sync.control.checkpoint()?;
            self.list_folder(sync, &at, depth, &mut listing, &mut folders)?;
            visited += 1;
            if visited + folders.len() > MAX_WALK_FOLDERS {
                return Err(Error::resource_limit(format!(
                    "{} holds more than {} folders",
                    sync.label,
                    grouped(MAX_WALK_FOLDERS)
                )));
            }
        }
        Ok(listing)
    }

    fn fill(
        &mut self,
        sync: &FolderSync,
        file: &SyncFile,
        partial: &Partial,
        buffer: &mut Vec<u8>,
        progress: &dyn Fn(u64),
    ) -> Result<(), Trouble> {
        let mut from = File::open(self.root.join(&file.path))
            .map_err(|error| self.trouble(sync, file, &error))?;
        let mut copy = partial.create().map_err(|error| sync.local(error))?;
        buffer.resize(CHUNK, 0);
        let mut hash = Sha256::new();
        let mut at = 0_u64;
        loop {
            if sync.control.is_cancelled() {
                return Err(Trouble::Cancelled);
            }
            #[cfg(test)]
            if let Some(before_read) = &self.before_read {
                before_read(&file.path).map_err(|error| self.trouble(sync, file, &error))?;
            }
            let read = match from.read(buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == IoErrorKind::Interrupted => continue,
                Err(error) => return Err(self.trouble(sync, file, &error)),
            };
            at += read as u64;
            // Past its listed length the file is not the one whose room was found.
            if at > file.length {
                break;
            }
            hash.update(&buffer[..read]);
            copy.write_all(&buffer[..read])
                .map_err(|error| sync.local(partial.failed(error)))?;
            progress(at);
        }
        if at != file.length {
            return Err(Trouble::File(format!(
                "{} changed while it was copied",
                file.path
            )));
        }
        partial
            .settle(copy, file.modified)
            .and_then(|()| partial.verify(&format!("{:x}", hash.finalize()), &sync.control))
            .map_err(|error| sync.local(error))
    }

    /// By the canonical path of the nearest folder there is, links followed, and by its device.
    fn holds(&self, folder: &Path) -> bool {
        folder
            .ancestors()
            .find_map(|folder| folder.canonicalize().ok())
            .is_some_and(|folder| {
                folder.starts_with(&self.root)
                    || (self.mounted && device_of(&folder) == self.device)
            })
    }
}

/// `relative` with `/` between its parts; `None` when a name is not text.
fn named(relative: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = relative.iter().map(|part| part.to_str()).collect();
    parts.map(|parts| parts.join("/"))
}

/// The platform says the device behind the file is no longer there: `ENXIO` or `ENODEV`, which a
/// card pulled out answers before its volume leaves the mount table.
fn device_lost(error: &IoError) -> bool {
    cfg!(unix) && matches!(error.raw_os_error(), Some(6 | 19))
}

#[cfg(test)]
mod tests;
