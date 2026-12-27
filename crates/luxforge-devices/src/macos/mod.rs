//! macOS: ImageCaptureCore.
//!
//! ImageCaptureCore belongs to the main thread. It calls its delegates there, and its own calls
//! wait for the main thread (`ICPerformBlockOnMainThreadAndWaitUntilDone`), so a browser driven
//! from another thread while the main thread is busy never answers. So:
//!
//! - Every ImageCaptureCore object lives in [`MAIN`], a main-thread-only table, and every message
//!   to one is sent from a block on the main dispatch queue. No platform object crosses a thread.
//! - Each device's thread ([`MacSession`]) queues such a block and waits for its answer through
//!   the device's [`Link`]. Completion blocks, which ImageCaptureCore runs on a queue of its
//!   choosing, hand their bytes to the link. The main thread never waits for a device thread.
//! - The camera's catalog arrives over seconds to minutes. Files are described as the delegate
//!   reports them, at most [`DESCRIBE`] to a block, so the main thread is held for about a
//!   millisecond at a time and no item is described twice while the catalog grows; the device's
//!   thread answers a partial listing from those descriptions, which are plain data in the link,
//!   without the main thread. Once the catalog is complete each listing reads the platform's own
//!   list, again [`DESCRIBE`] items to a block.
//! - A disconnected device, or the port shutting down, severs the link: every answer waited for
//!   is [`DeviceError::Unavailable`] at once.
//!
//! The browser looks only for locally connected cameras (USB; no network or shared cameras).
//! Each camera is asked for its original assets (`ICMediaPresentationOriginalAssets`), so a
//! phone's HEIC originals are not converted, and is told not to fetch thumbnails or metadata for
//! every item on its own. Nothing here deletes, renames, uploads or sends a PTP command.
mod link;
mod usb;

