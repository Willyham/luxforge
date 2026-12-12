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
//!   (and, later, for preview extraction) through the port's ranged reads: at most
//!   [`luxforge_devices::MAX_READ`] a call, at the priority it was made with, waiting on the
//!   device's answer on the calling thread (an index header worker, never the owner or UI thread),
//!   and giving up when its cancel says so. A device that left, locked or failed while it was being
//!   read answers an error whose [`DeviceFileReader::failure`] says so, so the caller reports
//!   `source-unavailable` rather than an unreadable file.
use crate::export::metadata::header::PositionalRead;
use luxforge_devices::{Device, DeviceError, DeviceEvent, DevicePort, MAX_READ, Priority};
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

/// A connected device's file read at positions through the port's ranged reads: what the header
/// reader and preview extraction read a device's file through, as they read a file on disk.
pub struct DeviceFileReader {
    device: Device,
    path: String,
    priority: Priority,
    cancelled: Box<dyn Fn() -> bool + Send>,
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
            failure: None,
        }
    }

    /// Why the last read failed, as the device said: [`DeviceError::Unavailable`] or
    /// [`DeviceError::Locked`] when the device left or locked, which is the device's state and not
    /// the file's.
    pub fn failure(&self) -> Option<&DeviceError> {
        self.failure.as_ref()
    }

    /// One read of at most [`MAX_READ`] bytes at `at`, waiting for the device's answer.
    fn read_range(&mut self, at: u64, length: u64) -> Result<Vec<u8>, DeviceError> {
        let pending = self.device.read(&self.path, at, length, self.priority)?;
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
