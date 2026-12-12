//! Copying a pick from a camera or card into the originals folder, on the develop lane's worker
//! (`docs/design/connected-cameras.md`, "Developing picks"): the photograph's original is then
//! the copy, and the camera or card is not referenced afterwards.
//!
//! - **Where.** `<originals>/<YYYY>/<YYYY-MM-DD>/<file name>` by the photograph's camera-local
//!   capture day, `<originals>/Undated/<file name>` without one ([`folder`]).
//! - **The copy** ([`store`]). The source's bytes are streamed to a temporary file in the
//!   destination folder while their SHA-256 is computed, flushed, read back and compared with that
//!   hash, given the source's modification time, then put in place under a name nothing else has.
//!   A copy that does not verify is deleted (`read-error`). The source is any reader: a card's
//!   file, or the bytes a Develop already read of it.
//! - **From a device** ([`Staged`], [`CopyBytes::Fetched`]). A camera's file has no reader on this
//!   thread: the device's own thread fetches it whole into a staged file under the originals
//!   folder, named as a temporary copy is. That file then is the temporary copy: flushed, read
//!   back and compared with the hash of what was read of it, and put in place, as any other.
//! - **Names.** A file already there with the same name and the same bytes is used as it is. One
//!   with the same name and other bytes is never replaced: the copy takes the next free suffix
//!   (`DSCF0001-2.RAF`).
//! - **Room** ([`preflight`]). Before the first copy the bytes a Develop would copy are compared
//!   with the destination volume's free space; too little is `resource-limit`, naming both, and a
//!   folder that cannot be made or written is `read-error`, naming it.
//!
//! Nothing here deletes or replaces a file it did not make itself in the same call, and the source
//! is only read.
use crate::{
    Error,
    atomic_file::{file_error, flush},
    capabilities::host::FreeSpace,
    catalog_types::LocalDay,
    jobs::JobControl,
    library::locate::{CHUNK, Phase},
};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind as IoErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The folder in the originals folder for photographs with no capture time.
pub(crate) const UNDATED: &str = "Undated";

/// What a temporary copy's name ends with, after the name it is a copy of and a random part.
const TEMPORARY: &str = ".luxforge-copy";

/// The most names tried for one copy (`name`, `name-2`, …) before it is refused.
const MAX_SUFFIX: u32 = 10_000;

/// The folder a photograph captured on `day` is copied into under `originals`.
pub(crate) fn folder(originals: &Path, day: Option<LocalDay>) -> PathBuf {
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

/// The originals folder a folder [`folder`] answered is in: what a confirmation names as the
/// destination of the copies `pick.plan` lists.
pub(crate) fn originals_of(folder: &Path) -> Option<&Path> {
    if folder.file_name()? == UNDATED {
        folder.parent()
    } else {
        folder.parent()?.parent()
    }
}

/// How a copy's bytes reach the destination.
pub(crate) enum CopyBytes<'a> {
    /// Streamed from this reader into a temporary file in the destination folder.
    Read(&'a mut dyn Read),
    /// Already written to this file on the destination's volume ([`Staged`]), which becomes the
    /// copy or is removed.
    Fetched(&'a Path),
}

/// Where a copy's bytes come from.
pub(crate) struct CopySource<'a> {
    /// The file's name, which the copy takes.
    pub name: &'a OsStr,
    pub bytes: CopyBytes<'a>,
    /// How many bytes the source must give.
    pub len: u64,
    /// The source's modification time, which the copy is given.
    pub modified: Option<SystemTime>,
    /// The SHA-256 of the source's bytes, when they were already hashed: a file of the name with
    /// these bytes is then found before anything is written, and the copy must hash to it.
    pub fingerprint: Option<&'a str>,
}

/// A copy in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stored {
    pub path: PathBuf,
    /// The SHA-256 of its bytes, as 64 lowercase hex digits.
    pub fingerprint: String,
    /// Whether this call wrote it; false when a file with the same bytes was already there.
    pub written: bool,
}