use crate::{
    DeviceError, DeviceFile, DeviceId, DeviceInfo, DeviceKind, DeviceLink, Listing,
    queue::Ticket,
    registry::{Registry, Session},
};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use link::{Catalog, Link};
use objc2::{
    AllocAnyThread, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_core_foundation::{CFRunLoop, kCFRunLoopDefaultMode};
use objc2_foundation::{
    NSArray, NSData, NSDate, NSDictionary, NSError, NSObject, NSObjectProtocol, NSString, NSURL,
};
use objc2_image_capture_core::{
    ICCameraDevice, ICCameraDeviceDelegate, ICCameraFile, ICCameraItem, ICDevice, ICDeviceBrowser,
    ICDeviceBrowserDelegate, ICDeviceDelegate, ICDeviceLocationTypeMask, ICDeviceTypeMask,
    ICDownloadsDirectoryURL, ICMediaPresentation, ICSaveAsFilename, ICTransportTypeMassStorage,
};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    ffi::c_void,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::Ordering,
        mpsc::{RecvTimeoutError, sync_channel},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const SUPPORTED: bool = true;

/// The most items one block on the main queue describes. 2,587 items took 16 ms in one block on
/// the owner's M4, so this is under a millisecond.
const DESCRIBE: usize = 128;
/// How long a device thread waits, after the session opens, for the platform to report a file or
/// complete the catalog. The wait ends at once when the device leaves or locks, and nothing asks
/// again after it gives up, so it is long.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// How long a device thread waits for one answer (a range, a thumbnail, the listing). A 4 MiB
/// range took about 150 ms on the owner's camera.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
/// How often a waiting download looks at its cancellation and progress.
const DOWNLOAD_POLL: Duration = Duration::from_millis(100);
/// ImageCaptureCore's code for a device that does not support a request (`ICReturnCode`'s
/// legacy `DeviceUnsupportedErr`), taken to mean it does not answer part reads.
const UNSUPPORTED: isize = -9918;
/// The identifiers are salted with the backend's name.
const BACKEND: &str = "imagecapturecore";

/// The links of the devices connected now, shared with the port so it can sever them from any
/// thread when it shuts down.
type Links = Arc<Mutex<HashMap<DeviceId, Arc<Link>>>>;

/// A connected camera, on the main thread.
struct MainDevice {
    camera: Retained<ICCameraDevice>,
    _delegate: Retained<CameraDelegate>,
    link: Arc<Link>,
    /// The files reported so far, or of the last complete listing, by path.
    files: HashMap<String, Retained<ICCameraFile>>,
    /// Each of those files' path, by its item's address, which `files` keeps alive.
    paths: HashMap<usize, String>,
    /// Items the platform reported that are still to be described, and whether a block that
    /// describes them is queued.
    arriving: VecDeque<Retained<ICCameraItem>>,
    describing: bool,
    /// The complete listing being read, a block at a time.
    relisting: Option<Relisting>,
    /// The download in progress, to cancel.
    download: Option<Retained<objc2_foundation::NSProgress>>,
}

/// A complete listing part-way through: what is left of the platform's list, and the files found.
#[derive(Default)]
struct Relisting {
    items: VecDeque<Retained<ICCameraItem>>,
    files: HashMap<String, Retained<ICCameraFile>>,
    paths: HashMap<usize, String>,
}

#[derive(Default)]
struct Main {
    browser: Option<(Retained<ICDeviceBrowser>, Retained<BrowserDelegate>)>,
    registry: Weak<Registry>,
    links: Links,
    devices: HashMap<DeviceId, MainDevice>,
    /// Which device an `ICDevice` is, by its address.
    ids: HashMap<usize, DeviceId>,
}

thread_local! {
    /// ImageCaptureCore's objects. Only blocks run on the main queue touch it.
    static MAIN: RefCell<Main> = RefCell::default();
}

fn on_main(work: impl FnOnce(&mut Main) + Send + 'static) {
    DispatchQueue::main().exec_async(move || MAIN.with(|main| work(&mut main.borrow_mut())));
}

/// Work made on the main thread and run there, carried through the main queue.
struct MainOnly<T>(T);

// SAFETY: a `MainOnly` is made on the main thread and only ever run by a block on the main
// queue, so what it holds never leaves that thread.
unsafe impl<T> Send for MainOnly<T> {}

impl<T: FnOnce(&mut Main)> MainOnly<T> {
    fn run(self, main: &mut Main) {
        (self.0)(main);
    }
}

/// A delegate's call, which ImageCaptureCore makes on the main thread: at once when nothing of
/// ours is running, and from the main queue's next block when the platform calls back from
/// inside a call of ours (stopping the browser or closing a session reports removals before it
/// returns), since the state is then already borrowed.
fn from_platform(device: &ICDevice, work: impl FnOnce(&mut Main, &ICDevice) + 'static) {
    MAIN.with(|main| match main.try_borrow_mut() {
        Ok(mut main) => work(&mut main, device),
        Err(_) => {
            let device = device.retain();
            let later = MainOnly(move |main: &mut Main| work(main, &device));
            DispatchQueue::main()
                .exec_async(move || MAIN.with(|main| later.run(&mut main.borrow_mut())));
        }
    });
}

fn address(device: &ICDevice) -> usize {
    std::ptr::from_ref(device) as usize
}

fn item_address(item: &ICCameraItem) -> usize {
    std::ptr::from_ref(item) as usize
}

fn text(string: Option<Retained<NSString>>) -> Option<String> {
    string.map(|s| s.to_string()).filter(|s| !s.is_empty())
}

fn time(date: Option<Retained<NSDate>>) -> Option<SystemTime> {
    let seconds = date?.timeIntervalSince1970();
    // A real camera can report a date no `Duration` holds (the X100VI does for some items), so
    // the conversion is the checked one: such a date is no date.
    let since = Duration::try_from_secs_f64(seconds).ok()?;
    UNIX_EPOCH.checked_add(since)
}

/// An error as the port reports it: by domain and code only, since ImageCaptureCore's
/// descriptions can name files.
fn platform_error(error: &NSError) -> DeviceError {
    let code = error.code();
    match code {
        // ICReturnCodeDeviceConnection and ICLegacyReturnCode's device errors: the device went
        // away or its session ended.
        -21350..=-21344 | -9902 | -9901 | -9921 => DeviceError::Unavailable,
        _ => DeviceError::Platform(format!("{} {code}", error.domain())),
    }
}

impl Main {
    fn start(&mut self, registry: Weak<Registry>, links: Links) {
        self.registry = registry;
        self.links = links;
        // SAFETY: the delegate is an NSObject subclass with no ivars, initialized with `init`.
        let delegate: Retained<BrowserDelegate> =
            unsafe { msg_send![BrowserDelegate::alloc(), init] };
        // SAFETY: on the main thread, as ImageCaptureCore requires. The browser keeps a weak
        // reference to its delegate, which `self.browser` keeps alive until `stop`.
        let browser = unsafe {
            let browser = ICDeviceBrowser::new();
            browser.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            browser.setBrowsedDeviceTypeMask(ICDeviceTypeMask(
                ICDeviceTypeMask::Camera.0 | ICDeviceLocationTypeMask::Local.0,
            ));
            browser.start();
            browser
        };
        self.browser = Some((browser, delegate));
    }

    fn stop(&mut self) {
        if let Some((browser, _delegate)) = self.browser.take() {
            // SAFETY: on the main thread; the browser and its delegate are alive.
            unsafe {
                browser.stop();
                browser.setDelegate(None);
            }
        }
        let ids: Vec<DeviceId> = self.devices.keys().copied().collect();
        for id in ids {
            self.remove(id);
        }
    }

    fn add(&mut self, device: &ICDevice) {
        let Some(camera) = device.downcast_ref::<ICCameraDevice>() else {
            return;
        };
        if self.ids.contains_key(&address(device)) {
            return;
        }
        // A card in a reader mounts as a volume and is a card source already; read through the
        // camera service it is several times slower than its files are, and the service's own
        // cataloguing competes with whoever else reads the card. It is never opened.
        // SAFETY: property reads on a live device, on the main thread.
        let mounted = unsafe {
            text(camera.mountPoint()).is_some()
                || device.transportType().is_some_and(|transport| {
                    transport.to_string() == ICTransportTypeMassStorage.to_string()
                })
        };
        if mounted {
            return;
        }
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        // SAFETY (this block): property reads and setters on a live device, on the main thread.
        let (info, locked, location) = unsafe {
            let persistent = text(device.persistentIDString())
                .or_else(|| text(device.UUIDString()))
                .unwrap_or_default();
            let name = text(device.name()).unwrap_or_else(|| "Camera".to_owned());
            let product = text(device.productKind()).unwrap_or_default();
            let locked = camera.isAccessRestrictedAppleDevice();
            let phone = locked
                || ["iPhone", "iPad", "iPod"]
                    .iter()
                    .any(|p| product.contains(p));
            let info = DeviceInfo {
                id: DeviceId::derive(BACKEND, &persistent),
                name,
                kind: if phone {
                    DeviceKind::Phone
                } else {
                    DeviceKind::Camera
                },
            };
            (info, locked, device.usbLocationID())
        };
        let id = info.id;
        if self.devices.contains_key(&id) {
            return;
        }
        let link = Link::new(locked);
        let delegate = CameraDelegate::new(id);
        // SAFETY: on the main thread. The device keeps a weak reference to its delegate, which
        // `MainDevice` keeps alive until the device is removed.
        unsafe {
            camera.setMediaPresentation(ICMediaPresentation::OriginalAssets);
            device.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            device.requestOpenSession();
        }
        self.ids.insert(address(device), id);
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, link.clone());
        self.devices.insert(
            id,
            MainDevice {
                camera: camera.retain(),
                _delegate: delegate,
                link: link.clone(),
                files: HashMap::new(),
                paths: HashMap::new(),
                arriving: VecDeque::new(),
                describing: false,
                relisting: None,
                download: None,
            },
        );
        registry.connect(info, locked, move || {
            Box::new(MacSession { id, link, location })
        });
    }

    fn id(&self, device: &ICDevice) -> Option<DeviceId> {
        self.ids.get(&address(device)).copied()
    }

    fn remove(&mut self, id: DeviceId) {
        let Some(device) = self.devices.remove(&id) else {
            return;
        };
        self.ids.retain(|_, known| *known != id);
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        device.link.sever();
        // SAFETY: on the main thread; the device is alive. Closing a session sends nothing to
        // the device's storage.
        unsafe {
            if device.camera.hasOpenSession() {
                device.camera.requestCloseSession();
            }
            device.camera.setDelegate(None);
        }
        if let Some(registry) = self.registry.upgrade() {
            registry.disconnect(id);
        }
    }

    fn set_locked(&mut self, device: &ICDevice, locked: bool) {
        let Some(id) = self.id(device) else {
            return;
        };
        let Some(main) = self.devices.get_mut(&id) else {
            return;
        };
        main.link.locked.store(locked, Ordering::SeqCst);
        if !locked {
            // What the platform reports from here on is a new listing.
            main.files.clear();
            main.paths.clear();
            main.link.set_catalog(Catalog::Opening);
            // SAFETY: on the main thread; the device is alive.
            unsafe {
                if !main.camera.hasOpenSession() {
                    main.camera.requestOpenSession();
                }
            }
        }
        if let Some(registry) = self.registry.upgrade() {
            registry.set_locked(id, locked);
        }
    }

    fn catalog(&self, device: &ICDevice, catalog: Catalog) {
        if let Some(main) = self.id(device).and_then(|id| self.devices.get(&id)) {
            main.link.set_catalog(catalog);
        }
    }

    /// The platform finished the device's catalog: what is still to be described is in its own
    /// list, which the device's thread reads next.
    fn catalogued(&mut self, device: &ICDevice) {
        let Some(id) = self.id(device) else {
            return;
        };
        let Some(main) = self.devices.get_mut(&id) else {
            return;
        };
        main.arriving = VecDeque::new();
        main.link.set_catalog(Catalog::Complete);
        let files = main.files.len();
        if let Some(registry) = self.registry.upgrade() {
            registry.grown(id, files, true);
        }
    }

    /// The platform reported items while it reads the card: they are described in blocks of their
    /// own. Items reported after the catalog completed are found by the next listing.
    fn items_added(&mut self, device: &ICDevice, items: &NSArray<ICCameraItem>) {
        let Some(id) = self.id(device) else {
            return;
        };
        let Some(main) = self.devices.get_mut(&id) else {
            return;
        };
        if !main.link.arriving() {
            return;
        }
        main.arriving.extend(items.iter());
        if !main.arriving.is_empty() && !std::mem::replace(&mut main.describing, true) {
            on_main(move |main| main.describe_arrived(id));
        }
    }

    /// Describe the next [`DESCRIBE`] items reported, and queue another block for the rest.
    fn describe_arrived(&mut self, id: DeviceId) {
        let Some(device) = self.devices.get_mut(&id) else {
            return;
        };
        let mut described = Vec::new();
        for _ in 0..DESCRIBE {
            let Some(item) = device.arriving.pop_front() else {
                break;
            };
            described.extend(keep(item, &mut device.files, &mut device.paths));
        }
        device.describing = !device.arriving.is_empty();
        let again = device.describing;
        if !described.is_empty() && device.link.arriving() {
            let files = device.link.report(described);
            if let Some(registry) = self.registry.upgrade() {
                registry.grown(id, files, false);
            }
        }
        if again {
            on_main(move |main| main.describe_arrived(id));
        }
    }

    /// The platform says items are gone: they are no longer listed or read.
    fn items_removed(&mut self, device: &ICDevice, items: &NSArray<ICCameraItem>) {
        let Some(id) = self.id(device) else {
            return;
        };
        let Some(main) = self.devices.get_mut(&id) else {
            return;
        };
        let gone: std::collections::HashSet<usize> =
            items.iter().map(|item| item_address(&item)).collect();
        main.arriving
            .retain(|item| !gone.contains(&item_address(item)));
        let mut left = None;
        for address in gone {
            if let Some(path) = main.paths.remove(&address) {
                main.files.remove(&path);
                left = Some(main.link.retract(&path));
            }
        }
        if let Some(files) = left.filter(|_| main.link.arriving())
            && let Some(registry) = self.registry.upgrade()
        {
            registry.grown(id, files, false);
        }
    }

    /// Begin reading the device's complete list, which [`Main::list_more`] describes.
    fn list(&mut self, id: DeviceId) -> Result<(), DeviceError> {
        let device = self.devices.get_mut(&id).ok_or(DeviceError::Unavailable)?;
        // SAFETY: on the main thread; the device is alive.
        let items = unsafe { device.camera.mediaFiles() }.unwrap_or_else(NSArray::new);
        device.relisting = Some(Relisting {
            items: items.iter().collect(),
            ..Relisting::default()
        });
        Ok(())
    }

    /// Describe the next [`DESCRIBE`] items of the list begun, and whether they were the last: then
    /// its files are the ones later requests name by path.
    fn list_more(&mut self, id: DeviceId) -> Result<(Vec<DeviceFile>, bool), DeviceError> {
        let device = self.devices.get_mut(&id).ok_or(DeviceError::Unavailable)?;
        let relisting = device.relisting.as_mut().ok_or(DeviceError::Unavailable)?;
        let mut described = Vec::with_capacity(DESCRIBE.min(relisting.items.len()));
        for _ in 0..DESCRIBE {
            let Some(item) = relisting.items.pop_front() else {
                break;
            };
            described.extend(keep(item, &mut relisting.files, &mut relisting.paths));
        }
        let done = relisting.items.is_empty();
        if done && let Some(relisted) = device.relisting.take() {
            device.files = relisted.files;
            device.paths = relisted.paths;
        }
        Ok((described, done))
    }

    fn file(&self, id: DeviceId, path: &str) -> Result<Retained<ICCameraFile>, DeviceError> {
        let device = self.devices.get(&id).ok_or(DeviceError::Unavailable)?;
        device.files.get(path).cloned().ok_or(DeviceError::NotFound)
    }
}

