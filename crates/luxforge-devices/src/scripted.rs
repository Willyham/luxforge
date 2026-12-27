//! The scripted device: the port over devices held in memory, which a test connects, locks and
//! disconnects as it likes. It is the seam every caller of the port is tested through, on every
//! platform and without hardware, so it is part of the crate's public API rather than of its
//! tests. It runs behind the same per-device threads and shared rules as the platform's backend.
#![forbid(unsafe_code)]
use crate::{
    DeviceError, DeviceEvent, DeviceFile, DeviceId, DeviceInfo, DeviceKind, DevicePort, Listing,
    Unavailable,
    service::{Backend, FileFacts, Service, Session},
    unsupported::Unsupported,
};
use std::{
    fs,
    io::Write,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{SyncSender, TrySendError},
    },
    time::SystemTime,
};

/// How many bytes a scripted device without part reads writes at a time while handing a file
/// over, between looks at its cancellation.
const DOWNLOAD_STEP: usize = 64 * 1024;

/// A file on a scripted device: what the listing says of it, its bytes and its thumbnail.
#[derive(Clone, Debug)]
pub struct ScriptedFile {
    file: DeviceFile,
    bytes: Arc<[u8]>,
    thumbnail: Option<Arc<[u8]>>,
}

impl ScriptedFile {
    /// A file at `path` (`DCIM/100_FUJI/DSCF0001.RAF`) holding `bytes`, with no dates, pixel
    /// size, orientation or thumbnail, and not RAW.
    pub fn new(path: &str, bytes: impl Into<Vec<u8>>) -> Self {
        let bytes: Arc<[u8]> = bytes.into().into();
        Self {
            file: DeviceFile {
                path: path.to_owned(),
                length: bytes.len() as u64,
                created: None,
                modified: None,
                pixel_size: None,
                orientation: None,
                raw: false,
                paired_raw: None,
            },
            bytes,
            thumbnail: None,
        }
    }

    /// The device says the file is RAW.
    pub fn raw(mut self) -> Self {
        self.file.raw = true;
        self
    }

    /// The device links this JPEG to the RAW file at `path`.
    pub fn paired_raw(mut self, path: &str) -> Self {
        self.file.paired_raw = Some(path.to_owned());
        self
    }

    /// The file's creation date.
    pub fn created(mut self, date: SystemTime) -> Self {
        self.file.created = Some(date);
        self
    }

    /// The file's modification date.
    pub fn modified(mut self, date: SystemTime) -> Self {
        self.file.modified = Some(date);
        self
    }

    /// The picture's size in pixels.
    pub fn pixel_size(mut self, width: u32, height: u32) -> Self {
        self.file.pixel_size = Some((width, height));
        self
    }

    /// The picture's EXIF orientation.
    pub fn orientation(mut self, orientation: u8) -> Self {
        self.file.orientation = Some(orientation);
        self
    }

    /// The file's thumbnail, as encoded bytes.
    pub fn thumbnail(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.thumbnail = Some(bytes.into().into());
        self
    }

    /// What the listing says of the file.
    pub fn listed(&self) -> &DeviceFile {
        &self.file
    }
}

/// A scripted device, to [`ScriptedDevices::connect`].
#[derive(Clone, Debug)]
pub struct ScriptedDevice {
    info: DeviceInfo,
    part_reads: bool,
    files: Vec<ScriptedFile>,
}

impl ScriptedDevice {
    fn new(name: &str, kind: DeviceKind) -> Self {
        Self {
            info: DeviceInfo {
                id: DeviceId::new(format!("scripted:{name}")),
                name: name.to_owned(),
                kind,
                locked: false,
            },
            part_reads: true,
            files: Vec::new(),
        }
    }

    /// An unlocked camera with part reads and no files, whose identifier is `scripted:<name>`.
    pub fn camera(name: &str) -> Self {
        Self::new(name, DeviceKind::Camera)
    }

    /// An unlocked phone with part reads and no files, whose identifier is `scripted:<name>`.
    pub fn phone(name: &str) -> Self {
        Self::new(name, DeviceKind::Phone)
    }

