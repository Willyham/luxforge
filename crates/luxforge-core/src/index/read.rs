//! One file's header, read on an index worker: the file is opened, its signature taken from the open
//! handle, and its header read within the header reader's byte and read budget
//! (`export::metadata::header`). No image data is read and nothing is hashed. A file of a supported
//! extension whose container the reader does not recognize, or whose read fails, is listed as
//! unreadable with the reason.
//!
//! A connected device's file ([`DeviceTask`]) is read the same way through the device port's ranged
//! reads ([`crate::device_source::DeviceFileReader`]), its signature the one its listing gave. A read
//! that fails because the device left or locked is the device's state, not the file's: it answers
//! [`HeaderOutcome::Unavailable`] and the row stays pending.
use crate::{
    SourceTag,
    catalog_types::{
        DeviceLocator, FilePlace, FileRecord, FileSignature, HeaderState, VolumeId, born_ns,
    },
    device_source::{DeviceFileReader, device_gone},
    export::metadata::header::{Container, PositionalRead, read_header},
};
use luxforge_devices::{Device, DeviceError, Priority};
use std::{fs::File, io::ErrorKind, path::PathBuf, sync::Arc};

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
    /// The connected device answers no part reads: the header waits, its row pending, for a whole
    /// file to be read, for this reason.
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

/// Read the header of `task`'s file on its device, through ranged reads at background priority.
pub(crate) fn read_device(task: &DeviceTask) -> HeaderOutcome {
    let cancelled = task.cancelled.clone();
    let mut reader = DeviceFileReader::new(
        task.device.clone(),
        task.locator.path.clone(),
        Priority::Background,
        move || cancelled(),
    );
    let header = header_of(&mut reader, task.signature.len);
    if reader.failure() == Some(&DeviceError::NoPartReads) {
        return HeaderOutcome::Deferred(super::lane::NO_PART_READS.into());
    }
    if let Some(failure) = reader.failure()
        && (device_gone(failure) || *failure == DeviceError::Cancelled)
    {
        return HeaderOutcome::Unavailable(format!(
            "{} could not be read: {failure}",
            task.locator.name()
        ));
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
            Err("not a JPEG or a RAW container Luxforge reads".into())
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
}
