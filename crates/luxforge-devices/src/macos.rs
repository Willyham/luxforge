//! macOS: ImageCaptureCore, through `objc2-image-capture-core`.
//!
//! One `ICDeviceBrowser`, created on the main thread when the port is first asked for, reports
//! locally connected cameras; only those on USB are kept, so a card in a reader (which
//! ImageCaptureCore also presents, as a mass-storage camera) stays a volume. Each kept
//! `ICCameraDevice` gets a delegate here. The framework delivers every delegate message on the
//! main thread (`ICDevice.h`: "all delegate callbacks will occur on the main thread"), where
//! this module only updates the device list, tries to send a notification and forwards session
//! events to the device's thread.
//!
//! A device's requests are sent from its own thread ([`MacSession`]): opening the session,
//! `requestReadDataAtOffset:length:completion:`, `requestThumbnailDataWithOptions:completion:`
//! and, for a device without part reads, `requestDownloadWithOptions:completion:`. Their
//! completion blocks run "on any available queue, often not the main queue" (`ICCameraFile.h`),
//! copy the answer and send it back to the device's thread, which is waiting for it.
//!
//! What this module sends to a device is exactly that list, plus opening and closing the
//! session and choosing the original-assets presentation. It never sends a delete, an upload, a
//! clock or tethering request, an eject or a PTP command, and a download never asks for the file
//! to be deleted afterwards.
use crate::{
    DeviceError, DeviceEvent, DeviceFile, DeviceId, DeviceInfo, DeviceKind, Listing, Unavailable,
    service::{Backend, FileFacts, Session},
};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    NSArray, NSData, NSDate, NSDictionary, NSError, NSNumber, NSRunLoop, NSString, NSURL,
};
use objc2_image_capture_core::{
    ICCameraDevice, ICCameraDeviceDelegate, ICCameraDeviceSupportsHEIF, ICCameraFile, ICCameraItem,
    ICDevice, ICDeviceBrowser, ICDeviceBrowserDelegate, ICDeviceDelegate, ICDeviceLocationTypeMask,
    ICDeviceTypeMask, ICDownloadsDirectoryURL, ICMediaPresentation, ICOverwrite, ICReturnCode,
    ICReturnThumbnailErrorCode, ICSaveAsFilename, ICTransportTypeUSB,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    panic::resume_unwind,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{
            Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError, channel, sync_channel,
        },
    },
    thread,
    time::{Duration, SystemTime},
};

/// How long the device's thread waits for a session to open and the device to finish listing
/// itself before it calls the device failed. It only bounds a hang.
const OPEN_BOUND: Duration = Duration::from_secs(120);
/// How long it waits for one read or thumbnail. It only bounds a hang.
const REQUEST_BOUND: Duration = Duration::from_secs(60);
/// How often a whole-file hand-over looks at its cancellation and progress while it runs.
const DOWNLOAD_LOOK: Duration = Duration::from_millis(100);
/// How many bytes are read to learn whether a device answers part reads.
const PART_READ_PROBE: u64 = 512;
/// How many folders deep a file's path is followed.
const MAX_DEPTH: usize = 64;

/// A framework object shared between the main thread, where its delegate messages arrive, and
/// the device's thread, which sends its requests.
struct Native<T>(Retained<T>);

// SAFETY: ImageCaptureCore's device and file objects are handles to the device's driver in
// another process. The framework itself uses them from several threads, delivering delegate
// messages on the main thread and completion blocks on arbitrary queues, and this module only
// reads their properties and sends the asynchronous requests named in the module documentation.
// The delegate objects defined here hold only `Send + Sync` state.
unsafe impl<T> Send for Native<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for Native<T> {}

/// What the device's delegate tells the device's thread.
enum SessionEvent {
    /// The session opened, or could not.
    Opened(Option<Platform>),
    /// The device has listed all its files.
    Ready,
    /// The session closed, or the device left.
    Gone,
}

