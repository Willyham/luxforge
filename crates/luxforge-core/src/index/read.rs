//! One file's header, read on an index worker: the file is opened, its signature taken from the open
//! handle, and its header read within the header reader's byte and read budget
//! (`export::metadata::header`). No image data is read and nothing is hashed. A file of a supported
//! extension whose container the reader does not recognize, or whose read fails, is listed as
//! unreadable with the reason.
//!
//! A connected device's file ([`DeviceTask`]) is read the same way through the device port's ranged
//! reads ([`crate::device_source::DeviceFileReader`]), its signature the one its listing gave. A read
//! that fails because the device left or locked is the device's state, not the file's: it answers
//! [`HeaderOutcome::Unavailable`] and the row stays pending. A device whose queue stays full past
//! the read's bound is busy, not the file unreadable: the row stays pending for a later listing
//! ([`HeaderOutcome::Deferred`]).
use crate::{
    SourceTag,
    catalog_types::{
        DeviceLocator, FilePlace, FileRecord, FileSignature, HeaderState, VolumeId, born_ns,
    },
    device_source::{DeviceFileReader, device_gone},
    export::metadata::header::{Container, PositionalRead, read_header},
};
use luxforge_devices::{Device, DeviceError, Priority};
use std::{fs::File, io::ErrorKind, path::PathBuf, sync::Arc, time::Duration};

/// One file whose header is to be read.
#[derive(Clone, Debug)]
pub(crate) struct FileTask {
    pub path: PathBuf,
    pub folder: PathBuf,
    pub name: String,
    pub kind: SourceTag,
    pub volume_id: VolumeId,
    /// The listing's time, which the record carries as when it was last seen.
    pub seen_ms: i64,
}

impl FileTask {
    /// The record of this file before its header is read, as it was listed: its signature and its
    /// birth time.
    pub(crate) fn pending(&self, signature: FileSignature, born_ns: Option<i64>) -> FileRecord {
        self.record((signature, born_ns), HeaderState::Pending)
    }

    fn record(&self, (signature, born_ns): Stat, header: HeaderState) -> FileRecord {
        FileRecord {
            path: FilePlace::Disk(self.path.clone()),
            folder: FilePlace::Disk(self.folder.clone()),
            name: self.name.clone(),
            volume_id: self.volume_id.clone(),
            signature,
            born_ns,
            kind: self.kind,
            header,
            last_seen_ms: self.seen_ms,
        }
    }
}

/// One connected device's file whose header is to be read, as its listing described it.
#[derive(Clone)]
pub(crate) struct DeviceTask {
    pub device: Device,
    pub locator: DeviceLocator,
    pub kind: SourceTag,
    pub volume_id: VolumeId,
    /// Its length and file dates from the device's listing: the file's signature.
    pub signature: FileSignature,
    pub born_ns: Option<i64>,
    pub seen_ms: i64,
    /// Whether its listing was withdrawn, which a read waiting on the device asks.
    pub cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Wait up to the given time before asking a busy device again, cancellably: whether the
    /// listing was withdrawn meanwhile.
    pub pause: Arc<dyn Fn(Duration) -> bool + Send + Sync>,
}

impl std::fmt::Debug for DeviceTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceTask")
            .field("locator", &self.locator)
            .field("signature", &self.signature)
            .finish()
    }
}

impl DeviceTask {
    /// The record of this file as it was listed, its header still to read.
    pub(crate) fn pending(&self) -> FileRecord {
        self.record(HeaderState::Pending)
    }

    fn record(&self, header: HeaderState) -> FileRecord {
        FileRecord {
            path: FilePlace::Device(self.locator.clone()),
            folder: FilePlace::Device(self.locator.folder()),
            name: self.locator.name().to_owned(),
            volume_id: self.volume_id.clone(),
            signature: self.signature,
            born_ns: self.born_ns,
            kind: self.kind,
            header,
            last_seen_ms: self.seen_ms,
        }
    }
}

/// A header read a worker takes: a file on disk, or a connected device's.
#[derive(Clone, Debug)]
pub(crate) enum HeaderTask {
    Disk(FileTask),
    Device(DeviceTask),
}

impl HeaderTask {
    /// The record before its header is read, which a read that panicked leaves unreadable.
    pub(crate) fn unread(&self) -> FileRecord {
        match self {
            Self::Disk(task) => task.pending(
                FileSignature {
                    len: 0,
                    modified_ns: 0,
                    identity: None,
                },
                None,
            ),
            Self::Device(task) => task.pending(),
        }
    }

    pub(crate) fn read(&self) -> HeaderOutcome {
        match self {
            Self::Disk(task) => read_file(task),
            Self::Device(task) => read_device(task),
        }
    }
}

/// What a stat of the file gives the record: its signature and birth time.
type Stat = (FileSignature, Option<i64>);

/// What reading one file's header found.
#[derive(Debug)]
pub(crate) enum HeaderOutcome {
    /// The file's record, its header read or unreadable.
    Read(Box<FileRecord>),
    /// The file is gone since it was listed.
    Vanished(PathBuf),
    /// The connected device the file is on left, locked or failed while it was read: its row stays
    /// as listed, and the listing ends `source-unavailable`.
    Unavailable(String),
    /// The connected device answers no part reads, or stayed busy: the header waits, its row
    /// pending, for a whole file or a later listing to read it, for this reason.
    Deferred(String),
}

