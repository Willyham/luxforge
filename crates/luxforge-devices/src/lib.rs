//! Cameras and phones connected by cable, read through one port
//! (`docs/design/connected-cameras.md`, "Reading from a device").
//!
//! A [`DevicePort`] reports the devices connected now ([`DevicePort::devices`]) and sends a
//! [`DeviceEvent`] when one connects, becomes ready, lists more files, locks, unlocks or
//! disconnects. Requests go to a [`Device`]:
//!
//! - [`Device::list`]: the files the device has reported, as the platform's catalog describes them
//!   ([`DeviceFile`]), and whether they are all of them ([`Listing`]).
//! - [`Device::progress`]: how far that listing has come, without asking the device.
//! - [`Device::read`]: a range of a file, at most [`MAX_READ`] bytes a call.
//! - [`Device::thumbnail`]: the thumbnail the device keeps for a file.
//! - [`Device::fetch`]: the whole file copied to a path, with progress and cancellation, leaving no
//!   partial file.
//!
//! [`DeviceStatus::part_reads`] says whether the device answers part reads; PTP makes them
//! optional. Without them only thumbnails and whole-file fetches work. [`DeviceStatus::link`] is the
//! USB link the device negotiated, and whether a better cable may make it faster.
//!
//! # Listing
//!
//! A platform can take minutes to list a full card, so a device is ready as soon as it has reported
//! its first files, and its listing grows from there ([`DeviceStatus::files`],
//! [`DeviceStatus::complete`]). Every request works for a file already reported; one not reported
//! yet is [`DeviceError::NotYetListed`]. [`DeviceEvent::Listing`] says that the listing grew, at
//! most once a device every [`GROWTH_INTERVAL`], and that it completed. Only a complete listing says
//! that a file is not on the device.
//!
//! # Threads
//!
//! Each device has one thread, which owns its session and serves its requests one at a time, the
//! most urgent [`Priority`] first. Callers queue requests without waiting: a request answers a
//! [`Pending`] at once, or [`DeviceError::Busy`] when the device's bounded queue
//! ([`QUEUE_CAPACITY`]) is full. A request whose [`Pending`] is cancelled or dropped leaves the
//! queue; a range already sent to the device completes. Events reach the caller's bounded channel
//! through one forwarding thread, so no backend callback waits on the receiver; a receiver that
//! falls more than [`EVENT_BACKLOG`] events behind gets [`DeviceEvent::Resync`] in their place.
//!
//! # Platforms
//!
//! - **macOS**: ImageCaptureCore, browsing locally connected cameras and phones, with media
//!   requested as the original assets. ImageCaptureCore runs on the main thread: it calls its
//!   delegates there and waits for the main thread inside its own calls. So every message to it
//!   is sent on the main dispatch queue, which must be serviced: the desktop's event loop does
//!   that, and a command-line tool runs its work through [`serve_main_thread`]. Delegate callbacks
//!   only copy what they report and hand it on; the device threads wait for the answers, and the
//!   main thread never waits for a device.
//! - **Linux and Windows**: no backend yet; [`DevicePort::supported`] is false and no device is
//!   reported.
//!
//! Nothing here deletes, renames, writes to or sends a command to a device; the port offers no
//! such operation.
//!
//! # Testing
//!
//! [`scripted::ScriptedDevices`] is a port of scripted in-memory devices with the same threads and
//! handles, for other crates' unit tests.
mod queue;
mod registry;
pub mod scripted;
mod types;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "macos"))]
mod unsupported;

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(target_os = "macos"))]
use unsupported as platform;

pub use queue::{Pending, QUEUE_CAPACITY};
pub use registry::{Device, EVENT_BACKLOG, GROWTH_INTERVAL};
pub use types::{
    DeviceError, DeviceEvent, DeviceFile, DeviceId, DeviceInfo, DeviceKind, DeviceLink,
    DeviceState, DeviceStatus, Listing, ListingProgress, MAX_READ, Priority, TimedTransfer,
    Transfer,
};

use registry::Registry;
use std::sync::{Arc, mpsc::SyncSender};

/// The connected devices: what the catalog's lanes read a device through.
pub trait DevicePort: Send + Sync {
    /// Whether this platform has a device backend. Where it does not, no device is ever reported.
    fn supported(&self) -> bool;
    /// The devices connected now, by name.
    fn devices(&self) -> Vec<DeviceStatus>;
    /// The handle to a connected device.
    fn device(&self, id: DeviceId) -> Option<Device>;
}

/// The platform's devices. Dropping it stops browsing and disconnects every device.
pub struct Devices {
    registry: Arc<Registry>,
    backend: Option<platform::Backend>,
}

impl Devices {
    /// Start browsing for devices, sending events to `events`. Devices already connected arrive
    /// as [`DeviceEvent::Connected`] events.
    pub fn start(events: SyncSender<DeviceEvent>) -> Self {
        let registry = Registry::new(events);
        let backend = platform::Backend::start(&registry);
        Self {
            registry,
            backend: Some(backend),
        }
    }
}

impl DevicePort for Devices {
    fn supported(&self) -> bool {
        platform::SUPPORTED
    }

    fn devices(&self) -> Vec<DeviceStatus> {
        self.registry.devices()
    }

    fn device(&self, id: DeviceId) -> Option<Device> {
        self.registry.device(id)
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        // Stop the platform first, so no device thread is left waiting on it.
        self.backend = None;
        self.registry.shut_down(true);
    }
}

/// Run `work` while the main thread serves the platform's main-thread work, and answer what it
/// answers. A command-line tool calls it from its main thread to use [`Devices`]; an application
/// whose main thread runs an event loop does not need it. On platforms with no main-thread
/// requirement, and when called from another thread, it runs `work` directly.
pub fn serve_main_thread<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    platform::serve_main_thread(work)
}

/// How long a block sent to the platform's main-thread queue now waits before it runs, or `None`
/// where there is no such queue, when called from the main thread itself, or when the block did
/// not run within `limit`. Device requests and their answers pass through that queue, so this is
/// what they cost whatever else runs there; a measuring tool samples it from another thread.
pub fn main_thread_delay(limit: std::time::Duration) -> Option<std::time::Duration> {
    platform::main_thread_delay(limit)
}