    /// The device's persistent identifier.
    pub fn id(mut self, id: &str) -> Self {
        self.info.id = DeviceId::new(id);
        self
    }

    /// The device is locked when it connects.
    pub fn locked(mut self) -> Self {
        self.info.locked = true;
        self
    }

    /// The device does not answer part reads.
    pub fn without_part_reads(mut self) -> Self {
        self.part_reads = false;
        self
    }

    /// A file on the device, after those already added.
    pub fn file(mut self, file: ScriptedFile) -> Self {
        self.files.push(file);
        self
    }
}

/// A request that reached a scripted device. These four are all a device can be asked: none of
/// them changes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptedRequest {
    /// The file list.
    List,
    /// A range of a file.
    Read {
        /// The file.
        path: String,
        /// Where the range starts.
        offset: u64,
        /// How many bytes.
        length: usize,
    },
    /// A file's thumbnail.
    Thumbnail {
        /// The file.
        path: String,
    },
    /// A whole file handed over by a device without part reads.
    Download {
        /// The file.
        path: String,
    },
}

/// A fault waiting for a read to reach a byte.
struct Fault {
    device: DeviceId,
    path: String,
    byte: u64,
    /// Whether the device leaves, or stays and reports an error.
    disconnect: bool,
}

type Hook = Arc<dyn Fn(&DeviceId, &ScriptedRequest) + Send + Sync>;

#[derive(Default)]
struct State {
    devices: Vec<ScriptedDevice>,
    subscribers: Vec<SyncSender<DeviceEvent>>,
    requests: Vec<(DeviceId, ScriptedRequest)>,
    faults: Vec<Fault>,
    hook: Option<Hook>,
}

impl State {
    /// Tell every subscriber, never waiting on one, and forget those that went away.
    fn emit(&mut self, event: DeviceEvent) {
        self.subscribers.retain(|subscriber| {
            !matches!(
                subscriber.try_send(event.clone()),
                Err(TrySendError::Disconnected(_))
            )
        });
    }

    fn remove(&mut self, device: &DeviceId) {
        let before = self.devices.len();
        self.devices
            .retain(|connected| connected.info.id != *device);
        if self.devices.len() != before {
            self.emit(DeviceEvent::Disconnected(device.clone()));
        }
    }

    /// The device, if it is connected and unlocked.
    fn ready(&self, device: &DeviceId) -> Result<&ScriptedDevice, DeviceError> {
        let device = self
            .devices
            .iter()
            .find(|connected| connected.info.id == *device)
            .ok_or(DeviceError::SourceUnavailable(Unavailable::Disconnected))?;
        if device.info.locked {
            return Err(DeviceError::SourceUnavailable(Unavailable::Locked));
        }
        Ok(device)
    }

    fn file(
        &self,
        device: &DeviceId,
        path: &str,
    ) -> Result<(&ScriptedDevice, &ScriptedFile), DeviceError> {
        let device = self.ready(device)?;
        let file = device
            .files
            .iter()
            .find(|file| file.file.path == path)
            .ok_or(DeviceError::NotFound)?;
        Ok((device, file))
    }

    /// Take the fault a read of `path` over `offset..end` trips, if any, and apply it.
    fn trip(
        &mut self,
        device: &DeviceId,
        path: &str,
        offset: u64,
        end: u64,
    ) -> Result<(), DeviceError> {
        let Some(index) = self.faults.iter().position(|fault| {
            fault.device == *device && fault.path == path && (offset..end).contains(&fault.byte)
        }) else {
            return Ok(());
        };
        let fault = self.faults.remove(index);
        if fault.disconnect {
            self.remove(device);
            Err(DeviceError::SourceUnavailable(Unavailable::Disconnected))
        } else {
            Err(DeviceError::failed("a scripted error"))
        }
    }
}

#[derive(Default)]
struct Script {
    state: Mutex<State>,
}

