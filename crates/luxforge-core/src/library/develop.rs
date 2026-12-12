//! Developing picks (`docs/design/catalog.md`, "Developing picks", P8, P9, P14, P15): bringing
//! files into the catalog as photographs, into the catalog folder chosen for each event, on the
//! develop lane — the library lane's worker (`library/worker.rs`), off the owner and off the
//! source worker.
//!
//! 1. **Plan** on the owner (`plan.rs`): the files by event and moment (`crate::organize`, over
//!    what the index lists in their folders, `frames.rs`), each event's proposed folder, and which
//!    files are on removable media, have a copy in an indexed folder, or are offline. `pick.plan`
//!    answers it; `pick.develop` plans the same way and takes each event's folder from its `into`
//!    ([`plan::destinations`]).
//! 2. **Read** on the worker, one file at a time (`read.rs`): one bounded read streaming the
//!    fingerprint, the header from the same bytes and the interpretation without developing; a
//!    card's pick from its verified copy when asked ([`develop_file`]), and a connected device's
//!    from the copy made of what its device's thread fetched (`device.rs`). A Develop of one file —
//!    what opening a file is — keeps what it read, and once it is committed the service keeps
//!    that for the preparation that follows ([`EditorService::keep_read`]).
//! 3. **Commit** on the owner, in batches (`commit.rs`): the first batch one file, so Develop can
//!    show it at once, then up to [`BATCH_FILES`] files or [`BATCH_TIME`], never across an event.
//!    Each batch is one library change, a part of the Develop's request
//!    ([`journal::apply_part`](super::journal::apply_part)): the folders it needs, each of its new
//!    photographs filed by its own capture day (`filing.rs`: year, place and day), its new
//!    photographs (`developed-asset`, written by the lane and recorded as written), relinked
//!    originals (`asset-source`) and the committed picks cleared. A file is linked to the
//!    photograph that already has its bytes, relinks a photograph whose original is not there when
//!    its name, length and fingerprint match, or becomes a new photograph.
//! 4. **Send back** (`send_back.rs`): a photograph with nothing but its Original leaves the
//!    catalog and its file is picked again; the `developed-asset` item going absent does it, so a
//!    Develop's undo sends its photographs back too.
//!
//! A cancel stops between files: committed batches stay, whole, and nothing of the batch being
//! gathered is written. A file that fails is reported and stays picked. Originals are only read.
mod commit;
pub(crate) mod copy;
mod device;
mod filing;
mod frames;
mod plan;
mod read;
pub(crate) mod send_back;

#[cfg(test)]
pub(crate) mod develop_picks_tests;

pub(crate) use commit::{Decided, Refused, decide, failure, write};
pub(crate) use device::Devices;
pub(crate) use filing::{Destination, file_one, made_from};
#[allow(
    unused_imports,
    reason = "`plan.rs` reads frames through its module; nothing outside `develop` reads it"
)]
pub(crate) use frames::{Frames, frames};
pub(crate) use plan::{Plan, PlannedFile, destinations, plan};
pub(crate) use read::{JpegProfiles, ReadFile, from_copy, read, read_copying, read_with};

use super::{availability::SYSTEM_ACTOR, journal::Request, locate::Phase};
use crate::{
    AssetId, EditorService, EditorState, Error, JobId,
    catalog_types::{CatalogFolderId, FileLocation, FolderValue, MomentId},
    editor::{library_rows, now_ms},
    jobs::JobControl,
};
use rusqlite::OptionalExtension;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

impl EditorService {
    /// Bring the file at `path` into the catalog and prepare it, on the caller's thread, blocking:
    /// a Develop of that one file — the develop lane's read ([`read`]), then the owner's decision
    /// and commit ([`decide`], [`write`]) as one library change by the actor `system` — into the
    /// top-level catalog folder named after its folder on disk, made when there is none, then its
    /// preparation ([`Self::prepare`]), which takes what the Develop read of the file instead of
    /// reading and decoding it again, as an open's does. A file whose bytes are already a
    /// photograph's is linked to it, and one that is a missing original's relinks it, as a Develop
    /// does. For tests, tools and the harness; a client sends `pick.develop`, `source.prepare` and
    /// `job.adopt`.
    pub fn import(&mut self, path: &Path) -> Result<EditorState, Error> {
        let asset = self.develop_one(path)?;
        let needs = self.entry_needs(&asset, None)?;
        self.prepare(&needs)
    }

