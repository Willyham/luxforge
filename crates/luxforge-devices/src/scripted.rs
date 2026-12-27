//! A scripted in-memory device behind the same port, for tests: the unit tier drives the index,
//! preview and develop lanes with it instead of hardware.
//!
//! ```
//! use luxforge_devices::{
//!     DevicePort, Priority,
//!     scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile},
//! };
//! use std::sync::mpsc::sync_channel;
//!
//! let (events, _receiver) = sync_channel(16);
//! let port = ScriptedDevices::new(events);
//! let id = port.connect(
//!     ScriptedDevice::camera("X100VI")
//!         .file(ScriptedFile::new("DCIM/100_FUJI/DSCF0001.RAF", vec![7; 1000])),
//! );
//! let device = port.device(id).unwrap();
//! let head = device.read("DCIM/100_FUJI/DSCF0001.RAF", 0, 16, Priority::High).unwrap().wait();
//! assert_eq!(head.unwrap(), vec![7; 16]);
//! ```
//!
//! Everything is deterministic: a request is served when the device's thread reaches it, after
//! the device's per-call delay (none by default); [`ScriptedDevice::hold_at`] holds the thread at
//! a chosen byte (at a test's `luxforge_testbase::Gate`); and a disconnect happens at a chosen
//! byte of a read or fetch. A device made with [`ScriptedDevice::reporting`] has reported only its
//! first files, as a camera whose card is still being read: [`ScriptedDevices::report`] reports
//! more and [`ScriptedDevices::complete`] the rest. [`ScriptedDevices::requests`] lists the calls
//! the device served.
#![forbid(unsafe_code)]

use crate::{
    DeviceError, DeviceEvent, DeviceFile, DeviceId, DeviceInfo, DeviceKind, DeviceLink, DevicePort,
    DeviceStatus, Listing,
    queue::Ticket,
    registry::{Device, Registry, Session},
};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak, mpsc::SyncSender},
    time::{Duration, SystemTime},
};

/// The extensions a scripted file is RAW by, unless told otherwise.
const RAW_EXTENSIONS: &[&str] = &[
    "raf", "nef", "nrw", "dng", "arw", "cr2", "cr3", "orf", "rw2", "pef", "srw", "3fr", "iiq",
];

/// Bytes a download (a device without part reads) writes between checks for cancellation.
const DOWNLOAD_CHUNK: usize = 64 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file on a scripted device.
#[derive(Clone, Debug)]
pub struct ScriptedFile {
    path: String,
    bytes: Arc<[u8]>,
    thumbnail: Option<Arc<[u8]>>,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    size: Option<(u32, u32)>,
    orientation: Option<u8>,
    raw: bool,
    raw_pair: Option<String>,
}

impl ScriptedFile {
    /// A file at `path` on the device (`folder/name`, such as `DCIM/100_FUJI/DSCF0001.RAF`) holding
    /// `bytes`. It is RAW when its extension is a RAW format's.
    pub fn new(path: &str, bytes: impl Into<Arc<[u8]>>) -> Self {
        let raw = path
            .rsplit_once('.')
            .is_some_and(|(_, ext)| RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()));
        Self {
            path: path.trim_matches('/').to_owned(),
            bytes: bytes.into(),
            thumbnail: None,
            created: None,
            modified: None,
            size: None,
            orientation: None,
            raw,
            raw_pair: None,
        }
    }

    /// The thumbnail the device keeps for the file. Without one, a thumbnail request fails.
    pub fn thumbnail(mut self, bytes: impl Into<Arc<[u8]>>) -> Self {
        self.thumbnail = Some(bytes.into());
        self
    }

    /// The file dates the device reports.
    pub fn dates(mut self, created: SystemTime, modified: SystemTime) -> Self {
        self.created = Some(created);
        self.modified = Some(modified);
        self
    }

    /// The pixel size the device reports.
    pub fn size(mut self, width: u32, height: u32) -> Self {
        self.size = Some((width, height));
        self
    }

    /// The EXIF orientation the device reports.
    pub fn orientation(mut self, orientation: u8) -> Self {
        self.orientation = Some(orientation);
        self
    }

    /// Whether the device calls it RAW, overriding its extension.
    pub fn raw(mut self, raw: bool) -> Self {
        self.raw = raw;
        self
    }

    /// For a JPEG, the path of the RAW the device pairs it with.
    pub fn raw_pair(mut self, raw: &str) -> Self {
        self.raw_pair = Some(raw.to_owned());
        self
    }

    fn listing(&self) -> DeviceFile {
        let (folder, name) = match self.path.rsplit_once('/') {
            Some((folder, name)) => (folder.to_owned(), name.to_owned()),
            None => (String::new(), self.path.clone()),
        };
        DeviceFile {
            name,
            folder,
            length: self.bytes.len() as u64,
            created: self.created,
            modified: self.modified,
            width: self.size.map(|s| s.0),
            height: self.size.map(|s| s.1),
            orientation: self.orientation,
            raw: self.raw,
            raw_pair: self.raw_pair.clone(),
        }
    }
}