/// Copy `source` into `dir`, made when it is not there, and answer the copy: an identical file of
/// its name already there, or a new, verified one under the first free name. Cancellable between
/// [`CHUNK`]s; a cancel, a failure and a copy that does not verify leave no temporary file.
/// `pause` hears [`Phase::Copying`] before each chunk and [`Phase::Copied`] once the temporary
/// file is flushed, before it is read back.
pub(crate) fn store(
    dir: &Path,
    source: CopySource<'_>,
    control: &JobControl,
    pause: &dyn Fn(Phase),
) -> Result<Stored, Error> {
    let unwritable =
        |error: io::Error| file_error(format!("cannot copy into {}", dir.display()), error.kind());
    fs::create_dir_all(dir).map_err(unwritable)?;
    // The source's bytes are known: a copy made earlier is found without writing anything.
    if let Some(fingerprint) = source.fingerprint
        && let Slot::Same(path) = slot(dir, source.name, source.len, fingerprint, control)?
    {
        return Ok(Stored {
            path,
            fingerprint: fingerprint.to_owned(),
            written: false,
        });
    }
    let (mut temporary, streamed) = match source.bytes {
        CopyBytes::Read(reader) => {
            let mut temporary = Temporary::create(dir, source.name).map_err(unwritable)?;
            let streamed = temporary.fill(reader, source.len, control, pause)?;
            (temporary, streamed)
        }
        CopyBytes::Fetched(staged) => {
            let temporary = Temporary::adopt(staged)?;
            let streamed = temporary.settle(source.len, source.fingerprint, control)?;
            (temporary, streamed)
        }
    };
    pause(Phase::Copied);
    let stored = digest(&temporary.path, control)?;
    if stored != streamed || source.fingerprint.is_some_and(|known| known != stored) {
        return Err(Error::file_access(format!(
            "the copy of {} in {} does not hold the bytes that were read; it was deleted",
            Path::new(source.name).display(),
            dir.display()
        )));
    }
    if let Some(modified) = source.modified {
        // A file system that keeps no such time still holds a verified copy.
        let _ = temporary.file.set_modified(modified);
    }
    loop {
        match slot(dir, source.name, source.len, &streamed, control)? {
            Slot::Same(path) => {
                return Ok(Stored {
                    path,
                    fingerprint: streamed,
                    written: false,
                });
            }
            Slot::Free(path) => match place(&temporary.path, &path) {
                Ok(()) => {
                    temporary.placed();
                    if let Ok(folder) = File::open(dir) {
                        let _ = flush(&folder);
                    }
                    return Ok(Stored {
                        path,
                        fingerprint: streamed,
                        written: true,
                    });
                }
                // Another writer took the name since it was found free: look again.
                Err(error) if error.kind() == IoErrorKind::AlreadyExists => {}
                Err(error) => return Err(unwritable(error)),
            },
        }
    }
}

/// What `name` finds in `dir` for a file of `len` bytes hashing to `fingerprint`.
enum Slot {
    /// A file of the name, or of one of its suffixes, that holds the same bytes.
    Same(PathBuf),
    /// The first of the name and its suffixes that nothing has.
    Free(PathBuf),
}

/// Look through `name` and its suffixes in `dir`, in order, for a file with these bytes, up to
/// the first name nothing has. Only a file of the same length is read.
fn slot(
    dir: &Path,
    name: &OsStr,
    len: u64,
    fingerprint: &str,
    control: &JobControl,
) -> Result<Slot, Error> {
    for attempt in 1..=MAX_SUFFIX {
        let path = dir.join(suffixed(name, attempt));
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == IoErrorKind::NotFound => return Ok(Slot::Free(path)),
            Err(error) => {
                return Err(file_error(
                    format!("cannot read {}", path.display()),
                    error.kind(),
                ));
            }
            Ok(found) if found.is_file() && found.len() == len => {
                if digest(&path, control)? == fingerprint {
                    return Ok(Slot::Same(path));
                }
            }
            Ok(_) => {}
        }
    }
    Err(Error::conflict(format!(
        "{} already holds {MAX_SUFFIX} other files named like {}",
        dir.display(),
        Path::new(name).display()
    )))
}

/// `name` for the `attempt`th try: itself first, then with `-2`, `-3`, … before its extension.
fn suffixed(name: &OsStr, attempt: u32) -> OsString {
    if attempt <= 1 {
        return name.to_owned();
    }
    let path = Path::new(name);
    let mut suffixed = path.file_stem().unwrap_or(name).to_owned();
    suffixed.push(format!("-{attempt}"));
    if let Some(extension) = path.extension() {
        suffixed.push(".");
        suffixed.push(extension);
    }
    suffixed
}