/// Read the header of `task`'s file.
pub(crate) fn read_file(task: &FileTask) -> HeaderOutcome {
    let mut file = match File::open(&task.path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return HeaderOutcome::Vanished(task.path.clone());
        }
        Err(error) => return unreadable(task, None, &format!("cannot open it: {}", error.kind())),
    };
    let stat = match file.metadata() {
        Ok(metadata) => (FileSignature::of(&metadata), born_ns(&metadata)),
        Err(error) => return unreadable(task, None, &format!("cannot read it: {}", error.kind())),
    };
    match header_of(&mut file, stat.0.len) {
        Ok(header) => HeaderOutcome::Read(Box::new(task.record(stat, header))),
        Err(reason) => unreadable(task, Some(stat), &reason),
    }
}

/// Why a device's header is left pending when its device stayed busy (its queue full) for as long
/// as a read keeps asking: a later listing reads it.
pub(crate) const DEVICE_BUSY: &str =
    "the device stayed busy, so some headers wait for a later listing to read them";

/// Why a device's header is left pending when its read failed while the device was still reporting
/// its files: the next listing reads it.
const STILL_LISTING: &str =
    "the device is still reporting its files, so some headers wait for the next listing";

/// Read the header of `task`'s file on its device, through ranged reads at background priority.
/// A device whose queue is full (`Busy`) is asked again after the task's cancellable pause, as the
/// preview lane asks it, for at most 30 s; still busy then, the header is left pending for a later
/// listing, never unreadable.
pub(crate) fn read_device(task: &DeviceTask) -> HeaderOutcome {
    read_device_with(task, |reader| reader)
}

/// [`read_device`], its reader shaped by `shape` (a test's shorter bound on a busy device).
fn read_device_with(
    task: &DeviceTask,
    shape: impl FnOnce(DeviceFileReader) -> DeviceFileReader,
) -> HeaderOutcome {
    let cancelled = task.cancelled.clone();
    let paused = task.pause.clone();
    let mut reader = shape(
        DeviceFileReader::new(
            task.device.clone(),
            task.locator.path.clone(),
            Priority::Background,
            move || cancelled(),
        )
        .pausing_when_busy(move |pause| paused(pause)),
    );
    let header = header_of(&mut reader, task.signature.len);
    match reader.failure() {
        Some(DeviceError::NoPartReads) => {
            return HeaderOutcome::Deferred(super::lane::NO_PART_READS.into());
        }
        Some(DeviceError::Busy) => return HeaderOutcome::Deferred(DEVICE_BUSY.into()),
        Some(failure) if device_gone(failure) || *failure == DeviceError::Cancelled => {
            return HeaderOutcome::Unavailable(format!(
                "{} could not be read: {failure}",
                task.locator.name()
            ));
        }
        // While the device's card is still being read, a file it took back, or a read it was too
        // busy to answer, says nothing of the file.
        Some(DeviceError::NotYetListed | DeviceError::NotFound | DeviceError::Platform(_))
            if task.device.progress().is_ok_and(|now| !now.complete) =>
        {
            return HeaderOutcome::Deferred(STILL_LISTING.into());
        }
        _ => {}
    }
    let header = header.unwrap_or_else(HeaderState::Unreadable);
    HeaderOutcome::Read(Box::new(task.record(header)))
}

/// The header of a device's file read from its whole copy at `path` (in the device spool), for a
/// device that answers no part reads: the header, or unreadable with why.
pub(crate) fn header_of_copy(path: &std::path::Path) -> HeaderState {
    let read = File::open(path)
        .map_err(|error| format!("cannot open its copy: {}", error.kind()))
        .and_then(|mut file| {
            let len = file
                .metadata()
                .map_err(|error| format!("cannot read its copy: {}", error.kind()))?
                .len();
            header_of(&mut file, len)
        });
    read.unwrap_or_else(HeaderState::Unreadable)
}

/// The header of a file `len` bytes long read through `reader`, or why it is unreadable.
fn header_of<R: PositionalRead + ?Sized>(reader: &mut R, len: u64) -> Result<HeaderState, String> {
    match read_header(reader, len) {
        Ok(read) if read.header.container == Container::Unknown => {
            Err("not a picture or a RAW container Luxforge reads".into())
        }
        Ok(read) => Ok(HeaderState::Ok(Box::new(read.header.metadata()))),
        Err(error) => Err(format!("cannot read its header: {}", error.kind())),
    }
}

