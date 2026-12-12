//! Connected cameras and phones as a source of the catalog (`docs/design/connected-cameras.md`):
//! how a host hands the core its device port, and how a device's file is read at positions.
//!
//! - **The port is the host's.** On macOS the platform's device calls run on the main dispatch
//!   queue, which only the desktop's event loop serves, so only the desktop starts the platform's
//!   port ([`DevicePortStarter::platform`]) and hands it to the owner through
//!   [`crate::HostConfig::devices`]. Every other host (`luxforge-json`, tests) starts none unless it
//!   gives a starter of its own, as a test gives the scripted port. The owner calls the starter
//!   once, as it starts, and only while the `sources.devices` flag is on: with it off, nothing
//!   starts a port, a device thread or the thread that forwards the port's events.
//! - **Reading.** [`DeviceFileReader`] reads a device's file at positions for the header reader
//!   (and, through [`DeviceRanges`]' windows, for preview extraction) through the port's ranged
//!   reads: at most
//!   [`luxforge_devices::MAX_READ`] a call, at the priority it was made with, waiting on the
//!   device's answer on the calling thread (an index header worker, never the owner or UI thread),
//!   and giving up when its cancel says so. A device that left, locked or failed while it was being
//!   read answers an error whose [`DeviceFileReader::failure`] says so, so the caller reports
//!   `source-unavailable` rather than an unreadable file.
use crate::export::metadata::header::PositionalRead;
use luxforge_devices::{Device, DeviceError, DeviceEvent, DevicePort, MAX_READ, Pending, Priority};
use std::{
    io,
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender},
    },
    time::Duration,
};

/// What starts a host's device port: given the bounded channel the port's events are to go to, the
/// port. Called once, on the owner's thread as it starts, only while `sources.devices` is on.
#[derive(Clone)]
pub struct DevicePortStarter(
    Arc<dyn Fn(SyncSender<DeviceEvent>) -> Arc<dyn DevicePort> + Send + Sync>,
);

impl DevicePortStarter {
    pub fn new(
        start: impl Fn(SyncSender<DeviceEvent>) -> Arc<dyn DevicePort> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(start))
    }

    /// The platform's devices ([`luxforge_devices::Devices`]): ImageCaptureCore on macOS, none
    /// elsewhere. Only for a host whose main thread serves the main dispatch queue, as the
    /// desktop's event loop does.
    pub fn platform() -> Self {
        Self::new(|events| Arc::new(luxforge_devices::Devices::start(events)))
    }

    pub(crate) fn start(&self, events: SyncSender<DeviceEvent>) -> Arc<dyn DevicePort> {
        (self.0)(events)
    }
}

impl std::fmt::Debug for DevicePortStarter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DevicePortStarter")
    }
}

/// Forward the port's events from `events` to `post`, on one thread named `device-forward`, until
/// the port drops its sender as it stops. The owner's only device thread: it never calls a device.
pub(crate) fn forward(
    events: Receiver<DeviceEvent>,
    post: impl Fn(DeviceEvent) + Send + 'static,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("device-forward".into())
        .spawn(move || {
            while let Ok(event) = events.recv() {
                post(event);
            }
        })
        .map(drop)
}

/// Whether this platform has a device backend, as `device.list` answers it while no port runs.
pub(crate) const PLATFORM_SUPPORTED: bool = cfg!(target_os = "macos");

/// How often a reader waiting on a device looks at its cancel.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// The first pause before a request the device's full queue refused (`Busy`) is made again; each
/// later pause doubles, up to [`BUSY_PAUSE_MAX`].
const BUSY_PAUSE_FIRST: Duration = Duration::from_millis(5);
const BUSY_PAUSE_MAX: Duration = Duration::from_millis(200);
/// How long a reader keeps asking a busy device before it gives up with `Busy`.
const BUSY_GIVE_UP: Duration = Duration::from_secs(30);

/// A pause a reader takes, cancellably, before asking a busy device again: it answers whether the
/// work was cancelled meanwhile.
type Pause = Box<dyn Fn(Duration) -> bool + Send>;