/// Describe `item` and keep it by its path, unless it is no file or one of that path is kept.
fn keep(
    item: Retained<ICCameraItem>,
    files: &mut HashMap<String, Retained<ICCameraFile>>,
    paths: &mut HashMap<usize, String>,
) -> Option<DeviceFile> {
    let address = item_address(&item);
    let file = item.downcast::<ICCameraFile>().ok()?;
    let entry = describe(&file);
    let path = entry.path();
    if files.contains_key(&path) {
        return None;
    }
    paths.insert(address, path.clone());
    files.insert(path, file);
    Some(entry)
}

/// The folders above an item, from the device's root.
fn folder(item: &ICCameraItem) -> String {
    let mut names = Vec::new();
    // SAFETY: property reads on a live item, on the main thread.
    let mut parent = unsafe { item.parentFolder() };
    while let Some(folder) = parent {
        // SAFETY: as above.
        unsafe {
            if let Some(name) = text(folder.name()) {
                names.push(name);
            }
            parent = folder.parentFolder();
        }
    }
    names.reverse();
    names.join("/")
}

fn describe(file: &ICCameraFile) -> DeviceFile {
    // SAFETY: property reads on a live file, on the main thread.
    unsafe {
        let positive = |value: isize| u32::try_from(value).ok().filter(|v| *v > 0);
        let orientation = u8::try_from(file.orientation().0)
            .ok()
            .filter(|o| (1..=8).contains(o));
        DeviceFile {
            name: text(file.name()).unwrap_or_default(),
            folder: folder(file),
            length: u64::try_from(file.fileSize()).unwrap_or(0),
            created: time(file.fileCreationDate()).or_else(|| time(file.creationDate())),
            modified: time(file.fileModificationDate()).or_else(|| time(file.modificationDate())),
            width: positive(file.width()),
            height: positive(file.height()),
            orientation,
            raw: file.isRaw(),
            raw_pair: file.pairedRawImage().map(|raw| {
                let name = text(raw.name()).unwrap_or_default();
                let folder = folder(&raw);
                if folder.is_empty() {
                    name
                } else {
                    format!("{folder}/{name}")
                }
            }),
        }
    }
}

