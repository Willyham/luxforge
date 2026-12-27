//! The port's plain data: devices, their files, priorities and errors.
#![forbid(unsafe_code)]

use sha2::{Digest, Sha256};
use std::{fmt, io, time::SystemTime};

/// The most bytes one [`crate::Device::read`] returns. PTP serves one request at a time and a read
/// sent to the device cannot be interrupted, so callers split larger reads into ranges of this
/// size, which bounds how long a more urgent request waits behind one.
pub const MAX_READ: u64 = 4 * 1024 * 1024;

/// A device's identity, stable across connections: a hash of the platform's persistent identifier
/// for it, so neither that identifier nor a serial number is ever shown or logged.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceId([u8; 16]);

impl DeviceId {
    /// The identity of the device whose platform identifier is `persistent`, salted with the
    /// backend's name so identifiers from different platforms never meet.
    pub fn derive(backend: &str, persistent: &str) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"luxforge-device\0");
        hash.update(backend.as_bytes());
        hash.update([0]);
        hash.update(persistent.as_bytes());
        let digest = hash.finalize();
        let mut id = [0; 16];
        id.copy_from_slice(&digest[..16]);
        Self(id)
    }

    /// The identity as 32 lowercase hexadecimal digits.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Read an identity written by [`DeviceId::to_hex`].
    pub fn from_hex(text: &str) -> Option<Self> {
        if text.len() != 32 || !text.is_ascii() {
            return None;
        }
        let mut id = [0; 16];
        for (i, byte) in id.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self(id))
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceId({})", self.to_hex())
    }
}

/// What the platform says a device is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    Camera,
    /// A phone or tablet (on macOS, an Apple device that restricts access while locked).
    Phone,
}

/// A connected device as the port knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: DeviceId,
    /// The name the device gives itself ("X100VI", "Anna's iPhone").
    pub name: String,
    pub kind: DeviceKind,
}

/// Where a connected device's session stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceState {
    /// Connected; the session is opening, or the device has reported no file yet.
    Opening,
    /// The session is open and the device has reported its first files (or that it holds none):
    /// requests are served for every file reported so far. Its listing may still be growing
    /// ([`DeviceStatus::complete`]).
    Ready,
    /// The device refuses access until it is unlocked (a phone that is locked or has not trusted
    /// this computer). Requests fail with [`DeviceError::Locked`].
    Locked,
}

/// A connected device and its state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceStatus {
    pub info: DeviceInfo,
    pub state: DeviceState,
    /// Whether the device answers reads of part of a file. `None` until the session is open.
    /// Without them, [`crate::Device::read`] fails with [`DeviceError::NoPartReads`] and only
    /// thumbnails and whole-file fetches work.
    pub part_reads: Option<bool>,
    /// How many files the device has reported so far.
    pub files: usize,
    /// Whether the device has reported every file it holds. Until then its listing is partial and
    /// grows, for minutes on a full card.
    pub complete: bool,
}

/// What a device has reported of its files: all of them, or those known so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub files: Vec<DeviceFile>,
    /// Whether these are every file on the device. Only a complete listing says that a file is not
    /// there.
    pub complete: bool,
}

/// How far a device's listing has come, without asking the device ([`crate::Device::progress`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListingProgress {
    pub files: usize,
    pub complete: bool,
}

/// A change to the connected devices. Each is a hint; [`crate::DevicePort::devices`] is the
/// state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    Connected(DeviceStatus),
    /// The device can be read (its state is now [`DeviceState::Ready`]), with whether it answers
    /// part reads. Its listing may still be growing.
    Ready {
        id: DeviceId,
        part_reads: bool,
    },
    /// The listing of a ready device grew to `files`, or completed. Growth is coalesced to at most
    /// one event a device every [`crate::GROWTH_INTERVAL`]; the completion is sent at once. A
    /// listing already complete as the device became ready sends none.
    Listing {
        id: DeviceId,
        files: usize,
        complete: bool,
    },
    Locked(DeviceId),
    Unlocked(DeviceId),
    Disconnected(DeviceId),
    /// Events were dropped because the receiver fell behind: read
    /// [`crate::DevicePort::devices`] again.
    Resync,
}