/// An `NSError` from the framework.
struct Platform {
    code: isize,
    text: String,
}

struct Entry {
    info: DeviceInfo,
    camera: Native<ICCameraDevice>,
    /// Kept alive here: the device does not retain its delegate.
    _delegate: Native<DeviceDelegate>,
    /// Where the delegate forwards session events while the device's thread has a session.
    session: Option<Sender<SessionEvent>>,
}

#[derive(Default)]
struct State {
    devices: Vec<Entry>,
    subscribers: Vec<SyncSender<DeviceEvent>>,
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

    fn entry(&mut self, device: &DeviceId) -> Option<&mut Entry> {
        self.devices
            .iter_mut()
            .find(|entry| entry.info.id == *device)
    }

    fn tell(&mut self, device: &DeviceId, event: SessionEvent) {
        if let Some(session) = self.entry(device).and_then(|entry| entry.session.as_ref()) {
            let _ = session.send(event);
        }
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

thread_local! {
    // The main thread's: the browser and its delegate, which the browser does not retain. They
    // live for the process, as the port does.
    static BROWSER: RefCell<Option<(Retained<ICDeviceBrowser>, Retained<BrowserDelegate>)>> =
        const { RefCell::new(None) };
}

struct Mac {
    shared: Arc<Shared>,
}

pub(crate) fn backend() -> Arc<dyn Backend> {
    let shared = Arc::new(Shared::default());
    let browsing = shared.clone();
    DispatchQueue::main().exec_async(move || browse(browsing));
    Arc::new(Mac { shared })
}

/// Start browsing, on the main thread.
fn browse(shared: Arc<Shared>) {
    let delegate = BrowserDelegate::new(shared);
    // SAFETY: `ICDeviceBrowser`'s `new`, delegate and mask setters and `start`, on the main
    // thread. The browser does not retain its delegate; both are kept in `BROWSER`. The mask is
    // cameras that are locally connected: no shared, Bonjour or Bluetooth device is browsed.
    let browser = unsafe {
        let browser = ICDeviceBrowser::new();
        browser.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        browser.setBrowsedDeviceTypeMask(ICDeviceTypeMask(
            ICDeviceTypeMask::Camera.0 | ICDeviceLocationTypeMask::Local.0,
        ));
        browser.start();
        browser
    };
    BROWSER.with(|kept| *kept.borrow_mut() = Some((browser, delegate)));
}

fn text(string: Option<Retained<NSString>>) -> Option<String> {
    string
        .map(|string| string.to_string())
        .filter(|string| !string.is_empty())
}

/// The device's persistent identifier.
fn identifier(device: &ICDevice) -> Option<DeviceId> {
    // SAFETY: nullable `NSString` properties of `ICDevice`.
    let id = unsafe { text(device.persistentIDString()).or_else(|| text(device.UUIDString())) };
    id.map(DeviceId::new)
}

fn platform(error: &NSError) -> Platform {
    Platform {
        code: error.code(),
        text: error.localizedDescription().to_string(),
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The ivar is `Send + Sync`, and the
    // browser calls its delegate on the main thread.
    #[unsafe(super = NSObject)]
    #[name = "LuxforgeDeviceBrowserDelegate"]
    #[ivars = Arc<Shared>]
    struct BrowserDelegate;

    unsafe impl NSObjectProtocol for BrowserDelegate {}

    // SAFETY: both selectors and signatures are `ICDeviceBrowserDelegate`'s required methods.
    unsafe impl ICDeviceBrowserDelegate for BrowserDelegate {
        #[unsafe(method(deviceBrowser:didAddDevice:moreComing:))]
        fn added(&self, _browser: &ICDeviceBrowser, device: &ICDevice, _more_coming: bool) {
            let Some(camera) = device.downcast_ref::<ICCameraDevice>() else {
                return;
            };
            // SAFETY: `transportType` is a nullable `NSString` property and
            // `ICTransportTypeUSB` the framework's constant for it.
            let usb = unsafe {
                device
                    .transportType()
                    .is_some_and(|transport| transport.isEqualToString(ICTransportTypeUSB))
            };
            let Some(id) = identifier(device).filter(|_| usb) else {
                return;
            };
            // SAFETY: nullable `NSString` and `BOOL` properties of the device.
            let info = unsafe {
                DeviceInfo {
                    id: id.clone(),
                    name: text(device.name()).unwrap_or_else(|| "Camera".into()),
                    kind: match text(device.productKind()).as_deref() {
                        Some("iPhone" | "iPad" | "iPod") => DeviceKind::Phone,
                        _ => DeviceKind::Camera,
                    },
                    locked: camera.isAccessRestrictedAppleDevice(),
                }
            };
            let shared = self.ivars().clone();
            let delegate = DeviceDelegate::new(shared.clone(), id.clone());
            // SAFETY: the device does not retain its delegate, which the entry below keeps
            // alive for as long as the device is listed; `removed` clears it first.
            unsafe { device.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
            let mut state = shared.lock();
            state.devices.retain(|entry| entry.info.id != id);
            state.devices.push(Entry {
                info: info.clone(),
                camera: Native(camera.retain()),
                _delegate: Native(delegate),
                session: None,
            });
            state.emit(DeviceEvent::Connected(info));
        }

        #[unsafe(method(deviceBrowser:didRemoveDevice:moreGoing:))]
        fn removed(&self, _browser: &ICDeviceBrowser, device: &ICDevice, _more_going: bool) {
            let mut state = self.ivars().lock();
            let Some(index) = state.devices.iter().position(|entry| {
                let listed: &ICDevice = &entry.camera.0;
                std::ptr::eq(listed, device)
            }) else {
                return;
            };
            // SAFETY: clears the unretained delegate before the entry that owns it is dropped.
            unsafe { device.setDelegate(None) };
            let entry = state.devices.remove(index);
            if let Some(session) = &entry.session {
                let _ = session.send(SessionEvent::Gone);
            }
            state.emit(DeviceEvent::Disconnected(entry.info.id.clone()));
        }
    }
);

impl BrowserDelegate {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: NSObject's initializer, for a subclass whose ivars are set.
        unsafe { msg_send![super(this), init] }
    }
}

struct DeviceIvars {
    shared: Arc<Shared>,
    device: DeviceId,
}

impl DeviceDelegate {
    fn tell(&self, event: SessionEvent) {
        let ivars = self.ivars();
        ivars.shared.lock().tell(&ivars.device, event);
    }

    fn set_locked(&self, locked: bool) {
        let ivars = self.ivars();
        let mut state = ivars.shared.lock();
        let Some(entry) = state.entry(&ivars.device) else {
            return;
        };
        if entry.info.locked == locked {
            return;
        }
        entry.info.locked = locked;
        if locked {
            state.tell(&ivars.device, SessionEvent::Gone);
            state.emit(DeviceEvent::Locked(ivars.device.clone()));
        } else {
            state.emit(DeviceEvent::Unlocked(ivars.device.clone()));
        }
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The ivars are `Send + Sync`, and the
    // framework calls a device's delegate on the main thread.
    #[unsafe(super = NSObject)]
    #[name = "LuxforgeCameraDeviceDelegate"]
    #[ivars = DeviceIvars]
    struct DeviceDelegate;

    unsafe impl NSObjectProtocol for DeviceDelegate {}

    // SAFETY: each selector and signature is `ICDeviceDelegate`'s; the three are its required
    // methods.
    unsafe impl ICDeviceDelegate for DeviceDelegate {
        #[unsafe(method(device:didOpenSessionWithError:))]
        fn opened(&self, _device: &ICDevice, error: Option<&NSError>) {
            self.tell(SessionEvent::Opened(error.map(platform)));
        }

        #[unsafe(method(device:didCloseSessionWithError:))]
        fn closed(&self, _device: &ICDevice, _error: Option<&NSError>) {
            self.tell(SessionEvent::Gone);
        }

        #[unsafe(method(didRemoveDevice:))]
        fn removed(&self, _device: &ICDevice) {
            self.tell(SessionEvent::Gone);
        }
    }

    // SAFETY: each selector and signature is `ICCameraDeviceDelegate`'s; these are its required
    // methods. The ones that report changes on the device do nothing: files a camera writes
    // while connected appear at the next listing.
    unsafe impl ICCameraDeviceDelegate for DeviceDelegate {
        #[unsafe(method(cameraDevice:didAddItems:))]
        fn items_added(&self, _camera: &ICCameraDevice, _items: &NSArray<ICCameraItem>) {}

        #[unsafe(method(cameraDevice:didRemoveItems:))]
        fn items_removed(&self, _camera: &ICCameraDevice, _items: &NSArray<ICCameraItem>) {}

        #[unsafe(method(cameraDevice:didReceiveThumbnail:forItem:error:))]
        fn thumbnail(
            &self,
            _camera: &ICCameraDevice,
            _thumbnail: Option<&CGImage>,
            _item: &ICCameraItem,
            _error: Option<&NSError>,
        ) {
        }

        #[unsafe(method(cameraDevice:didReceiveMetadata:forItem:error:))]
        fn metadata(
            &self,
            _camera: &ICCameraDevice,
            _metadata: Option<&NSDictionary>,
            _item: &ICCameraItem,
            _error: Option<&NSError>,
        ) {
        }

        #[unsafe(method(cameraDevice:didRenameItems:))]
        fn items_renamed(&self, _camera: &ICCameraDevice, _items: &NSArray<ICCameraItem>) {}

        #[unsafe(method(cameraDeviceDidChangeCapability:))]
        fn capability_changed(&self, _camera: &ICCameraDevice) {}

        #[unsafe(method(cameraDevice:didReceivePTPEvent:))]
        fn ptp_event(&self, _camera: &ICCameraDevice, _event: &NSData) {}

        #[unsafe(method(deviceDidBecomeReadyWithCompleteContentCatalog:))]
        fn ready(&self, _camera: &ICCameraDevice) {
            self.tell(SessionEvent::Ready);
        }

        #[unsafe(method(cameraDeviceDidRemoveAccessRestriction:))]
        fn unlocked(&self, _device: &ICDevice) {
            self.set_locked(false);
        }

        #[unsafe(method(cameraDeviceDidEnableAccessRestriction:))]
        fn locked(&self, _device: &ICDevice) {
            self.set_locked(true);
        }
    }
);

impl DeviceDelegate {
    fn new(shared: Arc<Shared>, device: DeviceId) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DeviceIvars { shared, device });
        // SAFETY: NSObject's initializer, for a subclass whose ivars are set.
        unsafe { msg_send![super(this), init] }
    }
}

impl Backend for Mac {
    fn supported(&self) -> bool {
        true
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        let state = self.shared.lock();
        state
            .devices
            .iter()
            .map(|entry| entry.info.clone())
            .collect()
    }

    fn subscribe(&self, events: SyncSender<DeviceEvent>) {
        self.shared.lock().subscribers.push(events);
    }

    fn session(&self, device: &DeviceId) -> Box<dyn Session> {
        Box::new(MacSession {
            shared: self.shared.clone(),
            device: device.clone(),
            open: None,
        })
    }
}

/// An open session: the device, its files by path, and the delegate's events.
struct Open {
    camera: Retained<ICCameraDevice>,
    events: Receiver<SessionEvent>,
    files: HashMap<String, (Retained<ICCameraFile>, u64)>,
    listing: Listing,
}

/// One device's session, on the device's thread.
struct MacSession {
    shared: Arc<Shared>,
    device: DeviceId,
    open: Option<Open>,
}

fn date(date: Option<Retained<NSDate>>) -> Option<SystemTime> {
    let seconds = date?.timeIntervalSince1970();
    let since = Duration::try_from_secs_f64(seconds).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(since)
}

/// The item's place on the device: its folders' names, outermost first, then its own.
fn path_of(item: &ICCameraItem) -> Option<String> {
    // SAFETY: `name` and `parentFolder` are nullable properties of `ICCameraItem`; the root
    // folder's parent is nil.
    unsafe {
        let mut parts = vec![text(item.name())?];
        let mut folder = item.parentFolder();
        while let Some(parent) = folder {
            if parts.len() > MAX_DEPTH {
                return None;
            }
            if let Some(name) = text(parent.name()) {
                parts.push(name);
            }
            folder = parent.parentFolder();
        }
        parts.reverse();
        Some(parts.join("/"))
    }
}

/// What the device lists of one file.
fn listed(file: &ICCameraFile, path: String) -> DeviceFile {
    // SAFETY: scalar and nullable object properties of `ICCameraFile` and `ICCameraItem`.
    unsafe {
        let (width, height) = (file.width(), file.height());
        DeviceFile {
            path,
            length: u64::try_from(file.fileSize()).unwrap_or(0),
            created: date(file.fileCreationDate().or_else(|| file.creationDate())),
            modified: date(
                file.fileModificationDate()
                    .or_else(|| file.modificationDate()),
            ),
            pixel_size: u32::try_from(width)
                .ok()
                .zip(u32::try_from(height).ok())
                .filter(|(width, height)| *width > 0 && *height > 0),
            orientation: u8::try_from(file.orientation().0)
                .ok()
                .filter(|orientation| (1..=8).contains(orientation)),
            raw: file.isRaw(),
            paired_raw: file.pairedRawImage().and_then(|raw| path_of(&raw)),
        }
    }
}

/// The device's media files by path, and what it lists of each.
type Catalog = (
    HashMap<String, (Retained<ICCameraFile>, u64)>,
    Vec<DeviceFile>,
);

/// The device's media files now.
fn catalog(camera: &ICCameraDevice) -> Catalog {
    let mut files = HashMap::new();
    let mut listing = Vec::new();
    // SAFETY: `mediaFiles` is a nullable array of the device's files, complete once the device
    // has reported its catalog and kept current by the framework while the session is open.
    let items = unsafe { camera.mediaFiles() };
    for item in items.iter().flat_map(|items| items.iter()) {
        let Ok(file) = item.downcast::<ICCameraFile>() else {
            continue;
        };
        let Some(path) = path_of(&file) else {
            continue;
        };
        if files.contains_key(&path) {
            continue;
        }
        let entry = listed(&file, path.clone());
        files.insert(path, (file, entry.length));
        listing.push(entry);
    }
    (files, listing)
}

/// The answer a completion block sends back: the bytes, or the framework's error.
type Answer = Result<Vec<u8>, Platform>;

/// A completion block the framework answers with data or an error.
type DataBlock = RcBlock<dyn Fn(*mut NSData, *mut NSError)>;

/// A completion block for a request answered with data, and where its answer arrives.
fn data_block() -> (DataBlock, Receiver<Answer>) {
    let (sender, answer) = sync_channel::<Answer>(1);
    let block = RcBlock::new(move |data: *mut NSData, error: *mut NSError| {
        // SAFETY: the framework passes each as nil or a valid object alive for this call.
        let (data, error) = unsafe { (data.as_ref(), error.as_ref()) };
        let result = match (error, data) {
            (Some(error), _) => Err(platform(error)),
            (None, Some(data)) => Ok(data.to_vec()),
            (None, None) => Err(Platform {
                code: 0,
                text: "the device answered nothing".into(),
            }),
        };
        // The device's thread may have stopped waiting.
        let _ = sender.try_send(result);
    });
    (block, answer)
}

fn timed_out() -> Platform {
    Platform {
        code: 0,
        text: "the device did not answer in time".into(),
    }
}

fn read_range(file: &ICCameraFile, offset: u64, length: u64) -> Answer {
    let (block, answer) = data_block();
    let (Ok(offset), Ok(length)) = (libc::off_t::try_from(offset), libc::off_t::try_from(length))
    else {
        return Err(Platform {
            code: 0,
            text: "the range is out of bounds".into(),
        });
    };
    // SAFETY: `requestReadDataAtOffset:length:completion:` copies the block, which it calls
    // once, on any queue, with the data or an error.
    unsafe { file.requestReadDataAtOffset_length_completion(offset, length, &block) };
    answer
        .recv_timeout(REQUEST_BOUND)
        .unwrap_or_else(|_| Err(timed_out()))
}

impl MacSession {
    /// The device as the browser lists it now, and whether it is locked.
    fn listed(&self) -> Result<Retained<ICCameraDevice>, DeviceError> {
        let mut state = self.shared.lock();
        let entry = state
            .entry(&self.device)
            .ok_or(DeviceError::SourceUnavailable(Unavailable::Disconnected))?;
        let camera = entry.camera.0.clone();
        // SAFETY: a `BOOL` property of the device.
        if entry.info.locked || unsafe { camera.isAccessRestrictedAppleDevice() } {
            return Err(DeviceError::SourceUnavailable(Unavailable::Locked));
        }
        Ok(camera)
    }

    /// Why a request failed: the device left, locked, or reported `error`.
    fn unavailable(&self, error: Platform) -> DeviceError {
        match self.listed() {
            Err(gone) => gone,
            Ok(_) if error.code == ICReturnCode::DeviceIsPasscodeLocked.0 => {
                DeviceError::SourceUnavailable(Unavailable::Locked)
            }
            Ok(_) => DeviceError::failed(error.text),
        }
    }

    fn close(&mut self) {
        if let Some(open) = self.open.take() {
            if let Some(entry) = self.shared.lock().entry(&self.device) {
                entry.session = None;
            }
            // SAFETY: asks the device to close the session this thread opened. Its completion
            // goes to the delegate, which no longer forwards it.
            unsafe { open.camera.requestCloseSession() };
        }
    }

    /// The open session, opening one if there is none or the device has been away.
    fn open(&mut self) -> Result<&mut Open, DeviceError> {
        let camera = match self.listed() {
            Ok(camera) => camera,
            Err(error) => {
                self.close();
                return Err(error);
            }
        };
        let stale = self.open.as_ref().is_some_and(|open| {
            open.camera != camera
                || open
                    .events
                    .try_iter()
                    .any(|event| matches!(event, SessionEvent::Gone))
        });
        if stale {
            self.close();
        }
        if self.open.is_none() {
            let open = self.establish(camera);
            if open.is_err()
                && let Some(entry) = self.shared.lock().entry(&self.device)
            {
                entry.session = None;
            }
            self.open = Some(open?);
        }
        self.open
            .as_mut()
            .ok_or_else(|| DeviceError::failed("no session"))
    }

    /// Open a session, wait for the device to list itself, and read the list.
    fn establish(&self, camera: Retained<ICCameraDevice>) -> Result<Open, DeviceError> {
        let (sender, events) = channel();
        match self.shared.lock().entry(&self.device) {
            Some(entry) => entry.session = Some(sender),
            None => return Err(DeviceError::SourceUnavailable(Unavailable::Disconnected)),
        }
        // A phone shows either converted copies or the files as it stores them. Luxforge reads
        // the originals.
        let originals = || {
            // SAFETY: `capabilities` is an array of the framework's capability strings, and
            // the media presentation is an enumeration property that exists where the device
            // reports `ICCameraDeviceSupportsHEIF`.
            unsafe {
                if camera
                    .capabilities()
                    .containsObject(ICCameraDeviceSupportsHEIF)
                    && camera.mediaPresentation() != ICMediaPresentation::OriginalAssets
                {
                    camera.setMediaPresentation(ICMediaPresentation::OriginalAssets);
                }
            }
        };
        originals();
        // SAFETY: `hasOpenSession` and `contentCatalogPercentCompleted` are scalar properties;
        // `requestOpenSession` needs the delegate the browser's delegate set, and answers it
        // with `device:didOpenSessionWithError:`.
        let mut ready = unsafe {
            if camera.hasOpenSession() {
                camera.contentCatalogPercentCompleted() >= 100
            } else {
                camera.requestOpenSession();
                false
            }
        };
        while !ready {
            match events.recv_timeout(OPEN_BOUND) {
                Ok(SessionEvent::Opened(None)) => originals(),
                Ok(SessionEvent::Opened(Some(error))) => return Err(self.unavailable(error)),
                Ok(SessionEvent::Ready) => ready = true,
                Ok(SessionEvent::Gone) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(self
                        .listed()
                        .err()
                        .unwrap_or(DeviceError::SourceUnavailable(Unavailable::Disconnected)));
                }
                Err(RecvTimeoutError::Timeout) => return Err(self.unavailable(timed_out())),
            }
        }
        let (files, listing) = catalog(&camera);
        // PTP makes part reads optional and ImageCaptureCore names no capability for them, so
        // the device is asked for the first bytes of one file.
        let part_reads = listing
            .iter()
            .find(|file| file.length > 0)
            .and_then(|file| files.get(&file.path))
            .is_some_and(|(file, length)| {
                read_range(file, 0, PART_READ_PROBE.min(*length))
                    .is_ok_and(|bytes| !bytes.is_empty())
            });
        Ok(Open {
            camera,
            events,
            files,
            listing: Listing {
                files: listing,
                part_reads,
            },
        })
    }

    fn file(&mut self, path: &str) -> Result<(Retained<ICCameraFile>, u64), DeviceError> {
        self.open()?
            .files
            .get(path)
            .cloned()
            .ok_or(DeviceError::NotFound)
    }
}

impl Drop for MacSession {
    fn drop(&mut self) {
        self.close();
    }
}

impl Session for MacSession {
    fn list(&mut self) -> Result<Listing, DeviceError> {
        // A listing is asked for to see what is on the device now: the framework keeps the open
        // session's files current, so they are read again rather than remembered.
        let open = self.open()?;
        let (files, listing) = catalog(&open.camera);
        open.files = files;
        open.listing.files = listing;
        Ok(open.listing.clone())
    }