/// A completion block's single answer, from whichever queue ImageCaptureCore runs it on.
fn once<T>(responder: link::Responder) -> impl Fn(Result<T, DeviceError>)
where
    T: Send + 'static,
{
    let slot = Mutex::new(Some(responder));
    move |answer| {
        if let Some(responder) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
            responder.send(answer);
        }
    }
}

/// The answer an `NSData` completion block gives.
fn data_answer(data: *mut NSData, error: *mut NSError) -> Result<Vec<u8>, DeviceError> {
    // SAFETY: ImageCaptureCore passes either null or a valid object for the block's duration.
    unsafe {
        if let Some(error) = error.as_ref() {
            return Err(platform_error(error));
        }
        data.as_ref()
            .map(NSData::to_vec)
            .ok_or_else(|| DeviceError::Platform("no data".into()))
    }
}

/// A device's session, on the device's thread.
struct MacSession {
    id: DeviceId,
    link: Arc<Link>,
    /// Where on USB the device is, 0 when it is not.
    location: i32,
}

impl MacSession {
    /// Run `work` on the main thread with a responder, and wait for its answer.
    fn ask<T: Send + 'static>(
        &self,
        timeout: Duration,
        work: impl FnOnce(&mut Main, link::Responder) + Send + 'static,
    ) -> Result<T, DeviceError> {
        if self.link.locked() {
            return Err(DeviceError::Locked);
        }
        answered(&self.send(work)?, timeout)
    }

    /// Run `work` on the main thread with a responder, whose answer the waiter waits for.
    fn send(
        &self,
        work: impl FnOnce(&mut Main, link::Responder) + Send + 'static,
    ) -> Result<link::Waiter, DeviceError> {
        let (responder, waiter) = self.link.expect()?;
        on_main(move |main| work(main, responder));
        Ok(waiter)
    }

    /// Ask for `length` bytes of the file at `path` from `offset`.
    fn ask_read(&self, path: &str, offset: u64, length: u64) -> Result<link::Waiter, DeviceError> {
        if self.link.locked() {
            return Err(DeviceError::Locked);
        }
        let id = self.id;
        let path = path.to_owned();
        let offset = libc::off_t::try_from(offset).map_err(|_| DeviceError::OutOfRange)?;
        let length = libc::off_t::try_from(length).map_err(|_| DeviceError::TooLarge)?;
        self.send(move |main, responder| {
            let file = match main.file(id, &path) {
                Ok(file) => file,
                Err(error) => return responder.send::<Vec<u8>>(Err(error)),
            };
            let answer = once(responder);
            let block = RcBlock::new(move |data: *mut NSData, error: *mut NSError| {
                // SAFETY: ImageCaptureCore passes null or a valid error for the block's
                // duration.
                let unsupported =
                    unsafe { error.as_ref() }.is_some_and(|e| e.code() == UNSUPPORTED);
                answer(if unsupported {
                    Err(DeviceError::NoPartReads)
                } else {
                    data_answer(data, error)
                });
            });
            // SAFETY: on the main thread; the file is alive and the block is copied by the
            // callee. The offset and length lie within the file's listed length.
            unsafe { file.requestReadDataAtOffset_length_completion(offset, length, &block) };
        })
    }
}

