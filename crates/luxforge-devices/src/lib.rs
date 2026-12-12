//! Cameras and phones connected by cable, behind one read-only port
//! (`docs/design/connected-cameras.md`, "Reading from a device").
//!
//! A camera on USB mounts no volume: it lists objects and hands over their bytes. A
//! [`DevicePort`] is everything Luxforge asks of one:
//!
//! - **The devices now**, [`DevicePort::devices`], and a [`DeviceEvent`] when one connects,
//!   disconnects, locks or unlocks, sent into the channel given to [`DevicePort::subscribe`].
//! - **A device's files**, [`Device::list`]: each with its path on the device, length, dates,
//!   pixel size, orientation, whether it is RAW, and a JPEG's RAW where the platform links them
//!   ([`DeviceFile`]), and whether the device answers part reads ([`Listing::part_reads`]).
//! - **A range of a file**, [`Device::read`], at most [`MAX_READ`] bytes a call.
//! - **A file's thumbnail**, [`Device::thumbnail`], as the device stores it (a small JPEG).
//! - **A whole file to a path**, [`Device::fetch`], reporting progress, cancellable, and leaving
//!   no partial file.
//!
//! Nothing else exists: no delete, rename, upload, clock or PTP command is declared anywhere in
//! this crate, so nothing built on it can change a device.
//!
//! # Threads
//!
//! PTP serves one request at a time, so each device has one thread, which owns its session and
//! runs every request for it, in the order they were asked ([`Device`]). A request is a send on
//! a bounded channel ([`QUEUE`]); the caller gets a [`Pending`] answer to wait on, or gives a
//! closure the device's thread calls with the answer. A caller that orders its own work (the
//! preview lane's priorities) asks for one request at a time and keeps the rest itself. A request
//! cancelled before the thread reaches it is answered [`DeviceError::Cancelled`] without reaching
//! the device; a running read is not interruptible below one range, which is why ranges are
//! bounded. The thread ends when the last [`Device`] for it is dropped, closing the session.
//!
//! # Notifications
//!
//! Each [`DeviceEvent`] is a hint to read [`DevicePort::devices`] again, which is the truth. The
//! port never waits on a subscriber's channel: an event a full channel refuses is dropped, since
//! the unread events ahead of it already say to look again, and the list changed before any of
//! them was sent.
//!
//! # Failure
//!
//! A device that leaves, locks or errors fails the request with
//! [`DeviceError::SourceUnavailable`], saying which ([`Unavailable`]); a fetch then removes what
//! it wrote. Callers treat a device as offline from its notification, not from a failed read.
//!
//! # Backends
//!
//! - **macOS**: ImageCaptureCore ([`platform`]), locally connected USB devices only, a phone's
//!   media as original assets. Its delegate callbacks arrive on the main thread, so a process
//!   must be running the main run loop (the desktop does; a command-line tool calls
//!   [`with_main_loop`]).
//! - **Linux and Windows**: a backend that reports devices as unsupported
//!   ([`DevicePort::supported`] is false and every request fails [`DeviceError::Unsupported`]).
//! - **Scripted** ([`ScriptedDevices`]): an in-memory device the unit tier drives every caller
//!   with, on every platform.
//!
//! The macOS binding is FFI, so it lives in this leaf crate. Every `unsafe` block sits beside a
//! `SAFETY:` comment, only `macos.rs` holds one, and nothing unsafe crosses the public API.
use std::{
    fmt, io,
    sync::{Arc, OnceLock, mpsc::SyncSender},
    time::SystemTime,
};

#[cfg(target_os = "macos")]
mod macos;
mod reader;
mod scripted;
mod service;
mod unsupported;

pub use reader::DeviceReader;
pub use scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest};
pub use service::{Device, Pending, Progress, Ticket};

/// The most bytes one [`Device::read`] returns. A running read cannot be interrupted, so this
/// bounds how long a device is busy with a range nobody wants any more.
pub const MAX_READ: usize = 4 * 1024 * 1024;