/// Put the verified temporary file at `to`, which must not exist, without ever replacing a file:
/// a hard link, which the file system refuses when the name is taken, then the temporary name
/// removed. Where the file system has no hard links (exFAT, FAT), the name is first taken with an
/// empty file made by this call, which alone is then replaced.
fn place(temporary: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(temporary, to) {
        Ok(()) => {
            let _ = fs::remove_file(temporary);
            Ok(())
        }
        Err(error) if error.kind() == IoErrorKind::AlreadyExists => Err(error),
        Err(_) => {
            drop(OpenOptions::new().write(true).create_new(true).open(to)?);
            fs::rename(temporary, to).inspect_err(|_| {
                let _ = fs::remove_file(to);
            })
        }
    }
}

/// The SHA-256 of the file at `path`, streamed in [`CHUNK`]s, cancellable between them.
fn digest(path: &Path, control: &JobControl) -> Result<String, Error> {
    let unreadable =
        |error: io::Error| file_error(format!("cannot read {}", path.display()), error.kind());
    let mut file = File::open(path).map_err(unreadable)?;
    let mut buffer = vec![0_u8; CHUNK];
    let mut hash = Sha256::new();
    loop {
        control.checkpoint()?;
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => hash.update(&buffer[..count]),
            Err(error) if error.kind() == IoErrorKind::Interrupted => {}
            Err(error) => return Err(unreadable(error)),
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// A copy being written, under a name no photograph has, removed when dropped unless it was put
/// in place.
struct Temporary {
    path: PathBuf,
    file: File,
    placed: bool,
}

impl Temporary {
    fn create(dir: &Path, name: &OsStr) -> io::Result<Self> {
        let mut temporary = OsString::from(".");
        temporary.push(name);
        temporary.push(format!(".{}{TEMPORARY}", uuid::Uuid::new_v4().simple()));
        let path = dir.join(temporary);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            path,
            file,
            placed: false,
        })
    }

    /// Stream `reader`'s `len` bytes into the file and flush it, answering their SHA-256. A
    /// reader that gives fewer or more is a source that changed (`conflict`).
    fn fill(
        &mut self,
        reader: &mut dyn Read,
        len: u64,
        control: &JobControl,
        pause: &dyn Fn(Phase),
    ) -> Result<String, Error> {
        let path = self.path.clone();
        let unwritable =
            |error: io::Error| file_error(format!("cannot write {}", path.display()), error.kind());
        let mut buffer = vec![0_u8; CHUNK.min(usize::try_from(len).unwrap_or(CHUNK)).max(1)];
        let mut hash = Sha256::new();
        let mut copied = 0_u64;
        loop {
            pause(Phase::Copying);
            control.checkpoint()?;
            let count = match reader.read(&mut buffer) {
                Ok(count) => count,
                Err(error) if error.kind() == IoErrorKind::Interrupted => continue,
                Err(error) => {
                    return Err(file_error(
                        "cannot read the file being copied",
                        error.kind(),
                    ));
                }
            };
            if count == 0 {
                break;
            }
            copied += count as u64;
            if copied > len {
                break;
            }
            self.file.write_all(&buffer[..count]).map_err(unwritable)?;
            hash.update(&buffer[..count]);
        }
        if copied != len {
            return Err(Error::conflict(
                "the file changed while it was being copied",
            ));
        }
        self.file.flush().map_err(unwritable)?;
        flush(&self.file).map_err(unwritable)?;
        Ok(format!("{:x}", hash.finalize()))
    }

    /// The file a device's fetch wrote at `staged`, taken as the temporary copy.
    fn adopt(staged: &Path) -> Result<Self, Error> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(staged)
            .map_err(|error| {
                file_error(format!("cannot read {}", staged.display()), error.kind())
            })?;
        Ok(Self {
            path: staged.to_path_buf(),
            file,
            placed: false,
        })
    }

    /// Flush a fetched file, which must hold `len` bytes, and answer the SHA-256 it is held to:
    /// `fingerprint`, when its bytes were already read and hashed, else its own.
    fn settle(
        &self,
        len: u64,
        fingerprint: Option<&str>,
        control: &JobControl,
    ) -> Result<String, Error> {
        let path = &self.path;
        let unwritable =
            |error: io::Error| file_error(format!("cannot write {}", path.display()), error.kind());
        if self.file.metadata().map_err(unwritable)?.len() != len {
            return Err(Error::conflict(
                "the file changed while it was being copied",
            ));
        }
        flush(&self.file).map_err(unwritable)?;
        match fingerprint {
            Some(fingerprint) => Ok(fingerprint.to_owned()),
            None => digest(path, control),
        }
    }

    /// The file is in place under its own name: nothing is left to remove but the temporary name,
    /// which [`place`] already took away.
    fn placed(&mut self) {
        self.placed = true;
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.placed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Where a device's fetch writes a whole file before it is copied or compared: a name under
/// `root` that nothing has, hidden and ending as a temporary copy's does. The file there is
/// removed when this is dropped, unless [`store`] put it in place.
pub(crate) struct Staged {
    path: PathBuf,
}

impl Staged {
    /// A name for a fetch of the file `name` under `root`, made when it is not there.
    pub(crate) fn new(root: &Path, name: &OsStr) -> Result<Self, Error> {
        fs::create_dir_all(root).map_err(|error| {
            file_error(format!("cannot copy into {}", root.display()), error.kind())
        })?;
        let mut staged = OsString::from(".");
        staged.push(name);
        staged.push(format!(".{}{TEMPORARY}", uuid::Uuid::new_v4().simple()));
        Ok(Self {
            path: root.join(staged),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// One file a Develop would copy, for [`preflight`].
pub(crate) struct Wanted<'a> {
    /// The folder it would be copied into.
    pub dir: PathBuf,
    pub name: &'a OsStr,
    pub len: u64,
}

/// Check, before a Develop's first copy, that `originals` can be made and written and that its
/// volume has room for `wanted`. A file whose name already holds a file of its length in its
/// folder is not counted: it is a copy made earlier, or takes a suffix beside one, and either way
/// the figure is what a second Develop of the same picks needs. An unwritable folder is
/// `read-error` naming it; too little room `resource-limit` naming both figures, with them in
/// `data`.
pub(crate) fn preflight(
    originals: &Path,
    wanted: &[Wanted<'_>],
    free_space: &FreeSpace,
) -> Result<(), Error> {
    let unwritable = |error: io::Error| {
        Error::file_access(format!(
            "cannot copy into the originals folder {}: {}",
            originals.display(),
            error.kind()
        ))
    };
    fs::create_dir_all(originals).map_err(unwritable)?;
    // One file made and removed proves the folder takes a copy.
    drop(Temporary::create(originals, OsStr::new("check")).map_err(unwritable)?);
    let needed: u64 = wanted
        .iter()
        .filter(|file| {
            !fs::symlink_metadata(file.dir.join(file.name))
                .is_ok_and(|found| found.is_file() && found.len() == file.len)
        })
        .map(|file| file.len)
        .sum();
    let free = free_space(originals).map_err(unwritable)?;
    if needed > free {
        return Err(Error::resource_limit(format!(
            "the originals folder {} has {free} bytes free and these picks need {needed}",
            originals.display()
        ))
        .with_data(serde_json::json!({
            "originals_folder": originals,
            "needed_bytes": needed,
            "free_bytes": free,
        })));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_testbase::paths::temp_dir;
    use std::{io::Cursor, sync::Arc};

    fn sha(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn stored(dir: &Path, name: &str, bytes: &[u8], known: bool) -> Result<Stored, Error> {
        let fingerprint = sha(bytes);
        store(
            dir,
            CopySource {
                name: OsStr::new(name),
                bytes: CopyBytes::Read(&mut Cursor::new(bytes)),
                len: bytes.len() as u64,
                modified: None,
                fingerprint: known.then_some(fingerprint.as_str()),
            },
            &JobControl::new(),
            &|_| {},
        )
    }

    /// The names left in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A file a device's fetch staged becomes the copy itself: held to the hash of what was read
    /// of it, given its name and time, with the staged name gone. One that does not hold those
    /// bytes is deleted, and one whose bytes are already in place is removed with its guard.
    #[test]
    fn device_develop_a_fetched_file_becomes_the_copy_or_is_removed() {
        let root = temp_dir("copy-fetched");
        let dir = root.join("2026").join("2026-09-12");
        let fetched = |bytes: &[u8], held_to: &[u8]| {
            let staged = Staged::new(&root, OsStr::new("a.jpg")).unwrap();
            assert!(!staged.path().exists(), "a fetch needs a free name");
            fs::write(staged.path(), bytes).unwrap();
            let fingerprint = sha(held_to);
            store(
                &dir,
                CopySource {
                    name: OsStr::new("a.jpg"),
                    bytes: CopyBytes::Fetched(staged.path()),
                    len: bytes.len() as u64,
                    modified: None,
                    fingerprint: Some(&fingerprint),
                },
                &JobControl::new(),
                &|_| {},
            )
        };
        let stored = fetched(b"abc", b"abc").unwrap();
        assert_eq!(stored.path, dir.join("a.jpg"));
        assert!(stored.written);
        assert_eq!(stored.fingerprint, sha(b"abc"));
        assert_eq!(fs::read(&stored.path).unwrap(), b"abc");
        // The same bytes again are the copy already there, and the staged file goes.
        let again = fetched(b"abc", b"abc").unwrap();
        assert_eq!((again.path, again.written), (dir.join("a.jpg"), false));
        // Bytes that are not the ones read are refused and deleted.
        let error = fetched(b"abd", b"abe").unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::FileAccess);
        assert_eq!(names(&dir), ["a.jpg"]);
        assert_eq!(names(&root), ["2026"], "no staged file is left");
        let _ = fs::remove_dir_all(&root);
    }

    /// A day's folder is its year and its date; no day is Undated.
    #[test]
    fn copy_on_develop_files_a_copy_under_its_year_and_day_or_undated() {
        let originals = Path::new("/originals");
        let day = LocalDay::from_ymd(2026, 9, 12).unwrap();
        assert_eq!(
            folder(originals, Some(day)),
            Path::new("/originals/2026/2026-09-12")
        );
        assert_eq!(folder(originals, None), Path::new("/originals/Undated"));
        // Either folder names the originals folder it is in.
        for day in [Some(day), None] {
            assert_eq!(originals_of(&folder(originals, day)), Some(originals));
        }
    }

    /// A copy is written with the source's bytes and modification time under its own name; the
    /// same bytes again are found, hashed or not, and written nowhere; other bytes of the same
    /// name take the next suffix and replace nothing.
    #[test]
    fn copy_on_develop_reuses_the_same_bytes_and_suffixes_other_bytes() {
        let root = temp_dir("copy-names");
        let dir = root.join("2026").join("2026-09-12");
        let modified = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_789_000_000);
        let first = store(
            &dir,
            CopySource {
                name: OsStr::new("DSCF0001.RAF"),
                bytes: CopyBytes::Read(&mut Cursor::new(b"one")),
                len: 3,
                modified: Some(modified),
                fingerprint: None,
            },
            &JobControl::new(),
            &|_| {},
        )
        .unwrap();
        assert_eq!(first.path, dir.join("DSCF0001.RAF"));
        assert!(first.written);
        assert_eq!(first.fingerprint, sha(b"one"));
        assert_eq!(fs::read(&first.path).unwrap(), b"one");
        assert_eq!(first.path.metadata().unwrap().modified().unwrap(), modified);

        for known in [true, false] {
            let again = stored(&dir, "DSCF0001.RAF", b"one", known).unwrap();
            assert_eq!(
                (again.path.clone(), again.written),
                (first.path.clone(), false)
            );
        }
        let other = stored(&dir, "DSCF0001.RAF", b"two", true).unwrap();
        assert_eq!(other.path, dir.join("DSCF0001-2.RAF"));
        assert!(other.written);
        let third = stored(&dir, "DSCF0001.RAF", b"three", false).unwrap();
        assert_eq!(third.path, dir.join("DSCF0001-3.RAF"));
        // The suffixed copy is found again too.
        let again = stored(&dir, "DSCF0001.RAF", b"two", false).unwrap();
        assert_eq!((again.path, again.written), (other.path, false));
        assert_eq!(fs::read(dir.join("DSCF0001.RAF")).unwrap(), b"one");
        assert_eq!(
            names(&dir),
            ["DSCF0001-2.RAF", "DSCF0001-3.RAF", "DSCF0001.RAF"]
        );
        assert_eq!(suffixed(OsStr::new("README"), 2), OsStr::new("README-2"));
        let _ = fs::remove_dir_all(&root);
    }

    /// A copy whose bytes on disk are not the bytes that were read is deleted and refused, and a
    /// source that gives other bytes than its known fingerprint is too.
    #[test]
    fn copy_on_develop_deletes_a_copy_that_does_not_verify() {
        let root = temp_dir("copy-verify");
        let dir = root.join("Undated");
        let corrupt = |phase: Phase| {
            if phase == Phase::Copied {
                for entry in fs::read_dir(&dir).unwrap() {
                    fs::write(entry.unwrap().path(), b"xxx").unwrap();
                }
            }
        };
        let error = store(
            &dir,
            CopySource {
                name: OsStr::new("a.jpg"),
                bytes: CopyBytes::Read(&mut Cursor::new(b"abc")),
                len: 3,
                modified: None,
                fingerprint: None,
            },
            &JobControl::new(),
            &corrupt,
        )
        .unwrap_err();
        assert_eq!(error.kind.code(), "read-error", "{error:?}");
        assert!(names(&dir).is_empty());

        let wrong = sha(b"other");
        let error = store(
            &dir,
            CopySource {
                name: OsStr::new("a.jpg"),
                bytes: CopyBytes::Read(&mut Cursor::new(b"abc")),
                len: 3,
                modified: None,
                fingerprint: Some(&wrong),
            },
            &JobControl::new(),
            &|_| {},
        )
        .unwrap_err();
        assert_eq!(error.kind.code(), "read-error");
        assert!(names(&dir).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    /// A cancel between chunks and a source that gives too few bytes each leave nothing behind.
    #[test]
    fn copy_on_develop_leaves_no_temporary_file_after_a_cancel_or_a_short_read() {
        let root = temp_dir("copy-cancel");
        let dir = root.join("Undated");
        let control = JobControl::new();
        let bytes = vec![7_u8; CHUNK + 1];
        let cancel = |phase: Phase| {
            if phase == Phase::Copying && !names(&dir).is_empty() {
                control.cancel("the test cancelled it");
            }
        };
        let error = store(
            &dir,
            CopySource {
                name: OsStr::new("a.jpg"),
                bytes: CopyBytes::Read(&mut Cursor::new(&bytes)),
                len: bytes.len() as u64,
                modified: None,
                fingerprint: None,
            },
            &control,
            &cancel,
        )
        .unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Cancelled);
        assert!(names(&dir).is_empty());

        let error = store(
            &dir,
            CopySource {
                name: OsStr::new("a.jpg"),
                bytes: CopyBytes::Read(&mut Cursor::new(b"ab")),
                len: 3,
                modified: None,
                fingerprint: None,
            },
            &JobControl::new(),
            &|_| {},
        )
        .unwrap_err();
        assert_eq!(error.kind.code(), "conflict");
        assert!(names(&dir).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    /// Too little room is refused with both figures, not counting a file already copied; a folder
    /// that cannot be made is refused by name; and a folder with room is left with nothing in it.
    #[test]
    fn copy_on_develop_checks_room_and_the_folder_before_the_first_copy() {
        let root = temp_dir("copy-room");
        let originals = root.join("originals");
        let dir = folder(&originals, None);
        let wanted = |names: &'static [&'static str]| -> Vec<Wanted<'static>> {
            names
                .iter()
                .map(|name| Wanted {
                    dir: dir.clone(),
                    name: OsStr::new(name),
                    len: 600,
                })
                .collect()
        };
        let room: FreeSpace = Arc::new(|_: &Path| Ok(1000));
        preflight(&originals, &wanted(&["a.jpg"]), &room).unwrap();
        assert!(names(&originals).is_empty());
        let error = preflight(&originals, &wanted(&["a.jpg", "b.jpg"]), &room).unwrap_err();
        assert_eq!(error.kind.code(), "resource-limit");
        let data = error.data.clone().unwrap();
        assert_eq!(
            (data["needed_bytes"].clone(), data["free_bytes"].clone()),
            (1200.into(), 1000.into())
        );
        // b.jpg is already there at its length: only a.jpg needs room.
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("b.jpg"), vec![0_u8; 600]).unwrap();
        preflight(&originals, &wanted(&["a.jpg", "b.jpg"]), &room).unwrap();

        let file = root.join("a-file");
        fs::write(&file, b"").unwrap();
        let error = preflight(&file.join("originals"), &[], &room).unwrap_err();
        assert_eq!(error.kind.code(), "read-error");
        assert!(error.detail.contains("a-file"), "{}", error.detail);
        let _ = fs::remove_dir_all(&root);
    }
}