/// A connected device's file read at positions through the port's ranged reads: what the header
/// reader and preview extraction read a device's file through, as they read a file on disk.
pub struct DeviceFileReader {
    device: Device,
    path: String,
    priority: Priority,
    cancelled: Box<dyn Fn() -> bool + Send>,
    pause: Option<Pause>,
    /// How long a full queue is asked again before the read gives up with `Busy`.
    give_up: Duration,
    failure: Option<DeviceError>,
}

impl DeviceFileReader {
    /// The file at `path` on `device`, read at `priority`; `cancelled` is asked while a read waits,
    /// and a read it answers `true` for is withdrawn.
    pub fn new(
        device: Device,
        path: impl Into<String>,
        priority: Priority,
        cancelled: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        Self {
            device,
            path: path.into(),
            priority,
            cancelled: Box::new(cancelled),
            pause: None,
            give_up: BUSY_GIVE_UP,
            failure: None,
        }
    }

    /// Ask a device whose queue is full again after `pause` (which waits cancellably and answers
    /// whether the work was cancelled meanwhile), doubling from 5 ms to 200 ms between tries for
    /// at most 30 s, rather than failing at once with [`DeviceError::Busy`]. A reader without one
    /// fails at once.
    pub fn pausing_when_busy(mut self, pause: impl Fn(Duration) -> bool + Send + 'static) -> Self {
        self.pause = Some(Box::new(pause));
        self
    }

    /// Give up asking a busy device after `give_up` rather than 30 s: a test's seam.
    #[cfg(test)]
    pub(crate) fn busy_for_at_most(mut self, give_up: Duration) -> Self {
        self.give_up = give_up;
        self
    }

    /// Why the last read failed, as the device said: [`DeviceError::Unavailable`] or
    /// [`DeviceError::Locked`] when the device left or locked, which is the device's state and not
    /// the file's.
    pub fn failure(&self) -> Option<&DeviceError> {
        self.failure.as_ref()
    }

    /// Ask the device for one range: a full queue is asked again after a pause when the reader has
    /// one. Nothing is asked once the reader's cancel says so, so a read of several ranges stops
    /// between them.
    fn request(&self, at: u64, length: u64) -> Result<Pending<Vec<u8>>, DeviceError> {
        let mut pause = BUSY_PAUSE_FIRST;
        let mut waited = Duration::ZERO;
        loop {
            if (self.cancelled)() {
                return Err(DeviceError::Cancelled);
            }
            match self.device.read(&self.path, at, length, self.priority) {
                Err(DeviceError::Busy) if waited < self.give_up => {
                    let Some(wait) = &self.pause else {
                        return Err(DeviceError::Busy);
                    };
                    if wait(pause) {
                        return Err(DeviceError::Cancelled);
                    }
                    waited += pause;
                    pause = (pause * 2).min(BUSY_PAUSE_MAX);
                }
                answer => return answer,
            }
        }
    }

    /// One read of at most [`MAX_READ`] bytes at `at`, waiting for the device's answer.
    fn read_range(&mut self, at: u64, length: u64) -> Result<Vec<u8>, DeviceError> {
        let pending = self.request(at, length)?;
        loop {
            if let Some(answer) = pending.wait_timeout(CANCEL_POLL) {
                return answer;
            }
            if (self.cancelled)() {
                pending.cancel();
                return Err(DeviceError::Cancelled);
            }
        }
    }
}

impl PositionalRead for DeviceFileReader {
    fn read_exact_at(&mut self, at: u64, out: &mut [u8]) -> io::Result<()> {
        let mut filled = 0;
        while filled < out.len() {
            let want = (out.len() - filled).min(MAX_READ as usize);
            let bytes = match self.read_range(at + filled as u64, want as u64) {
                Ok(bytes) => bytes,
                Err(error) => {
                    let kind = match error {
                        DeviceError::OutOfRange => io::ErrorKind::UnexpectedEof,
                        DeviceError::NotFound => io::ErrorKind::NotFound,
                        DeviceError::Cancelled => io::ErrorKind::Interrupted,
                        _ => io::ErrorKind::Other,
                    };
                    let message = error.to_string();
                    self.failure = Some(error);
                    return Err(io::Error::new(kind, message));
                }
            };
            if bytes.is_empty() || bytes.len() > want {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the device's file ended before the range",
                ));
            }
            out[filled..filled + bytes.len()].copy_from_slice(&bytes);
            filled += bytes.len();
        }
        Ok(())
    }
}

