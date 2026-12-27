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
//!    card's or a connected device's pick from its verified copy in an indexed folder when asked,
//!    or copied into the originals folder from the same read and developed from that copy
//!    (`copy.rs`, [`develop_file`]); a device's file is read over its connection (`device.rs`).
//!    A Develop of one file —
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
pub(crate) use device::DeviceReaders;
pub(crate) use filing::{Destination, file_one, made_from};
#[allow(
    unused_imports,
    reason = "`plan.rs` reads frames through its module; nothing outside `develop` reads it"
)]
pub(crate) use frames::{Frames, frames};
pub(crate) use plan::{Plan, PlannedFile, companions, destinations, plan};
pub(crate) use read::{
    CopySource, FileSource, JpegProfiles, ReadFile, header_of, interpret, read, read_source,
    read_with, verified_copy,
};

use super::{availability::SYSTEM_ACTOR, journal::Request, locate::Phase};
use crate::{
    AssetId, EditorService, EditorState, Error, JobId,
    catalog_types::{CatalogFolderId, FilePlace, FolderValue, MomentId},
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
            pick: file.path.clone().into(),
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
    /// The pick's place, which the report names and whose pick the commit clears: a path, or a
    /// connected device's file.
    pub pick: FilePlace,
    /// The copy developed in its place, when a card's or a device's pick was developed from a
    /// verified copy.
    pub used: Option<PathBuf>,
    /// The copy in the originals folder developed in its place, when a card's or a device's pick
    /// was copied.
    pub copied_to: Option<PathBuf>,
    /// The file the photograph is made of: the pick's, or its copy's.
    pub file: ReadFile,
    pub moment: Option<MomentId>,
}

/// How a Develop treats picks on removable media (`pick.develop`'s `use_copies`,
/// `copy_to_originals` and `confirm_removable`), and the connected devices it reads.
#[derive(Clone, Copy)]
pub(crate) struct OnRemovable<'a> {
    /// Develop a card's or a device's pick from its verified copy in an indexed folder, when it
    /// has one.
    pub use_copies: bool,
    /// Copy a card's or a device's pick into this originals folder and develop the copy.
    pub copy_to: Option<&'a Path>,
    /// Develop a card's pick from the card itself. A device's pick is never developed from the
    /// device.
    pub confirm_removable: bool,
    /// The connected devices the Develop reads.
    pub devices: &'a DeviceReaders,
}

/// A removable pick's bytes as a Develop reads them: a file on a card, or a connected device's
/// file read over its connection.
enum PickSource<'a> {
    File(FileSource),
    Device(device::DeviceSource<'a>),
}

impl<'a> PickSource<'a> {
    /// The source of the file at `place`, `len` bytes long and modified at `modified_ns` as the
    /// index records it (a device's file has no other record).
    fn open(
        place: &FilePlace,
        len: u64,
        modified_ns: Option<i64>,
        devices: &DeviceReaders,
        control: &'a JobControl,
    ) -> Result<Self, Error> {
        match place {
            FilePlace::Disk(path) => Ok(Self::File(FileSource::open(path)?)),
            FilePlace::Device(locator) => Ok(Self::Device(devices.open(
                locator,
                len,
                modified_ns,
                control,
            )?)),
        }
    }

    /// All of its bytes and their SHA-256, read once.
    fn read(
        &mut self,
        devices: &DeviceReaders,
        control: &JobControl,
        pause: &dyn Fn(Phase),
    ) -> Result<(Vec<u8>, String), Error> {
        match self {
            Self::File(source) => read_source(source, control, pause),
            Self::Device(source) => devices.read(source, control, pause),
        }
    }

    fn source(&self) -> &dyn CopySource {
        match self {
            Self::File(source) => source,
            Self::Device(source) => source,
        }
    }
}