/// The answer `waiter` waits for, or that none came within `timeout`.
fn answered<T: 'static>(waiter: &link::Waiter, timeout: Duration) -> Result<T, DeviceError> {
    waiter.wait(timeout).unwrap_or_else(|| {
        Err(DeviceError::Platform(
            "the device did not answer in time".into(),
        ))
    })
}

impl Session for MacSession {
    fn link(&self) -> Option<DeviceLink> {
        usb::link(self.location)
    }

    fn read_ranges(
        &mut self,
        path: &str,
        total: u64,
        chunk: u64,
        in_flight: usize,
        take: &mut dyn FnMut(Vec<u8>),
    ) -> Result<(), DeviceError> {
        let mut asked = VecDeque::new();
        let mut at = 0;
        while at < total || !asked.is_empty() {
            while at < total && asked.len() < in_flight {
                let length = chunk.min(total - at);
                asked.push_back(self.ask_read(path, at, length)?);
                at += length;
            }
            if let Some(waiter) = asked.pop_front() {
                take(answered(&waiter, ANSWER_TIMEOUT)?);
            }
        }
        Ok(())
    }

    fn list(&mut self) -> Result<Listing, DeviceError> {
        while !self.link.wait_for_files(CATALOG_TIMEOUT)? {
            let files = self.link.reported();
            // None are left when the catalog completed or the platform took them back in between.
            if !files.is_empty() {
                return Ok(Listing {
                    files,
                    complete: false,
                });
            }
        }
        let id = self.id;
        // The answer's type is named: left to inference it is the never type, which no answer is.
        self.ask::<()>(ANSWER_TIMEOUT, move |main, responder| {
            responder.send(main.list(id));
        })?;
        let mut files = Vec::new();
        loop {
            let (more, done): (Vec<DeviceFile>, bool) =
                self.ask(ANSWER_TIMEOUT, move |main, responder| {
                    responder.send(main.list_more(id));
                })?;
            files.extend(more);
            if done {
                return Ok(Listing {
                    files,
                    complete: true,
                });
            }
        }
    }