    /// The Develop [`Self::import`] makes of the file at `path`, answering its photograph: read
    /// keeping what it reads, as a one-file Develop does, decided and committed, with what it
    /// read kept for the preparation that follows ([`Self::keep_read`]).
    pub(crate) fn develop_one(&mut self, path: &Path) -> Result<crate::AssetId, Error> {
        let file = read(path, true, &JobControl::new(), &|_| {})?;
        let now = now_ms();
        let name = plan::parent(&file.path).file_name().map_or_else(
            || "Imported".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        let existing: Option<String> = self
            .connection
            .prepare_cached(
                "SELECT id FROM catalog_folders WHERE parent_id IS NULL AND name = ?1 COLLATE NOCASE",
            )?
            .query_row([&name], |row| row.get(0))
            .optional()?;
        let destination = match existing {
            Some(id) => Destination::Existing {
                folder_id: CatalogFolderId::parse(id)?,
                days: false,
            },
            None => Destination::New {
                folder: FolderValue {
                    id: CatalogFolderId::new(),
                    name,
                    parent_id: None,
                    created_ms: now,
                    event: None,
                },
                events: Vec::new(),
            },
        };
        let developed = Developed {
            pick: FileLocation::Disk(file.path.clone()),
            used: None,
            copied_to: None,
            file,
            moment: None,
        };
        let (mut decided, refused) = decide(self, vec![developed], now)?;
        if let Some(refused) = refused.into_iter().next() {
            return Err(refused.error);
        }
        let asset = decided
            .first()
            .map(|decided| decided.asset_id().clone())
            .ok_or_else(|| Error::internal("a developed file was neither committed nor refused"))?;
        let request_id = JobId::new().to_string();
        let request = Request {
            method: "pick.develop",
            actor: SYSTEM_ACTOR,
            request_id: &request_id,
        };
        let artifact_root = self.artifact_root().to_path_buf();
        self.library_write(|tx| write(tx, request, &artifact_root, &destination, &decided, now))?;
        if let Some(read) = decided.iter_mut().find_map(Decided::take_read) {
            self.keep_read(read);
        }
        Ok(asset)
    }
}

/// The most files a batch after the first commits at once.
pub(crate) const BATCH_FILES: usize = 100;
/// The longest a batch after the first gathers files before it commits, so a long Develop's
/// photographs keep appearing and a cancel loses little work.
pub(crate) const BATCH_TIME: Duration = Duration::from_secs(5);

/// One pick read and interpreted on the worker, for the owner to commit.
#[derive(Debug)]
pub(crate) struct Developed {
    /// Where the pick is — its path, or its locator on a device — which the report names and
    /// whose pick the commit clears.
    pub pick: FileLocation,
    /// The copy developed in its place, when a card's pick was developed from a verified copy.
    pub used: Option<PathBuf>,
    /// The copy of the pick in the originals folder developed in its place, when a camera's or
    /// card's pick was copied there.
    pub copied_to: Option<PathBuf>,
    /// The file the photograph is made of: the pick's, or its copy's.
    pub file: ReadFile,
    pub moment: Option<MomentId>,
}

/// How a Develop treats picks on removable media.
#[derive(Clone)]
pub(crate) struct Removable {
    /// Develop a card's or a device's pick from a copy in an indexed folder that proves to hold
    /// its bytes.
    pub use_copies: bool,
    /// Develop a card's pick from the card, which the catalog then points at. It says nothing of
    /// a device's pick, which has no path to point at.
    pub confirm_removable: bool,
    /// Copy a pick into this originals folder and develop the copy
    /// (`docs/design/connected-cameras.md`): a device's pick always, a card's only when
    /// `confirm_removable` does not leave it on the card.
    pub copy_to: Option<PathBuf>,
}

impl Removable {
    /// Whether `file`, a pick on removable media, is copied into the originals folder unless a
    /// copy in an indexed folder proves to hold its bytes first.
    pub(crate) fn copies(&self, file: &PlannedFile) -> bool {
        self.copy_to.is_some()
            && (file.on_device() || !self.confirm_removable)
            && file.removable.is_some()
            && file.offline.is_none()
    }