impl Script {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Scripted devices and the port over them. Clones share the script.
///
/// A test connects devices, takes [`ScriptedDevices::port`] to the code it tests, and then
/// locks, unlocks, disconnects and reconnects them, each of which sends the port's notification.
/// To order its steps it installs [`ScriptedDevices::before_each`], a closure the device's thread
/// calls before it answers each request, and holds requests there at a gate of its own; nothing
/// here sleeps. [`ScriptedDevices::requests`] is everything the devices were asked.
#[derive(Clone)]
pub struct ScriptedDevices {
    script: Arc<Script>,
    port: Arc<Service>,
}

impl Default for ScriptedDevices {
    fn default() -> Self {
        Self::new()
    }
}

impl ScriptedDevices {
    /// No devices connected, on a port that supports them.
    pub fn new() -> Self {
        let script = Arc::new(Script::default());
        let port = Service::new(Arc::new(Scripted {
            script: script.clone(),
        }));
        Self { script, port }
    }

    /// A port as a platform without a backend gives one: unsupported, with no devices ever.
    pub fn unsupported() -> Arc<dyn DevicePort> {
        Service::new(Arc::new(Unsupported))
    }

    /// The port over these devices.
    pub fn port(&self) -> Arc<dyn DevicePort> {
        self.port.clone()
    }

    /// Connect `device`, replacing a connected one with the same identifier, and answer its
    /// identifier.
    pub fn connect(&self, device: ScriptedDevice) -> DeviceId {
        let mut state = self.script.lock();
        let info = device.info.clone();
        state
            .devices
            .retain(|connected| connected.info.id != info.id);
        state.devices.push(device);
        state.emit(DeviceEvent::Connected(info.clone()));
        info.id
    }

    /// Disconnect the device. Requests to it fail from now on, a running one included.
    pub fn disconnect(&self, device: &DeviceId) {
        self.script.lock().remove(device);
    }

    fn set_locked(&self, device: &DeviceId, locked: bool) {
        let mut state = self.script.lock();
        let Some(connected) = state
            .devices
            .iter_mut()
            .find(|connected| connected.info.id == *device)
        else {
            return;
        };
        if connected.info.locked == locked {
            return;
        }
        connected.info.locked = locked;
        state.emit(if locked {
            DeviceEvent::Locked(device.clone())
        } else {
            DeviceEvent::Unlocked(device.clone())
        });
    }

    /// Lock the device. Requests to it fail until it is unlocked, a running one included.
    pub fn lock(&self, device: &DeviceId) {
        self.set_locked(device, true);
    }

    /// Unlock the device.
    pub fn unlock(&self, device: &DeviceId) {
        self.set_locked(device, false);
    }

    fn fault(&self, device: &DeviceId, path: &str, byte: u64, disconnect: bool) {
        self.script.lock().faults.push(Fault {
            device: device.clone(),
            path: path.to_owned(),
            byte,
            disconnect,
        });
    }

    /// Disconnect the device when a read or hand-over of the file at `path` reaches `byte`: the
    /// request fails, and a hand-over has by then written the bytes before it. Once.
    pub fn disconnect_at(&self, device: &DeviceId, path: &str, byte: u64) {
        self.fault(device, path, byte, true);
    }

    /// Have the device report an error, and stay connected, when a read or hand-over of the file
    /// at `path` reaches `byte`. Once.
    pub fn fail_at(&self, device: &DeviceId, path: &str, byte: u64) {
        self.fault(device, path, byte, false);
    }

    /// Call `hook` on the device's thread before each request is answered, after it is
    /// recorded. A test holds a request there (at a `luxforge_testbase::Gate`) to act while the
    /// device is busy with it. It replaces any earlier hook.
    pub fn before_each(&self, hook: impl Fn(&DeviceId, &ScriptedRequest) + Send + Sync + 'static) {
        self.script.lock().hook = Some(Arc::new(hook));
    }

    /// Every request the devices have received, in order.
    pub fn requests(&self) -> Vec<(DeviceId, ScriptedRequest)> {
        self.script.lock().requests.clone()
    }

    /// Forget the requests received so far.
    pub fn clear_requests(&self) {
        self.script.lock().requests.clear();
    }
}

struct Scripted {
    script: Arc<Script>,
}

impl Backend for Scripted {
    fn supported(&self) -> bool {
        true
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        let state = self.script.lock();
        state
            .devices
            .iter()
            .map(|device| device.info.clone())
            .collect()
    }