    fn part_reads(&self) -> bool {
        self.link.part_reads.load(Ordering::SeqCst)
    }

    fn read(&mut self, path: &str, offset: u64, length: u64) -> Result<Vec<u8>, DeviceError> {
        let answer = answered(&self.ask_read(path, offset, length)?, ANSWER_TIMEOUT);
        if answer == Err(DeviceError::NoPartReads) {
            self.link.part_reads.store(false, Ordering::SeqCst);
        }
        answer
    }

    fn thumbnail(&mut self, path: &str) -> Result<Vec<u8>, DeviceError> {
        let id = self.id;
        let path = path.to_owned();
        self.ask(ANSWER_TIMEOUT, move |main, responder| {
            let file = match main.file(id, &path) {
                Ok(file) => file,
                Err(error) => return responder.send::<Vec<u8>>(Err(error)),
            };
            let answer = once(responder);
            let block = RcBlock::new(move |data: *mut NSData, error: *mut NSError| {
                answer(data_answer(data, error));
            });
            // SAFETY: on the main thread; the file is alive and the block is copied by the
            // callee. No options: the device's own thumbnail.
            unsafe { file.requestThumbnailDataWithOptions_completion(None, &block) };
        })
    }

    fn download(&mut self, path: &str, to: &Path, ticket: &Ticket) -> Result<(), DeviceError> {
        let id = self.id;
        let path = path.to_owned();
        let folder = to
            .parent()
            .ok_or(DeviceError::NotFound)?
            .to_string_lossy()
            .into_owned();
        let name = to
            .file_name()
            .ok_or(DeviceError::NotFound)?
            .to_string_lossy()
            .into_owned();
        if self.link.locked() {
            return Err(DeviceError::Locked);
        }
        let (responder, waiter) = self.link.expect()?;
        on_main(move |main| {
            let file = match main.file(id, &path) {
                Ok(file) => file,
                Err(error) => return responder.send::<()>(Err(error)),
            };
            let answer = once(responder);
            let block = RcBlock::new(move |_name: *mut NSString, error: *mut NSError| {
                // SAFETY: ImageCaptureCore passes null or a valid error for the block's
                // duration.
                answer(match unsafe { error.as_ref() } {
                    Some(error) => Err(platform_error(error)),
                    None => Ok(()),
                });
            });
            let directory = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&folder), true);
            let save_as = NSString::from_str(&name);
            // SAFETY: the option keys are ImageCaptureCore's own constants.
            let keys = unsafe { [ICDownloadsDirectoryURL, ICSaveAsFilename] };
            let values: [&AnyObject; 2] = [&directory, &save_as];
            let options = NSDictionary::from_slices(&keys, &values);
            // SAFETY: on the main thread; the file is alive, the options are a dictionary of
            // ImageCaptureCore's download keys (no overwrite, no delete) and the block is copied
            // by the callee.
            let progress =
                unsafe { file.requestDownloadWithOptions_completion(Some(&options), &block) };
            if let Some(device) = main.devices.get_mut(&id) {
                device.download = progress;
            }
        });
        let mut cancelled = false;
        let answer = loop {
            if let Some(answer) = waiter.wait::<()>(DOWNLOAD_POLL) {
                break answer;
            }
            if let Ok(meta) = std::fs::metadata(to) {
                ticket.set_progress(meta.len());
            }
            if ticket.cancelled() && !cancelled {
                cancelled = true;
                on_main(move |main| {
                    if let Some(progress) =
                        main.devices.get_mut(&id).and_then(|d| d.download.take())
                    {
                        progress.cancel();
                    }
                });
            }
        };
        on_main(move |main| {
            if let Some(device) = main.devices.get_mut(&id) {
                device.download = None;
            }
        });
        if cancelled {
            Err(DeviceError::Cancelled)
        } else {
            answer
        }
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The class holds no ivars; the browser
    // calls it on the main thread.
    #[unsafe(super = NSObject)]
    #[name = "LuxforgeDeviceBrowserDelegate"]
    struct BrowserDelegate;

    unsafe impl NSObjectProtocol for BrowserDelegate {}

    // SAFETY (every method): the selectors and signatures are `ICDeviceBrowserDelegate`'s.
    unsafe impl ICDeviceBrowserDelegate for BrowserDelegate {
        #[unsafe(method(deviceBrowser:didAddDevice:moreComing:))]
        fn added(&self, _browser: &ICDeviceBrowser, device: &ICDevice, _more: bool) {
            from_platform(device, |main, device| main.add(device));
        }

        #[unsafe(method(deviceBrowser:didRemoveDevice:moreGoing:))]
        fn removed(&self, _browser: &ICDeviceBrowser, device: &ICDevice, _more: bool) {
            from_platform(device, |main, device| {
                if let Some(id) = main.id(device) {
                    main.remove(id);
                }
            });
        }
    }
);