    /// Whether `file` is certainly not copied because a copy in an indexed folder may stand for
    /// it: what the room a Develop needs leaves out.
    pub(crate) fn may_use_copy(&self, file: &PlannedFile) -> bool {
        self.use_copies && !file.copies.is_empty()
    }
}

/// Read one planned file for a Develop, on the worker: refused at once when its volume is not
/// connected; otherwise read and interpreted. A pick on removable media is developed, in this
/// order, from the first copy in an indexed folder that proves to hold its bytes when
/// `use_copies` is set and it has copies; from the card when `confirm_removable` is set; from a
/// verified copy of it in the originals folder when one is given ([`copy::store`]), its paired
/// JPEG copied beside it; and is otherwise refused (`conflict`, naming why). A pick on a connected
/// device is fetched through `devices` and developed from a copy only, never from the device
/// ([`device::develop`]). With `keep`, for a
/// Develop of this one file, what was read is kept for the preparation that follows
/// ([`ReadFile::kept`]). `pause` hears each phase, for a test to hold it there;
/// [`Phase::Verified`] is the file ready to commit.
pub(crate) fn develop_file(
    file: &PlannedFile,
    removable: &Removable,
    devices: &Devices,
    keep: bool,
    control: &JobControl,
    pause: &dyn Fn(Phase),
) -> Result<Developed, Error> {
    if let Some(label) = &file.offline {
        return Err(Error::source_unavailable(format!(
            "the volume {label} is not connected"
        )));
    }
    let developed = |file_read: ReadFile, used: Option<PathBuf>, copied_to: Option<PathBuf>| {
        pause(Phase::Verified);
        Developed {
            pick: file.path.clone(),
            used,
            copied_to,
            file: file_read,
            moment: file.moment.clone(),
        }
    };
    let path = match &file.path {
        FileLocation::Disk(path) => path,
        FileLocation::Device(locator) => {
            let (read, used, copied_to) =
                device::develop(file, locator, removable, devices, keep, control, pause)?;
            return Ok(developed(read, used, copied_to));
        }
    };
    let originals = removable
        .copy_to
        .as_deref()
        .filter(|_| removable.copies(file));
    if file.removable.is_none() {
        return Ok(developed(read(path, keep, control, pause)?, None, None));
    }
    if removable.may_use_copy(file) {
        let card = read(path, keep, control, pause)?;
        if let Some(copy) = from_copy(&card, &file.copies, control, pause)? {
            let used = copy.path.clone();
            return Ok(developed(copy, Some(used), None));
        }
        if removable.confirm_removable {
            return Ok(developed(card, None, None));
        }
        let Some(originals) = originals else {
            return Err(Error::conflict(format!(
                "no copy of {} in an indexed folder holds its bytes; copy_to_originals copies it \
                 and confirm_removable develops it from the removable volume",
                path.display()
            )));
        };
        // Its bytes were given up when it was interpreted, so the card's file is read once more
        // into the copy, which must hash to what was read.
        let dir = copy::folder(originals, capture_day(&card));
        let stored = copy_file(&dir, &card.path, Some(&card.fingerprint), control, pause)?;
        copy_pair(&dir, file, control, pause)?;
        let (path, signature) = EditorService::request_signature(&stored.path)?;
        let volume = crate::index::volume_of(&path, now_ms())?;
        let copied = ReadFile {
            path: path.clone(),
            signature,
            volume,
            ..card
        };
        return Ok(developed(copied, None, Some(path)));
    }
    let Some(originals) = originals else {
        // Left on the card: the Develop's start refused it unless that was confirmed.
        return Ok(developed(read(path, keep, control, pause)?, None, None));
    };
    let copied = read_copying(path, keep, control, pause, &|bytes| {
        let dir = copy::folder(originals, bytes.day);
        let stored = copy::store(
            &dir,
            copy::CopySource {
                name: file_name(bytes.path)?,
                bytes: copy::CopyBytes::Read(&mut std::io::Cursor::new(bytes.bytes)),
                len: bytes.bytes.len() as u64,
                modified: modified(bytes.path),
                fingerprint: Some(bytes.fingerprint),
            },
            control,
            pause,
        )?;
        copy_pair(&dir, file, control, pause)?;
        Ok(stored.path)
    })?;
    let path = copied.path.clone();
    Ok(developed(copied, None, Some(path)))
}

/// The camera-local day a read file's header says it was captured on.
fn capture_day(file: &ReadFile) -> Option<crate::catalog_types::LocalDay> {
    let capture = file.header.capture.as_ref();
    capture.map(crate::catalog_types::CaptureTime::local_day)
}

fn file_name(path: &Path) -> Result<&std::ffi::OsStr, Error> {
    path.file_name()
        .ok_or_else(|| Error::validation(format!("{} names no file", path.display())))
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    path.metadata().ok()?.modified().ok()
}

/// Copy the file at `path` into `dir` by streaming it, holding it to `fingerprint` when its bytes
/// are already known.
fn copy_file(
    dir: &Path,
    path: &Path,
    fingerprint: Option<&str>,
    control: &JobControl,
    pause: &dyn Fn(Phase),
) -> Result<copy::Stored, Error> {
    let unreadable = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::NotFound => {
            Error::source_unavailable(format!("{} is missing", path.display()))
        }
        kind => crate::atomic_file::file_error(format!("cannot read {}", path.display()), kind),
    };
    let mut source = std::fs::File::open(path).map_err(unreadable)?;
    let found = source.metadata().map_err(unreadable)?;
    copy::store(
        dir,
        copy::CopySource {
            name: file_name(path)?,
            bytes: copy::CopyBytes::Read(&mut source),
            len: found.len(),
            modified: found.modified().ok(),
            fingerprint,
        },
        control,
        pause,
    )
}

/// Copy a card's RAW file's paired JPEG beside its copy in `dir`, when its plan found one. It is
/// copied and verified as its RAW file is and is not developed; one that cannot be copied fails
/// its pick, which stays picked, so a pair is never half copied without the person hearing of it.
fn copy_pair(
    dir: &Path,
    file: &PlannedFile,
    control: &JobControl,
    pause: &dyn Fn(Phase),
) -> Result<(), Error> {
    match file.pair.as_ref().and_then(|pair| pair.path.disk()) {
        Some(pair) => copy_file(dir, pair, None, control, pause).map(|_| ()),
        None => Ok(()),
    }
}

/// The catalog folder a developed photograph is in now, for its Develop's report.
pub(crate) fn folder_of(
    connection: &rusqlite::Connection,
    asset: &AssetId,
) -> Result<CatalogFolderId, Error> {
    library_rows::asset_folder(connection, asset)?.ok_or_else(|| {
        Error::internal(format!(
            "the developed photograph {} is not in the catalog",
            asset.as_str()
        ))
    })
}