    fn subscribe(&self, events: SyncSender<DeviceEvent>) {
        self.script.lock().subscribers.push(events);
    }

    fn session(&self, device: &DeviceId) -> Box<dyn Session> {
        Box::new(ScriptedSession {
            script: self.script.clone(),
            device: device.clone(),
        })
    }
}

struct ScriptedSession {
    script: Arc<Script>,
    device: DeviceId,
}

impl ScriptedSession {
    /// Record a request that reached the device, and let the test hold it.
    fn arrive(&self, request: ScriptedRequest) {
        let hook = {
            let mut state = self.script.lock();
            state.requests.push((self.device.clone(), request.clone()));
            state.hook.clone()
        };
        if let Some(hook) = hook {
            hook(&self.device, &request);
        }
    }
}

impl Session for ScriptedSession {
    fn list(&mut self) -> Result<Listing, DeviceError> {
        self.arrive(ScriptedRequest::List);
        let state = self.script.lock();
        let device = state.ready(&self.device)?;
        Ok(Listing {
            files: device.files.iter().map(|file| file.file.clone()).collect(),
            part_reads: device.part_reads,
        })
    }

    fn facts(&mut self, path: &str) -> Result<FileFacts, DeviceError> {
        let state = self.script.lock();
        let (device, file) = state.file(&self.device, path)?;
        Ok(FileFacts {
            length: file.file.length,
            part_reads: device.part_reads,
        })
    }

    fn read(&mut self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>, DeviceError> {
        self.arrive(ScriptedRequest::Read {
            path: path.to_owned(),
            offset,
            length,
        });
        let mut state = self.script.lock();
        let (device, file) = state.file(&self.device, path)?;
        if !device.part_reads {
            return Err(DeviceError::PartReadsUnsupported);
        }
        let start =
            usize::try_from(offset).map_or(file.bytes.len(), |start| start.min(file.bytes.len()));
        let end = start.saturating_add(length).min(file.bytes.len());
        let bytes = file.bytes[start..end].to_vec();
        state.trip(&self.device, path, start as u64, end as u64)?;
        Ok(bytes)
    }

    fn thumbnail(&mut self, path: &str) -> Result<Vec<u8>, DeviceError> {
        self.arrive(ScriptedRequest::Thumbnail {
            path: path.to_owned(),
        });
        let state = self.script.lock();
        let (_, file) = state.file(&self.device, path)?;
        file.thumbnail
            .as_ref()
            .map(|thumbnail| thumbnail.to_vec())
            .ok_or(DeviceError::NoThumbnail)
    }

    fn download(
        &mut self,
        path: &str,
        to: &Path,
        progress: &mut dyn FnMut(u64, u64),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), DeviceError> {
        self.arrive(ScriptedRequest::Download {
            path: path.to_owned(),
        });
        let bytes = self.script.lock().file(&self.device, path)?.1.bytes.clone();
        let failed = |error: std::io::Error| DeviceError::Io {
            kind: error.kind(),
            message: error.to_string(),
        };
        let mut file = fs::File::create(to).map_err(failed)?;
        let mut written = 0;
        for step in bytes.chunks(DOWNLOAD_STEP) {
            let end = written + step.len();
            // The device's state each step: it may have left or locked since the last.
            let fault = {
                let state = self.script.lock();
                state.file(&self.device, path)?;
                state
                    .faults
                    .iter()
                    .find(|fault| {
                        fault.device == self.device
                            && fault.path == path
                            && (written..end).contains(&(fault.byte as usize))
                    })
                    .map(|fault| fault.byte as usize)
            };
            if let Some(byte) = fault {
                file.write_all(&bytes[written..byte]).map_err(failed)?;
                let mut state = self.script.lock();
                return state.trip(&self.device, path, written as u64, end as u64);
            }
            file.write_all(step).map_err(failed)?;
            written = end;
            progress(written as u64, bytes.len() as u64);
            if cancelled() {
                return Err(DeviceError::Cancelled);
            }
        }
        file.flush().map_err(failed)
    }
}
