//! One file's header, read on an index worker: the file is opened, its signature taken from the open
//! handle, and its header read within the header reader's byte and read budget
//! (`export::metadata::header`). No image data is read and nothing is hashed. A file of a supported
//! extension whose container the reader does not recognize, or whose read fails, is listed as
//! unreadable with the reason.
//!
//! A file on a connected device is read the same way through the device's read queue
//! ([`read_device_file`]), in the headers' place in its order: its signature is the listing's, and
//! the header reader takes the device file's bytes, asked of the device a block at a time, in
//! place of an open file. A device that does not read parts of files hands the file over whole
//! into the spool, and the header is read from there. Nothing here opens a device file's locator:
//! a [`DeviceTask`] carries no path.
use crate::{
    ErrorKind as Kind, SourceTag,
    catalog_types::{
        DeviceLocator, FileLocation, FileRecord, FileSignature, HeaderState, VolumeId, born_ns,
    },
    device_reads::{DeviceReads, Opened, Positioned, ReadClass, Stop},
    export::metadata::header::{Container, read_header},
};
use luxforge_devices::{DeviceError, DeviceFile};
use std::{
    fs::File,
    io::ErrorKind,
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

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
            path: FileLocation::Disk(self.path.clone()),
            folder: FileLocation::Disk(self.folder.clone()),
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

/// What a stat of the file gives the record: its signature and birth time.
type Stat = (FileSignature, Option<i64>);

/// What reading one file's header found.
#[derive(Debug)]
pub(crate) enum HeaderOutcome {
    /// The file's record, its header read or unreadable.
    Read(Box<FileRecord>),
    /// The file is gone since it was listed.
    Vanished(FileLocation),
    /// The file's device left, locked or failed during the read, described for the job's error:
    /// nothing is written, and the row keeps its header pending.
    Lost(String),
}

/// One device file whose header is to be read: the devices' read queues and spool, the file as
/// the device listed it, its place, its record as it was listed, header pending, and the listing
/// job's cancellation.
#[derive(Clone)]
pub(crate) struct DeviceTask {
    pub reads: Arc<DeviceReads>,
    pub file: DeviceFile,
    pub locator: DeviceLocator,
    pub listed: FileRecord,
    pub stop: Stop,
}

/// A time as the index stores one, in nanoseconds since the Unix epoch.
fn ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => since.as_nanos().min(i64::MAX as u128) as i64,
        Err(before) => -(before.duration().as_nanos().min(i64::MAX as u128) as i64),
    }
}

/// A device file's signature: its length and its modification date, the creation date where the
/// device gives no other, and 0 where it gives neither. A device file has no file identity.
pub(crate) fn device_signature(file: &DeviceFile) -> FileSignature {
    FileSignature {
        len: file.length,
        modified_ns: file.modified.or(file.created).map_or(0, ns),
        identity: None,
    }
}

/// A device file's creation date as the index keeps a birth time.
pub(crate) fn device_born_ns(file: &DeviceFile) -> Option<i64> {
    file.created.map(ns)
}

/// The record of the device file `file`, of kind `kind`, at `locator`, as it was listed at
/// `seen_ms`: from the listing alone, its header pending.
pub(crate) fn device_pending(
    file: &DeviceFile,
    locator: &DeviceLocator,
    kind: SourceTag,
    seen_ms: i64,
) -> FileRecord {
    FileRecord {
        path: FileLocation::Device(locator.clone()),
        folder: FileLocation::Device(locator.parent()),
        name: locator.name().to_owned(),
        volume_id: locator.device().clone(),
        signature: device_signature(file),
        born_ns: device_born_ns(file),
        kind,
        header: HeaderState::Pending,
        last_seen_ms: seen_ms,
    }
}

/// Read the header of `task`'s device file: through ranged reads of the device, or from the
/// whole file in the spool where the device reads no parts of files.
pub(crate) fn read_device_file(task: &DeviceTask) -> HeaderOutcome {
    let unreadable = |reason: &str| {
        HeaderOutcome::Read(Box::new(FileRecord {
            header: HeaderState::Unreadable(reason.to_owned()),
            ..task.listed.clone()
        }))
    };
    let file = task.reads.file(
        &task.locator,
        task.listed.signature,
        ReadClass::Headers,
        task.stop.clone(),
    );
    let opened = match file.open() {
        Ok(opened) => opened,
        // A file larger than the whole spool is never read whole.
        Err(error) if error.kind == Kind::ResourceLimit => return unreadable(&error.detail),
        // The device left, the listing was cancelled or the spool could not be written: the
        // header stays pending.
        Err(error) => return HeaderOutcome::Lost(error.detail),
    };
    let read = match &opened {
        Opened::Ranged(source) => read_header(
            &mut Positioned::new(source, task.file.length),
            task.file.length,
        ),
        Opened::Whole(spooled) => {
            File::open(spooled.path()).and_then(|mut file| read_header(&mut file, task.file.length))
        }
    };
    // A reader that makes do with what it read before a failure still met the device's failure.
    let read = match &opened {
        Opened::Ranged(source) => match source.failure() {
            Some(failure) => Err(std::io::Error::from(failure)),
            None => read,
        },
        Opened::Whole(_) => read,
    };
    match read {
        Ok(read) if read.header.container == Container::Unknown => {
            unreadable("not a JPEG or a RAW container Luxforge reads")
        }
        Ok(read) => HeaderOutcome::Read(Box::new(FileRecord {
            header: HeaderState::Ok(Box::new(read.header.metadata())),
            ..task.listed.clone()
        })),
        Err(error) => match DeviceError::of(&error) {
            Some(DeviceError::NotFound) => HeaderOutcome::Vanished(task.listed.path.clone()),
            Some(
                lost @ (DeviceError::SourceUnavailable(_)
                | DeviceError::Unsupported
                | DeviceError::Cancelled),
            ) => HeaderOutcome::Lost(lost.to_string()),
            _ => unreadable(&format!("cannot read its header: {}", error.kind())),
        },
    }
}

/// Read the header of `task`'s file.
pub(crate) fn read_file(task: &FileTask) -> HeaderOutcome {
    let mut file = match File::open(&task.path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return HeaderOutcome::Vanished(FileLocation::Disk(task.path.clone()));
        }
        Err(error) => return unreadable(task, None, &format!("cannot open it: {}", error.kind())),
    };
    let stat = match file.metadata() {
        Ok(metadata) => (FileSignature::of(&metadata), born_ns(&metadata)),
        Err(error) => return unreadable(task, None, &format!("cannot read it: {}", error.kind())),
    };
    let header = match read_header(&mut file, stat.0.len) {
        Ok(read) if read.header.container == Container::Unknown => {
            return unreadable(
                task,
                Some(stat),
                "not a JPEG or a RAW container Luxforge reads",
            );
        }
        Ok(read) => read.header.metadata(),
        Err(error) => {
            return unreadable(
                task,
                Some(stat),
                &format!("cannot read its header: {}", error.kind()),
            );
        }
    };
    HeaderOutcome::Read(Box::new(
        task.record(stat, HeaderState::Ok(Box::new(header))),
    ))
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