    fn facts(&mut self, path: &str) -> Result<FileFacts, DeviceError> {
        let open = self.open()?;
        let (_, length) = open.files.get(path).ok_or(DeviceError::NotFound)?;
        Ok(FileFacts {
            length: *length,
            part_reads: open.listing.part_reads,
        })
    }

    fn read(&mut self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>, DeviceError> {
        let (file, _) = self.file(path)?;
        read_range(&file, offset, length as u64).map_err(|error| self.unavailable(error))
    }

    fn thumbnail(&mut self, path: &str) -> Result<Vec<u8>, DeviceError> {
        let (file, _) = self.file(path)?;
        let (block, answer) = data_block();
        // SAFETY: `requestThumbnailDataWithOptions:completion:` with no options asks for the
        // thumbnail the file embeds; it copies the block, which it calls once, on any queue.
        unsafe { file.requestThumbnailDataWithOptions_completion(None, &block) };
        let answer = answer
            .recv_timeout(REQUEST_BOUND)
            .unwrap_or_else(|_| Err(timed_out()));
        answer.map_err(|error| {
            if error.code == ICReturnThumbnailErrorCode::NotAvailable.0 {
                DeviceError::NoThumbnail
            } else {
                self.unavailable(error)
            }
        })
    }

    fn download(
        &mut self,
        path: &str,
        to: &Path,
        progress: &mut dyn FnMut(u64, u64),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), DeviceError> {
        let (file, length) = self.file(path)?;
        let invalid = || DeviceError::Io {
            kind: std::io::ErrorKind::InvalidInput,
            message: "the destination is not a UTF-8 path with a folder".into(),
        };
        let folder = to.parent().and_then(Path::to_str).ok_or_else(invalid)?;
        let name = to
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(invalid)?;
        let directory: Retained<AnyObject> =
            NSURL::fileURLWithPath(&NSString::from_str(folder)).into();
        let save_as: Retained<AnyObject> = NSString::from_str(name).into();
        let overwrite: Retained<AnyObject> = NSNumber::numberWithBool(false).into();
        // SAFETY: the framework's download option keys. The file is saved under the given name
        // in the given folder, never over an existing file, and nothing asks for it to be
        // deleted from the device afterwards.
        let options = unsafe {
            NSDictionary::<NSString, AnyObject>::from_retained_objects(
                &[ICDownloadsDirectoryURL, ICSaveAsFilename, ICOverwrite],
                &[directory, save_as, overwrite],
            )
        };
        let (sender, answer) = sync_channel::<Result<Option<String>, Platform>>(1);
        let block = RcBlock::new(move |saved: *mut NSString, error: *mut NSError| {
            // SAFETY: the framework passes each as nil or a valid object alive for this call.
            let (saved, error) = unsafe { (saved.as_ref(), error.as_ref()) };
            let result = match error {
                Some(error) => Err(platform(error)),
                None => Ok(saved.map(|saved| saved.to_string())),
            };
            let _ = sender.try_send(result);
        });
        // SAFETY: `requestDownloadWithOptions:completion:` takes the options above and copies
        // the block, which it calls once, on any queue, with the saved file's name or an error.
        let running = unsafe { file.requestDownloadWithOptions_completion(Some(&options), &block) };
        let mut stopping = false;
        let saved = loop {
            match answer.recv_timeout(DOWNLOAD_LOOK) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Disconnected) => break Err(timed_out()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if let Some(running) = &running {
                let done = (running.fractionCompleted().clamp(0.0, 1.0) * length as f64) as u64;
                progress(done, length);
            }
            if !stopping && cancelled() {
                stopping = true;
                match &running {
                    Some(running) => running.cancel(),
                    // SAFETY: cancels the one download this thread started on the device.
                    None => unsafe {
                        if let Ok(open) = self.open() {
                            open.camera.cancelDownload();
                        }
                    },
                }
            }
        };
        if stopping {
            return Err(DeviceError::Cancelled);
        }
        let saved = saved.map_err(|error| self.unavailable(error))?;
        // The framework names the file itself when the name asked for is taken.
        if let Some(saved) = saved.filter(|saved| saved != name) {
            fs::rename(Path::new(folder).join(saved), to).map_err(|error| DeviceError::Io {
                kind: error.kind(),
                message: error.to_string(),
            })?;
        }
        progress(length, length);
        Ok(())
    }
}

/// Sets the flag when dropped, so a panicking worker still ends the run loop below.
struct Finished<'a>(&'a AtomicBool);

impl Drop for Finished<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

pub(crate) fn with_main_loop<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    if MainThreadMarker::new().is_none() {
        return work();
    }
    let finished = AtomicBool::new(false);
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let _finished = Finished(&finished);
            work()
        });
        // The main dispatch queue and the framework's delegate messages are served by the main
        // run loop, run here a slice at a time until the work is done.
        let run_loop = NSRunLoop::mainRunLoop();
        while !finished.load(Ordering::SeqCst) {
            run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
        }
        worker.join().unwrap_or_else(|panic| resume_unwind(panic))
    })
}