/// What the device's thread calls when it reaches a held byte; see [`ScriptedDevice::hold_at`].
type Hold = Arc<dyn Fn() + Send + Sync>;

/// A scripted camera or phone, built up and then [connected](ScriptedDevices::connect).
#[derive(Clone)]
pub struct ScriptedDevice {
    name: String,
    kind: DeviceKind,
    persistent_id: String,
    files: Vec<ScriptedFile>,
    part_reads: bool,
    locked: bool,
    reporting: Option<usize>,
    delay: Duration,
    link: Option<DeviceLink>,
    disconnect_at: Option<(String, u64)>,
    holds: Vec<(String, u64, Hold)>,
}

impl std::fmt::Debug for ScriptedDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedDevice")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("files", &self.files.len())
            .field("part_reads", &self.part_reads)
            .field("locked", &self.locked)
            .field("reporting", &self.reporting)
            .field("delay", &self.delay)
            .field("disconnect_at", &self.disconnect_at)
            .field("holds", &self.holds.len())
            .finish()
    }
}

impl ScriptedDevice {
    /// A camera named `name`, whose identity is derived from its name unless
    /// [`ScriptedDevice::persistent_id`] says otherwise.
    pub fn camera(name: &str) -> Self {
        Self::new(name, DeviceKind::Camera)
    }

    /// A phone named `name`.
    pub fn phone(name: &str) -> Self {
        Self::new(name, DeviceKind::Phone)
    }

    fn new(name: &str, kind: DeviceKind) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            persistent_id: name.to_owned(),
            files: Vec::new(),
            part_reads: true,
            locked: false,
            reporting: None,
            delay: Duration::ZERO,
            link: None,
            disconnect_at: None,
            holds: Vec::new(),
        }
    }

    /// The platform identifier its [`DeviceId`] is derived from; the same one gives the same
    /// identity on every connection.
    pub fn persistent_id(mut self, id: &str) -> Self {
        self.persistent_id = id.to_owned();
        self
    }

    pub fn file(mut self, file: ScriptedFile) -> Self {
        self.files.push(file);
        self
    }

    pub fn files(mut self, files: impl IntoIterator<Item = ScriptedFile>) -> Self {
        self.files.extend(files);
        self
    }

    /// A device that does not answer part reads: reads fail with
    /// [`DeviceError::NoPartReads`] and fetches download the whole file.
    pub fn without_part_reads(mut self) -> Self {
        self.part_reads = false;
        self
    }

    /// Connect it locked; [`ScriptedDevices::unlock`] opens it.
    pub fn locked(mut self) -> Self {
        self.locked = true;
        self
    }

    /// Connect it with its listing still growing: only its first `files` files reported (none: not
    /// ready yet), until [`ScriptedDevices::report`] and [`ScriptedDevices::complete`].
    pub fn reporting(mut self, files: usize) -> Self {
        self.reporting = Some(files);
        self
    }

    /// The USB link it negotiated; without one the platform does not say.
    pub fn link(mut self, link: DeviceLink) -> Self {
        self.link = Some(link);
        self
    }

    /// How long every call to the device takes. Keep it small in tests.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Disconnect when a read or fetch of the file at `path` reaches byte `at`: the request
    /// covering that byte fails with [`DeviceError::Unavailable`] and the device is gone.
    pub fn disconnect_at(mut self, path: &str, at: u64) -> Self {
        self.disconnect_at = Some((path.to_owned(), at));
        self
    }

    /// Call `hold` on the device's thread whenever a read or fetch of the file at `path` reaches
    /// byte `at`, before serving it. A test passes its `luxforge_testbase::Gate`
    /// (`move || gate.pass()`) to hold the device there, and opens the gate before the port is
    /// dropped.
    pub fn hold_at(mut self, path: &str, at: u64, hold: impl Fn() + Send + Sync + 'static) -> Self {
        self.holds.push((path.to_owned(), at, Arc::new(hold)));
        self
    }
}

/// A call the scripted device's session served, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptedRequest {
    List,
    Read {
        path: String,
        offset: u64,
        length: u64,
    },
    Thumbnail {
        path: String,
    },
    Download {
        path: String,
    },
}

struct ScriptState {
    locked: bool,
    gone: bool,
    /// How many of the files it has reported, in their order, and whether that is all it will.
    reported: usize,
    complete: bool,
    requests: Vec<ScriptedRequest>,
    /// The device thread, parked in a listing until the first file is reported.
    waiting: Option<std::thread::Thread>,
}