/// One file on a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceFile {
    /// The file's name ("DSCF0001.RAF").
    pub name: String,
    /// The folders above it on the device, `/`-separated, without a leading or trailing `/`
    /// ("DCIM/100_FUJI"); empty at the device's root.
    pub folder: String,
    pub length: u64,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    /// Pixel size as the device reports it.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The EXIF orientation (1 to 8) the device reports.
    pub orientation: Option<u8>,
    /// Whether the device calls it a RAW file.
    pub raw: bool,
    /// For a JPEG the camera wrote beside a RAW, that RAW's [`DeviceFile::path`], where the
    /// platform pairs them.
    pub raw_pair: Option<String>,
}

impl DeviceFile {
    /// The file's place on the device, which names it in every request:
    /// `folder/name` ("DCIM/100_FUJI/DSCF0001.RAF").
    pub fn path(&self) -> String {
        if self.folder.is_empty() {
            self.name.clone()
        } else {
            format!("{}/{}", self.folder, self.name)
        }
    }
}

/// How urgent a request is. A device serves the most urgent queued request first, in the order
/// requests of one priority were made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Priority {
    /// Wanted on screen now (the loupe's frame and its look-ahead).
    Urgent,
    /// Wanted soon (visible grid cells).
    High,
    #[default]
    Normal,
    /// Background work (headers, previews no one is looking at, copies).
    Background,
}

impl Priority {
    pub(crate) const COUNT: usize = 4;

    pub(crate) fn index(self) -> usize {
        match self {
            Priority::Urgent => 0,
            Priority::High => 1,
            Priority::Normal => 2,
            Priority::Background => 3,
        }
    }
}

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceError {
    /// This platform has no device backend.
    Unsupported,
    /// The device is not connected, disconnected before answering, or its session failed.
    Unavailable,
    /// The device is locked; it answers again once unlocked.
    Locked,
    /// The device's queue is full ([`crate::QUEUE_CAPACITY`]); ask again later.
    Busy,
    /// No file at that path on the device.
    NotFound,
    /// The device has not reported a file at that path, but its listing is still growing: it may
    /// yet.
    NotYetListed,
    /// A read starting past the end of the file.
    OutOfRange,
    /// A read longer than [`MAX_READ`].
    TooLarge,
    /// The device does not answer part reads.
    NoPartReads,
    /// The request was withdrawn.
    Cancelled,
    /// A fetch's destination already exists; nothing is ever replaced.
    Exists,
    /// A local file operation failed (a fetch's destination).
    Io {
        kind: io::ErrorKind,
        message: String,
    },
    /// The platform refused the request for another reason, as it described it.
    Platform(String),
}

impl From<io::Error> for DeviceError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::AlreadyExists {
            DeviceError::Exists
        } else {
            DeviceError::Io {
                kind: error.kind(),
                message: error.to_string(),
            }
        }
    }
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeviceError::Unsupported => f.write_str("connected devices are not supported here"),
            DeviceError::Unavailable => f.write_str("the device is not available"),
            DeviceError::Locked => f.write_str("the device is locked"),
            DeviceError::Busy => f.write_str("too many requests are waiting for the device"),
            DeviceError::NotFound => f.write_str("no such file on the device"),
            DeviceError::NotYetListed => {
                f.write_str("the device is still being read and has not reported it yet")
            }
            DeviceError::OutOfRange => f.write_str("the read starts past the end of the file"),
            DeviceError::TooLarge => write!(f, "a read is at most {MAX_READ} bytes"),
            DeviceError::NoPartReads => f.write_str("the device does not answer part reads"),
            DeviceError::Cancelled => f.write_str("the request was withdrawn"),
            DeviceError::Exists => f.write_str("the destination already exists"),
            DeviceError::Io { message, .. } => write!(f, "file error: {message}"),
            DeviceError::Platform(message) => write!(f, "the device refused: {message}"),
        }
    }
}

impl std::error::Error for DeviceError {}