/// The device a camera delegate speaks for.
struct CameraIvars {
    _id: DeviceId,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The ivars are plain data; the device
    // calls its delegate on the main thread.
    #[unsafe(super = NSObject)]
    #[name = "LuxforgeCameraDelegate"]
    #[ivars = CameraIvars]
    struct CameraDelegate;

    unsafe impl NSObjectProtocol for CameraDelegate {}

    // SAFETY (every method): the selectors and signatures are `ICDeviceDelegate`'s.
    unsafe impl ICDeviceDelegate for CameraDelegate {
        #[unsafe(method(didRemoveDevice:))]
        fn removed(&self, device: &ICDevice) {
            from_platform(device, |main, device| {
                if let Some(id) = main.id(device) {
                    main.remove(id);
                }
            });
        }

        #[unsafe(method(device:didOpenSessionWithError:))]
        fn opened(&self, device: &ICDevice, error: Option<&NSError>) {
            if let Some(error) = error {
                let error = platform_error(error);
                from_platform(device, |main, device| {
                    main.catalog(device, Catalog::Failed(error));
                });
            }
        }

        #[unsafe(method(device:didCloseSessionWithError:))]
        fn closed(&self, device: &ICDevice, _error: Option<&NSError>) {
            from_platform(device, |main, device| {
                main.catalog(device, Catalog::Failed(DeviceError::Unavailable));
            });
        }
    }

    // SAFETY (every method): the selectors and signatures are `ICCameraDeviceDelegate`'s.
    unsafe impl ICCameraDeviceDelegate for CameraDelegate {
        #[unsafe(method(cameraDevice:didAddItems:))]
        fn items_added(&self, camera: &ICCameraDevice, items: &NSArray<ICCameraItem>) {
            let items = items.retain();
            from_platform(camera, move |main, device| main.items_added(device, &items));
        }

        #[unsafe(method(cameraDevice:didRemoveItems:))]
        fn items_removed(&self, camera: &ICCameraDevice, items: &NSArray<ICCameraItem>) {
            let items = items.retain();
            from_platform(camera, move |main, device| main.items_removed(device, &items));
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
        fn renamed(&self, _camera: &ICCameraDevice, _items: &NSArray<ICCameraItem>) {}

        #[unsafe(method(cameraDeviceDidChangeCapability:))]
        fn capability(&self, _camera: &ICCameraDevice) {}

        #[unsafe(method(cameraDevice:didReceivePTPEvent:))]
        fn ptp_event(&self, _camera: &ICCameraDevice, _event: &NSData) {}

        #[unsafe(method(deviceDidBecomeReadyWithCompleteContentCatalog:))]
        fn catalogued(&self, camera: &ICCameraDevice) {
            from_platform(camera, |main, device| main.catalogued(device));
        }

        #[unsafe(method(cameraDeviceDidRemoveAccessRestriction:))]
        fn unlocked(&self, device: &ICDevice) {
            from_platform(device, |main, device| main.set_locked(device, false));
        }

        #[unsafe(method(cameraDeviceDidEnableAccessRestriction:))]
        fn locked(&self, device: &ICDevice) {
            from_platform(device, |main, device| main.set_locked(device, true));
        }

        #[unsafe(method(cameraDevice:shouldGetThumbnailOfItem:))]
        fn should_get_thumbnail(&self, _camera: &ICCameraDevice, _item: &ICCameraItem) -> bool {
            // Asked as each queued thumbnail request is about to run, and `false` cancels it
            // (`ICReturnThumbnailCanceled`). Only a request of ours queues one, never the
            // catalog, so every one is wanted.
            true
        }

        #[unsafe(method(cameraDevice:shouldGetMetadataOfItem:))]
        fn should_get_metadata(&self, _camera: &ICCameraDevice, _item: &ICCameraItem) -> bool {
            false
        }
    }