struct Script {
    id: DeviceId,
    device: ScriptedDevice,
    files: HashMap<String, ScriptedFile>,
    state: Mutex<ScriptState>,
}

impl Script {
    /// The state changed: a listing waiting for the first files looks again.
    fn wake(&self) {
        if let Some(listing) = lock(&self.state).waiting.take() {
            listing.unpark();
        }
    }
}

/// A port of scripted devices. Devices connect, lock, unlock and disconnect when the test says.
pub struct ScriptedDevices {
    registry: Arc<Registry>,
    scripts: Mutex<HashMap<DeviceId, Arc<Script>>>,
}

impl ScriptedDevices {
    /// A port with no device connected, sending its events to `events`.
    pub fn new(events: SyncSender<DeviceEvent>) -> Self {
        Self {
            registry: Registry::new(events),
            scripts: Mutex::new(HashMap::new()),
        }
    }

    /// Connect `device` and answer its identity. It lists at once, unless it is locked.
    pub fn connect(&self, device: ScriptedDevice) -> DeviceId {
        let id = DeviceId::derive("scripted", &device.persistent_id);
        let info = DeviceInfo {
            id,
            name: device.name.clone(),
            kind: device.kind,
        };
        let locked = device.locked;
        let script = Arc::new(Script {
            id,
            files: device
                .files
                .iter()
                .map(|f| (f.path.clone(), f.clone()))
                .collect(),
            state: Mutex::new(ScriptState {
                locked,
                gone: false,
                reported: device.reporting.unwrap_or(device.files.len()),
                complete: device.reporting.is_none(),
                waiting: None,
                requests: Vec::new(),
            }),
            device,
        });
        lock(&self.scripts).insert(id, script.clone());
        let registry = Arc::downgrade(&self.registry);
        self.registry.connect(info, locked, move || {
            Box::new(ScriptedSession { script, registry })
        });
        id
    }

    /// Unplug the device: requests in progress and queued fail with
    /// [`DeviceError::Unavailable`].
    pub fn disconnect(&self, id: DeviceId) {
        if let Some(script) = lock(&self.scripts).get(&id) {
            lock(&script.state).gone = true;
            script.wake();
        }
        self.registry.disconnect(id);
    }

    /// Report the next `more` files of a device connected [`ScriptedDevice::reporting`] some, as
    /// the platform reads on through its card.
    pub fn report(&self, id: DeviceId, more: usize) {
        self.advance(id, |reported, files| (reported + more).min(files), false);
    }

    /// Report the device's remaining files and that its listing is complete.
    pub fn complete(&self, id: DeviceId) {
        self.advance(id, |_, files| files, true);
    }

    fn advance(&self, id: DeviceId, to: impl FnOnce(usize, usize) -> usize, complete: bool) {
        let Some(script) = lock(&self.scripts).get(&id).cloned() else {
            return;
        };
        let reported = {
            let mut state = lock(&script.state);
            state.reported = to(state.reported, script.device.files.len());
            state.complete |= complete;
            state.reported
        };
        script.wake();
        self.registry.grown(id, reported, complete);
    }

    /// Lock the device: requests fail with [`DeviceError::Locked`] until it is unlocked.
    pub fn lock(&self, id: DeviceId) {
        if let Some(script) = lock(&self.scripts).get(&id) {
            lock(&script.state).locked = true;
            script.wake();
        }
        self.registry.set_locked(id, true);
    }

    /// Unlock the device; it lists again and reports ready.
    pub fn unlock(&self, id: DeviceId) {
        if let Some(script) = lock(&self.scripts).get(&id) {
            lock(&script.state).locked = false;
        }
        self.registry.set_locked(id, false);
    }

    /// The calls the device has served, in order (requests withdrawn before they were reached
    /// are not among them).
    pub fn requests(&self, id: DeviceId) -> Vec<ScriptedRequest> {
        lock(&self.scripts)
            .get(&id)
            .map(|s| lock(&s.state).requests.clone())
            .unwrap_or_default()
    }
}

impl DevicePort for ScriptedDevices {
    fn supported(&self) -> bool {
        true
    }

    fn devices(&self) -> Vec<DeviceStatus> {
        self.registry.devices()
    }

    fn device(&self, id: DeviceId) -> Option<Device> {
        self.registry.device(id)
    }
}

impl Drop for ScriptedDevices {
    fn drop(&mut self) {
        // A test that failed while holding a device may have left its gate shut: do not wait for
        // that device's thread, so the failure is reported rather than hung on.
        // One waiting for its first files is let go.
        for script in lock(&self.scripts).values() {
            lock(&script.state).gone = true;
            script.wake();
        }
        self.registry.shut_down(!std::thread::panicking());
    }
}

struct ScriptedSession {
    script: Arc<Script>,
    registry: Weak<Registry>,
}