/// The bytes one window of [`DeviceRanges`] holds: small reads at nearby positions (a RAW's
/// listing reads 17 to 205 KB a file, in LibRaw's 16 KiB blocks) are one ranged read, since each
/// round trip to a camera costs 5 to 50 ms.
pub const DEVICE_WINDOW: u64 = 256 * 1024;
/// Where a window starts: the read's position rounded down to this, so a read just before the
/// last one is in the window too.
const WINDOW_ALIGN: u64 = 64 * 1024;
/// The windows one [`DeviceRanges`] keeps, the least recently read replaced first: at most 1 MiB.
const WINDOWS: usize = 4;

/// A connected device's file read at positions in windows: what preview extraction reads a
/// device's file through, as `luxforge-raw`'s [`RandomAccess`](luxforge_raw::RandomAccess) and
/// as a [`PositionalRead`], so the extraction and its parsers never know a device is there.
///
/// A read shorter than [`DEVICE_WINDOW`] is answered from one of the [`WINDOWS`] windows it keeps,
/// each one ranged read of the device at most [`DEVICE_WINDOW`] long, aligned down to 64 KiB; a
/// longer read goes straight into the caller's buffer in ranges of at most
/// [`luxforge_devices::MAX_READ`]. Its memory is the windows', at most 1 MiB, whatever the file's
/// size. A read waits on the device on the calling thread (a preview worker, never the owner or
/// UI thread), checks its cancel between ranges, and a device that left, locked or failed fails it
/// with [`Self::failure`] saying so.
pub struct DeviceRanges {
    reader: std::cell::RefCell<DeviceFileReader>,
    windows: std::cell::RefCell<Vec<(u64, Vec<u8>)>>,
    len: u64,
    failed: Arc<std::sync::atomic::AtomicBool>,
}

impl DeviceRanges {
    /// The file read through `reader`, `len` bytes long as the device's listing says.
    pub fn new(reader: DeviceFileReader, len: u64) -> Self {
        Self {
            reader: std::cell::RefCell::new(reader),
            windows: std::cell::RefCell::new(Vec::with_capacity(WINDOWS)),
            len,
            failed: Arc::default(),
        }
    }

    /// Set once a read of the device fails, whatever the parser reading through it then makes of
    /// the failure: what tells a file its device could not read from a file that is corrupt.
    pub fn failed(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.failed)
    }

    /// Read through the device, recording a failure.
    fn device_read(&self, at: u64, out: &mut [u8]) -> io::Result<()> {
        self.reader
            .borrow_mut()
            .read_exact_at(at, out)
            .inspect_err(|_| {
                self.failed
                    .store(true, std::sync::atomic::Ordering::Release);
            })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Why the last read failed, as the device said ([`DeviceFileReader::failure`]).
    pub fn failure(&self) -> Option<DeviceError> {
        self.reader.borrow().failure().cloned()
    }

    /// Up to `out.len()` bytes at `at`; 0 only at the end.
    fn read_at(&self, at: u64, out: &mut [u8]) -> io::Result<usize> {
        if at >= self.len || out.is_empty() {
            return Ok(0);
        }
        let wanted = (out.len() as u64).min(self.len - at) as usize;
        let out = &mut out[..wanted];
        if wanted as u64 >= DEVICE_WINDOW {
            self.device_read(at, out)?;
            return Ok(wanted);
        }
        let mut filled = 0;
        while filled < wanted {
            let position = at + filled as u64;
            filled += self.read_window(position, &mut out[filled..])?;
        }
        Ok(wanted)
    }

    /// Copy what a window holds at `at` into `out`, reading the window first when none holds it;
    /// answers how many bytes it copied, at least one.
    fn read_window(&self, at: u64, out: &mut [u8]) -> io::Result<usize> {
        let mut windows = self.windows.borrow_mut();
        let held = windows
            .iter()
            .position(|(start, bytes)| (*start..*start + bytes.len() as u64).contains(&at));
        let index = match held {
            Some(index) => index,
            None => {
                let start = at - at % WINDOW_ALIGN;
                let length = DEVICE_WINDOW.min(self.len - start);
                let mut bytes = vec![0; length as usize];
                self.device_read(start, &mut bytes)?;
                if windows.len() == WINDOWS {
                    windows.remove(0);
                }
                windows.push((start, bytes));
                windows.len() - 1
            }
        };
        // The most recently read last, so the first is replaced first.
        let window = windows.remove(index);
        let from = (at - window.0) as usize;
        let count = out.len().min(window.1.len() - from);
        out[..count].copy_from_slice(&window.1[from..from + count]);
        windows.push(window);
        Ok(count)
    }
}