/// How many requests may wait for one device's thread. A caller that asks for more waits on the
/// channel until the thread takes one.
pub const QUEUE: usize = 64;

/// A device's persistent identifier, the same each time the device is connected to this
/// computer. It is the platform's, opaque, and never shown.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceId(String);

impl DeviceId {
    /// The identifier a device was last known by, as [`DeviceId::as_str`] gave it.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The identifier, to store.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What kind of device the platform says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    /// A camera.
    Camera,
    /// A phone or tablet.
    Phone,
}

/// A connected device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Its persistent identifier.
    pub id: DeviceId,
    /// Its name, as the device names itself ("X100VI", "Anna's iPhone").
    pub name: String,
    /// Camera or phone.
    pub kind: DeviceKind,
    /// Whether the device is locked: connected, but its files cannot be listed or read until the
    /// person unlocks it and trusts this computer.
    pub locked: bool,
}

/// A change to the connected devices. Each is a hint to read [`DevicePort::devices`] again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    /// A device was connected.
    Connected(DeviceInfo),
    /// A device was disconnected.
    Disconnected(DeviceId),
    /// A device was locked.
    Locked(DeviceId),
    /// A device was unlocked.
    Unlocked(DeviceId),
}

/// A file on a device, as the device lists it. Nothing here is read from the file's bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceFile {
    /// The file's place on the device, folders joined by `/` (`DCIM/100_FUJI/DSCF0001.RAF`). It
    /// names the file in every request, and is never a file system path.
    pub path: String,
    /// The file's length in bytes.
    pub length: u64,
    /// The file's creation date, where the device gives one.
    pub created: Option<SystemTime>,
    /// The file's modification date, where the device gives one.
    pub modified: Option<SystemTime>,
    /// The picture's width and height in pixels, where the device gives them.
    pub pixel_size: Option<(u32, u32)>,
    /// The picture's EXIF orientation, 1 to 8, where the device gives one.
    pub orientation: Option<u8>,
    /// Whether the device says the file is a RAW picture.
    pub raw: bool,
    /// For a JPEG the camera wrote beside a RAW file, that RAW file's path, where the platform
    /// links the two.
    pub paired_raw: Option<String>,
}

impl DeviceFile {
    /// The file's name, the last part of its path.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// The folder the file is in, the path without its name; empty at the device's root.
    pub fn folder(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(folder, _)| folder)
    }
}

/// A device's files, and what the device can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    /// Every media file on the device, in the device's order.
    pub files: Vec<DeviceFile>,
    /// Whether the device answers [`Device::read`]. PTP makes part reads optional: without them
    /// only thumbnails and whole-file fetches work.
    pub part_reads: bool,
}

/// Why a device could not answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// The device is not connected.
    Disconnected,
    /// The device is locked.
    Locked,
    /// The device or the platform reported an error, described here for a log.
    Failed(String),
}

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceError {
    /// This platform has no backend for connected devices.
    Unsupported,
    /// The device left, locked or errored before or during the request.
    SourceUnavailable(Unavailable),
    /// The device lists no file at that path.
    NotFound,
    /// The file has no thumbnail.
    NoThumbnail,
    /// The device does not answer part reads ([`Listing::part_reads`]).
    PartReadsUnsupported,
    /// More than [`MAX_READ`] bytes were asked for in one read.
    RangeTooLong,
    /// The request was cancelled.
    Cancelled,
    /// A fetch's destination already exists. Nothing is ever replaced.
    DestinationExists,
    /// A fetch could not write its destination.
    Io {
        /// The file system error's kind.
        kind: io::ErrorKind,
        /// Its description, for a log.
        message: String,
    },
}

impl DeviceError {
    /// Whether the device itself was the reason: it left, locked or errored.
    pub fn is_source_unavailable(&self) -> bool {
        matches!(self, Self::SourceUnavailable(_))
    }