impl ScriptedSession {
    /// Record the call, wait the device's delay and check it is still there and unlocked.
    fn call(&self, request: ScriptedRequest) -> Result<(), DeviceError> {
        lock(&self.script.state).requests.push(request);
        if !self.script.device.delay.is_zero() {
            std::thread::sleep(self.script.device.delay);
        }
        let state = lock(&self.script.state);
        if state.gone {
            Err(DeviceError::Unavailable)
        } else if state.locked {
            Err(DeviceError::Locked)
        } else {
            Ok(())
        }
    }

    fn file(&self, path: &str) -> Result<&ScriptedFile, DeviceError> {
        self.script.files.get(path).ok_or(DeviceError::NotFound)
    }

    /// Hold at any held byte in `[start, end)` of `path`, then fail if the device disconnects in
    /// it.
    fn cross(&self, path: &str, start: u64, end: u64) -> Result<(), DeviceError> {
        for (held_path, at, hold) in &self.script.device.holds {
            if held_path == path && (start..end).contains(at) {
                hold();
            }
        }
        if let Some((cut_path, at)) = &self.script.device.disconnect_at
            && cut_path == path
            && (start..end).contains(at)
        {
            lock(&self.script.state).gone = true;
            if let Some(registry) = self.registry.upgrade() {
                registry.disconnect(self.script.id);
            }
            return Err(DeviceError::Unavailable);
        }
        Ok(())
    }
}

impl Session for ScriptedSession {
    fn link(&self) -> Option<DeviceLink> {
        self.script.device.link
    }

    fn read_ranges(
        &mut self,
        path: &str,
        total: u64,
        chunk: u64,
        _in_flight: usize,
        take: &mut dyn FnMut(Vec<u8>),
    ) -> Result<(), DeviceError> {
        let mut at = 0;
        while at < total {
            let length = chunk.min(total - at);
            take(self.read(path, at, length)?);
            at += length;
        }
        Ok(())
    }

    fn list(&mut self) -> Result<Listing, DeviceError> {
        self.call(ScriptedRequest::List)?;
        let (reported, complete) = {
            let mut state = lock(&self.script.state);
            loop {
                if state.gone {
                    return Err(DeviceError::Unavailable);
                }
                if state.locked {
                    return Err(DeviceError::Locked);
                }
                if state.complete || state.reported > 0 {
                    break (state.reported, state.complete);
                }
                state.waiting = Some(std::thread::current());
                drop(state);
                std::thread::park();
                state = lock(&self.script.state);
            }
        };
        Ok(Listing {
            files: self.script.device.files[..reported]
                .iter()
                .map(ScriptedFile::listing)
                .collect(),
            complete,
        })
    }

    fn part_reads(&self) -> bool {
        self.script.device.part_reads
    }

    fn read(&mut self, path: &str, offset: u64, length: u64) -> Result<Vec<u8>, DeviceError> {
        self.call(ScriptedRequest::Read {
            path: path.to_owned(),
            offset,
            length,
        })?;
        self.cross(path, offset, offset + length)?;
        let bytes = &self.file(path)?.bytes;
        let start = usize::try_from(offset).map_err(|_| DeviceError::OutOfRange)?;
        let end = usize::try_from(offset + length).map_err(|_| DeviceError::OutOfRange)?;
        bytes
            .get(start..end)
            .map(<[u8]>::to_vec)
            .ok_or(DeviceError::OutOfRange)
    }

    fn thumbnail(&mut self, path: &str) -> Result<Vec<u8>, DeviceError> {
        self.call(ScriptedRequest::Thumbnail {
            path: path.to_owned(),
        })?;
        self.file(path)?
            .thumbnail
            .as_deref()
            .map(<[u8]>::to_vec)
            .ok_or_else(|| DeviceError::Platform("the device has no thumbnail for it".into()))
    }

    fn download(&mut self, path: &str, to: &Path, ticket: &Ticket) -> Result<(), DeviceError> {
        self.call(ScriptedRequest::Download {
            path: path.to_owned(),
        })?;
        let bytes = self.file(path)?.bytes.clone();
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to)?;
        let mut written = 0;
        for chunk in bytes.chunks(DOWNLOAD_CHUNK) {
            if ticket.cancelled() {
                return Err(DeviceError::Cancelled);
            }
            let end = written + chunk.len() as u64;
            if let Err(error) = self.cross(path, written, end) {
                // What arrived before the cut is on disk, as a real download leaves it.
                let before = usize::try_from(
                    self.script
                        .device
                        .disconnect_at
                        .as_ref()
                        .map_or(0, |(_, at)| at - written),
                )
                .unwrap_or(0);
                file.write_all(&chunk[..before.min(chunk.len())])?;
                return Err(error);
            }
            file.write_all(chunk)?;
            written = end;
            ticket.set_progress(written);
        }
        Ok(())
    }
}