fn unreadable(task: &FileTask, stat: Option<Stat>, reason: &str) -> HeaderOutcome {
    let stat = stat.unwrap_or((
        FileSignature {
            len: 0,
            modified_ns: 0,
            identity: None,
        },
        None,
    ));
    HeaderOutcome::Read(Box::new(
        task.record(stat, HeaderState::Unreadable(reason.to_owned())),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(path: PathBuf) -> FileTask {
        FileTask {
            folder: path.parent().unwrap().to_path_buf(),
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            kind: SourceTag::Jpeg,
            volume_id: VolumeId::parse("volume-0123456789").unwrap(),
            seen_ms: 7,
        }
    }

    #[test]
    fn a_header_is_read_an_unknown_container_is_unreadable_and_a_gone_file_vanished() {
        let dir = luxforge_testbase::paths::temp_dir("index-read");
        let jpeg = dir.join("a.jpg");
        std::fs::copy(luxforge_testbase::paths::jpeg(), &jpeg).unwrap();
        let HeaderOutcome::Read(record) = read_file(&task(jpeg.clone())) else {
            panic!("read");
        };
        assert!(matches!(record.header, HeaderState::Ok(_)), "{record:?}");
        assert_eq!(
            record.signature.len,
            std::fs::metadata(&jpeg).unwrap().len()
        );
        assert_eq!(record.last_seen_ms, 7);

        let junk = dir.join("b.nef");
        std::fs::write(&junk, b"not a raw file").unwrap();
        let HeaderOutcome::Read(record) = read_file(&task(junk)) else {
            panic!("read");
        };
        assert!(
            matches!(&record.header, HeaderState::Unreadable(reason) if reason.contains("container")),
            "{record:?}"
        );
        assert_eq!(record.signature.len, 14);

        assert!(matches!(
            read_file(&task(dir.join("gone.jpg"))),
            HeaderOutcome::Vanished(_)
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A device whose queue is full (`Busy`) is asked again: a header read made while it is full
    /// waits, cancellably, and reads the header once the queue drains; one still busy past its
    /// bound leaves the header pending for a later listing, never unreadable.
    #[test]
    #[luxforge_test_macros::slow]
    fn device_source_a_busy_device_is_asked_again_and_left_pending_never_unreadable() {
        use crate::catalog_types::DeviceKey;
        use luxforge_devices::{
            DevicePort, QUEUE_CAPACITY,
            scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile},
        };
        use luxforge_testbase::Gate;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc::sync_channel,
        };

        let (events, _events) = sync_channel(64);
        let port = ScriptedDevices::new(events);
        let gate = Arc::new(Gate::new());
        gate.shut();
        let held = gate.clone();
        let jpeg = std::fs::read(luxforge_testbase::paths::jpeg()).unwrap();
        let id = port.connect(
            ScriptedDevice::camera("X100VI")
                .file(ScriptedFile::new("DCIM/hold.jpg", vec![0; 100]))
                .hold_at("DCIM/hold.jpg", 0, move || held.pass())
                .file(ScriptedFile::new("DCIM/a.jpg", jpeg.clone())),
        );
        let device = port.device(id).unwrap();
        // The device's thread is held serving one read; its queue is then filled.
        let _holding = device
            .read("DCIM/hold.jpg", 0, 1, Priority::Urgent)
            .unwrap();
        gate.wait_reached(1, "the held read");
        let mut queued = Vec::new();
        loop {
            match device.read("DCIM/hold.jpg", 10, 1, Priority::Background) {
                Ok(pending) => queued.push(pending),
                Err(error) => {
                    assert_eq!(error, DeviceError::Busy);
                    break;
                }
            }
        }
        assert_eq!(queued.len(), QUEUE_CAPACITY);

        let key = DeviceKey(id);
        let control = Arc::new(crate::jobs::JobControl::new());
        let pauses = Arc::new(AtomicUsize::new(0));
        let pause = {
            let (control, pauses) = (control.clone(), pauses.clone());
            move |pause| {
                pauses.fetch_add(1, Ordering::SeqCst);
                control.wait_cancelled(pause)
            }
        };
        let task = DeviceTask {
            device: device.clone(),
            locator: DeviceLocator::new(key, "DCIM/a.jpg").unwrap(),
            kind: SourceTag::Jpeg,
            volume_id: key.volume_id(),
            signature: FileSignature {
                len: jpeg.len() as u64,
                modified_ns: 0,
                identity: None,
            },
            born_ns: None,
            seen_ms: 7,
            cancelled: Arc::new(|| false),
            pause: Arc::new(pause),
        };
        match read_device_with(&task, |reader| {
            reader.busy_for_at_most(Duration::from_millis(60))
        }) {
            HeaderOutcome::Deferred(reason) => assert_eq!(reason, DEVICE_BUSY),
            other => panic!("still busy, the header is pending: {other:?}"),
        }

        let before = pauses.load(Ordering::SeqCst);
        assert!(before > 0, "the bounded read paused before it gave up");
        let reading = {
            let task = task.clone();
            std::thread::spawn(move || read_device(&task))
        };
        luxforge_testbase::wait_for("the read to pause on the busy device", || {
            (pauses.load(Ordering::SeqCst) > before).then_some(())
        });
        assert!(!reading.is_finished(), "the read waits on the busy device");
        gate.open();
        match reading.join().unwrap() {
            HeaderOutcome::Read(record) => {
                assert!(matches!(record.header, HeaderState::Ok(_)), "{record:?}");
            }
            other => panic!("the header is read once the queue drains: {other:?}"),
        }
        drop(queued);
    }
}