    /// The error a reader over a device file reported, if `error` carries one
    /// ([`DeviceReader`]).
    pub fn of(error: &io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }

    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self::SourceUnavailable(Unavailable::Failed(message.into()))
    }
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("connected devices are not supported here"),
            Self::SourceUnavailable(Unavailable::Disconnected) => {
                f.write_str("the device is not connected")
            }
            Self::SourceUnavailable(Unavailable::Locked) => f.write_str("the device is locked"),
            Self::SourceUnavailable(Unavailable::Failed(message)) => {
                write!(f, "the device failed: {message}")
            }
            Self::NotFound => f.write_str("the device has no such file"),
            Self::NoThumbnail => f.write_str("the file has no thumbnail"),
            Self::PartReadsUnsupported => f.write_str("the device does not read parts of files"),
            Self::RangeTooLong => write!(f, "a read is at most {MAX_READ} bytes"),
            Self::Cancelled => f.write_str("the request was cancelled"),
            Self::DestinationExists => f.write_str("the destination already exists"),
            Self::Io { message, .. } => {
                write!(f, "the destination could not be written: {message}")
            }
        }
    }
}

impl std::error::Error for DeviceError {}

impl From<DeviceError> for io::Error {
    fn from(error: DeviceError) -> Self {
        let kind = match &error {
            DeviceError::Unsupported | DeviceError::PartReadsUnsupported => {
                io::ErrorKind::Unsupported
            }
            DeviceError::SourceUnavailable(_) => io::ErrorKind::NotConnected,
            DeviceError::NotFound | DeviceError::NoThumbnail => io::ErrorKind::NotFound,
            DeviceError::RangeTooLong => io::ErrorKind::InvalidInput,
            DeviceError::Cancelled => io::ErrorKind::Interrupted,
            DeviceError::DestinationExists => io::ErrorKind::AlreadyExists,
            DeviceError::Io { kind, .. } => *kind,
        };
        // `Interrupted` would make `Read::read_exact` retry a cancelled read for ever.
        let kind = if kind == io::ErrorKind::Interrupted {
            io::ErrorKind::Other
        } else {
            kind
        };
        io::Error::new(kind, error)
    }
}

/// The connected devices, and the way to each one's files. Implemented over ImageCaptureCore
/// ([`platform`]) and over a script ([`ScriptedDevices::port`]).
pub trait DevicePort: Send + Sync {
    /// Whether this platform has a backend. Where it has none, there are never any devices and
    /// every request fails [`DeviceError::Unsupported`].
    fn supported(&self) -> bool;

    /// The devices connected now, from what the platform last reported. It waits on nothing.
    fn devices(&self) -> Vec<DeviceInfo>;

    /// Send every later [`DeviceEvent`] into `events`, never waiting on it. The subscription
    /// ends when the receiver is dropped.
    fn subscribe(&self, events: SyncSender<DeviceEvent>);

    /// The device's request queue, starting its thread if none is running. It waits on nothing
    /// and never fails: requests to a device that is not connected fail
    /// [`DeviceError::SourceUnavailable`], and work again once it is.
    fn open(&self, device: &DeviceId) -> Device;
}

/// The platform's connected devices: ImageCaptureCore on macOS, and a port that reports devices
/// as unsupported elsewhere. One per process: every call answers the same port, and browsing
/// starts with the first.
pub fn platform() -> Arc<dyn DevicePort> {
    static PORT: OnceLock<Arc<service::Service>> = OnceLock::new();
    PORT.get_or_init(|| {
        #[cfg(target_os = "macos")]
        let backend = macos::backend();
        #[cfg(not(target_os = "macos"))]
        let backend = Arc::new(unsupported::Unsupported);
        service::Service::new(backend)
    })
    .clone()
}

/// Run `work` on another thread while this one, which must be the process's main thread, runs
/// the main run loop the macOS backend's callbacks arrive on; and return what `work` returned.
/// For a command-line tool: a desktop application already runs that loop and never calls this.
/// Elsewhere it only calls `work`.
pub fn with_main_loop<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    #[cfg(target_os = "macos")]
    return macos::with_main_loop(work);
    #[cfg(not(target_os = "macos"))]
    work()
}