impl luxforge_raw::RandomAccess for DeviceRanges {
    fn size(&self) -> io::Result<u64> {
        Ok(self.len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        DeviceRanges::read_at(self, offset, buf)
    }
}

impl PositionalRead for DeviceRanges {
    fn read_exact_at(&mut self, at: u64, out: &mut [u8]) -> io::Result<()> {
        if at
            .checked_add(out.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the device's file ended before the range",
            ));
        }
        let mut filled = 0;
        while filled < out.len() {
            match DeviceRanges::read_at(self, at + filled as u64, &mut out[filled..])? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                read => filled += read,
            }
        }
        Ok(())
    }
}

/// Whether the device's error is the device's state (it left, locked, or its session failed),
/// which a lane reports as `source-unavailable` and takes from the port's notification, rather than
/// the file's.
pub(crate) fn device_gone(error: &DeviceError) -> bool {
    matches!(
        error,
        DeviceError::Unavailable | DeviceError::Locked | DeviceError::Unsupported
    )
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod reader_tests {
    use super::*;
    use luxforge_devices::scripted::{
        ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest,
    };
    use std::sync::mpsc::sync_channel;

    /// A read past one range is split into ranges of at most `MAX_READ`, answers exactly, and a
    /// device gone mid-read says so.
    #[test]
    fn device_source_a_reader_reads_in_bounded_ranges_and_reports_a_device_gone() {
        let (events, _events) = sync_channel(64);
        let port = ScriptedDevices::new(events);
        let len = MAX_READ as usize + 1000;
        let bytes: Vec<u8> = (0..len).map(|at| (at % 251) as u8).collect();
        let id = port.connect(
            ScriptedDevice::camera("X100VI")
                .file(ScriptedFile::new("DCIM/a.jpg", bytes.clone()))
                .disconnect_at("DCIM/b.jpg", 10)
                .file(ScriptedFile::new("DCIM/b.jpg", vec![1; 100])),
        );
        let device = port.device(id).unwrap();
        let mut reader =
            DeviceFileReader::new(device.clone(), "DCIM/a.jpg", Priority::Background, || false);
        let mut out = vec![0; len - 10];
        reader.read_exact_at(5, &mut out).unwrap();
        assert_eq!(out, bytes[5..len - 5]);
        let reads: Vec<u64> = port
            .requests(id)
            .into_iter()
            .filter_map(|request| match request {
                ScriptedRequest::Read { length, .. } => Some(length),
                _ => None,
            })
            .collect();
        assert_eq!(reads, [MAX_READ, len as u64 - 10 - MAX_READ]);
        let mut past = [0; 8];
        assert_eq!(
            reader
                .read_exact_at(len as u64 - 4, &mut past)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );

        let mut gone = DeviceFileReader::new(device, "DCIM/b.jpg", Priority::Background, || false);
        assert!(gone.read_exact_at(0, &mut [0; 64]).is_err());
        assert!(
            gone.failure().is_some_and(device_gone),
            "{:?}",
            gone.failure()
        );
    }
}