/// Read one planned file for a Develop, on the worker: refused at once when its volume or device
/// is not connected; otherwise read and interpreted. A card's or a device's pick is read once, its
/// fingerprint streamed, then, in this order: with `use_copies`, developed from the first copy in
/// an indexed folder that proves to hold its bytes; with `copy_to`, copied into that originals
/// folder's dated folder with the JPEG of its RAW+JPEG pair, from the same bytes, and developed
/// from the copy ([`copy::stage`]), `copying` hearing the copy start; with `confirm_removable`, a
/// card's pick developed from the card; otherwise refused (`conflict`, naming why). A device's
/// pick is read over its connection (`device.rs`) and is never developed from the device. A copy
/// is put in place only once its file is interpreted, so a file that cannot be developed leaves no
/// copy. With `keep`, for a Develop of this one file, what was read is kept for the preparation
/// that follows ([`ReadFile::kept`]). `pause` hears each phase, for a test to hold it there;
/// [`Phase::Verified`] is the file ready to commit.
pub(crate) fn develop_file(
    file: &PlannedFile,
    removable: OnRemovable<'_>,
    keep: bool,
    control: &JobControl,
    pause: &dyn Fn(Phase),
    copying: &dyn Fn(),
) -> Result<Developed, Error> {
    if let Some(label) = &file.offline {
        let what = match file.place {
            FilePlace::Disk(_) => "the volume",
            FilePlace::Device(_) => "the device",
        };
        return Err(Error::source_unavailable(format!(
            "{what} {label} is not connected"
        )));
    }
    let developed = |file_read, used, copied_to| {
        pause(Phase::Verified);
        Ok(Developed {
            pick: file.place.clone(),
            used,
            copied_to,
            file: file_read,
            moment: file.moment.clone(),
        })
    };
    if file.removable.is_none() {
        let path = file.place.on_disk("developing")?;
        return developed(read(path, keep, control, pause)?, None, None);
    }
    let devices = removable.devices;
    let mut source = PickSource::open(&file.place, file.bytes, file.modified_ns, devices, control)?;
    let (bytes, fingerprint) = source.read(devices, control, pause)?;
    if removable.use_copies
        && !file.copies.is_empty()
        && let Some((path, signature)) = verified_copy(
            &fingerprint,
            source.source().len(),
            &file.place,
            &file.copies,
            control,
            pause,
        )?
    {
        let interpreted = interpret(bytes, keep, JpegProfiles::Srgb, control)?;
        let read = ReadFile::new(path.clone(), signature, fingerprint, interpreted)?;
        return developed(read, Some(path), None);
    }
    if let Some(originals) = removable.copy_to {
        copying();
        let day = header_of(&bytes)
            .capture
            .as_ref()
            .map(crate::catalog_types::CaptureTime::local_day);
        let folder = copy::dated_folder(originals, day);
        let staged = copy::stage(
            copy::Bytes::of(source.source(), &bytes, &fingerprint),
            &folder,
            control,
            pause,
        )?;
        let interpreted = interpret(bytes, keep, JpegProfiles::Srgb, control)?;
        // The JPEG of its RAW+JPEG pair goes with it, into the same folder.
        let companion = match &file.companion {
            Some(companion) => {
                let mut source = PickSource::open(
                    &companion.place,
                    companion.bytes,
                    companion.modified_ns,
                    devices,
                    control,
                )?;
                let (bytes, fingerprint) = source.read(devices, control, pause)?;
                Some(copy::stage(
                    copy::Bytes::of(source.source(), &bytes, &fingerprint),
                    &folder,
                    control,
                    pause,
                )?)
            }
            None => None,
        };
        control.checkpoint()?;
        let placed = staged.place()?;
        if let Some(companion) = companion {
            companion.place()?;
        }
        let (path, signature) = EditorService::request_signature(&placed)?;
        let read = ReadFile::new(path.clone(), signature, fingerprint, interpreted)?;
        return developed(read, None, Some(path));
    }
    match source {
        PickSource::File(source) if removable.confirm_removable => {
            let interpreted = interpret(bytes, keep, JpegProfiles::Srgb, control)?;
            let read = ReadFile::new(source.path, source.signature, fingerprint, interpreted)?;
            developed(read, None, None)
        }
        PickSource::File(_) => Err(Error::conflict(format!(
            "no copy of {} in an indexed folder holds its bytes; copy_to_originals copies it to \
             the originals folder, confirm_removable develops it from the removable volume",
            file.place.display()
        ))),
        PickSource::Device(source) => Err(Error::conflict(format!(
            "no copy of {} in an indexed folder holds its bytes, and a camera's or phone's \
             photographs are copied before they are developed: copy_to_originals copies it to the \
             originals folder",
            source.shown()
        ))),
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