    impl CameraDelegate {
        // SAFETY: the selector is `ICCameraDeviceDelegate`'s; the thumbnail, a `CGImageRef`, is
        // taken as an untyped pointer and never read (no thumbnails are asked for).
        #[unsafe(method(cameraDevice:didReceiveThumbnail:forItem:error:))]
        fn thumbnail(
            &self,
            _camera: &ICCameraDevice,
            _thumbnail: *const c_void,
            _item: &ICCameraItem,
            _error: *mut NSError,
        ) {
        }
    }
);

impl CameraDelegate {
    fn new(id: DeviceId) -> Retained<Self> {
        let this = Self::alloc().set_ivars(CameraIvars { _id: id });
        // SAFETY: NSObject's initializer, on a freshly allocated instance with its ivars set.
        unsafe { msg_send![super(this), init] }
    }
}

/// The platform half of [`crate::Devices`]: the browser on the main thread.
pub(crate) struct Backend {
    links: Links,
}

impl Backend {
    pub(crate) fn start(registry: &Arc<Registry>) -> Self {
        let links = Links::default();
        let weak = Arc::downgrade(registry);
        let shared = links.clone();
        on_main(move |main| main.start(weak, shared));
        Self { links }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // Free every device thread waiting on the main thread now, wherever this runs; the
        // browser itself stops on the main thread when it next runs.
        for link in self
            .links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            link.sever();
        }
        on_main(Main::stop);
    }
}

/// The wait of a block sent to the main queue now, unless it is the main thread asking.
pub(crate) fn main_thread_delay(limit: Duration) -> Option<Duration> {
    // SAFETY: `pthread_main_np` only reads the calling thread's identity.
    if unsafe { libc::pthread_main_np() } == 1 {
        return None;
    }
    let (sender, receiver) = sync_channel(1);
    let sent = Instant::now();
    DispatchQueue::main().exec_async(move || {
        let _ = sender.send(sent.elapsed());
    });
    receiver.recv_timeout(limit).ok()
}

/// See [`crate::serve_main_thread`].
pub(crate) fn serve_main_thread<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    // SAFETY: `pthread_main_np` only reads the calling thread's identity.
    if unsafe { libc::pthread_main_np() } != 1 {
        return work();
    }
    std::thread::scope(|scope| {
        let (sender, receiver) = sync_channel(1);
        scope.spawn(move || {
            let answer = work();
            let _ = sender.send(answer);
            // Wake the main run loop so it notices at once.
            DispatchQueue::main().exec_async(|| {
                if let Some(run_loop) = CFRunLoop::current() {
                    run_loop.stop();
                }
            });
        });
        loop {
            match receiver.recv_timeout(Duration::ZERO) {
                Ok(answer) => return answer,
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("the work run beside the main thread panicked")
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            // SAFETY: reading the run loop mode constant CoreFoundation defines.
            let mode = unsafe { kCFRunLoopDefaultMode };
            CFRunLoop::run_in_mode(mode, 1.0, false);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The delegate classes register (in debug builds, objc2 checks each method's signature as it
    /// does) and answer the selectors ImageCaptureCore sends, without a device or the main thread.
    #[test]
    fn delegate_classes_match_their_protocols() {
        let camera = CameraDelegate::new(DeviceId::derive(BACKEND, "test"));
        // SAFETY: an ivar-less NSObject subclass, initialized with `init`.
        let browser: Retained<BrowserDelegate> =
            unsafe { msg_send![BrowserDelegate::alloc(), init] };
        assert!(
            camera.respondsToSelector(objc2::sel!(deviceDidBecomeReadyWithCompleteContentCatalog:))
        );
        assert!(camera.respondsToSelector(objc2::sel!(cameraDevice:didAddItems:)));
        assert!(camera.respondsToSelector(objc2::sel!(cameraDevice:didRemoveItems:)));
        assert!(camera.respondsToSelector(objc2::sel!(cameraDeviceDidEnableAccessRestriction:)));
        assert!(browser.respondsToSelector(objc2::sel!(deviceBrowser:didAddDevice:moreComing:)));
    }
}
