//! Cameras and phones connected by cable on the owner (`docs/design/connected-cameras.md`): the
//! host's device port, what its notifications last said of each device, `device.list`, and the
//! listings a device connected or ready starts.
//!
//! - **Started with the disk.** The port starts, only while `sources.devices` is on and the host
//!   gave one, as a card's listing would: once the index lane runs or a client asks about the disk
//!   or the devices. Its notifications reach the owner through one forwarding thread and the
//!   owner's own channel; the owner never calls a device and never waits on one.
//! - **While a device reports its files.** The platform can take minutes to list a full card, so a
//!   device is readable from its first files on: browsed, refreshed and read, its root online. Its
//!   listing job follows the growing listing; one that ended before the listing did, to let other
//!   work in, is followed by another until the listing is complete, the job is cancelled or it
//!   fails.
//! - **From the notifications.** `device.list` answers what the port's events last reported: a
//!   device connected or ready is listed as an `index.refresh` job no request made, as a card
//!   mounted is; one disconnected, locked or failed has its root marked offline from that
//!   notification, while a read it fails ends its listing `source-unavailable` with what that
//!   committed. `Resync` reads the port's device list again. Every change wakes the clients as a
//!   volume mounted does.
use super::{Owner, Task, dispatch, start_refresh, unrequested};
use crate::{
    Error,
    api::{announce_once, methods::value, owner::Call, params::NoParams},
    catalog_types::{
        ConnectedDevice, ConnectedKind, ConnectedLink, ConnectedState, DeviceKey, DeviceList,
        DeviceSummary, HiddenItems, IndexReport, IndexSource,
    },
    device_source::PLATFORM_SUPPORTED,
    index::database,
};
use luxforge_devices::{
    Device, DeviceEvent, DeviceId, DeviceKind, DevicePort, DeviceState, DeviceStatus, EVENT_BACKLOG,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, mpsc::sync_channel},
};

/// The most camera bodies `device.list` names per device.
const MAX_DEVICE_CAMERAS: usize = 16;

/// What the owner knows of the connected devices, from the port's notifications.
#[derive(Default)]
pub(in crate::api::owner) struct DeviceTable {
    /// The host's port, once started.
    port: Option<Arc<dyn DevicePort>>,
    /// Whether the port was asked to start (or found no starter).
    started: bool,
    /// The devices connected now, in the order they connected.
    connected: Vec<Entry>,
    /// The name each device seen this session gave, kept after it leaves for its picks' volume.
    names: HashMap<DeviceKey, String>,
    /// What each device's last listing found: its files and its items of other kinds.
    listed: HashMap<DeviceKey, (Option<u32>, Option<u32>)>,
}

/// A connected device as its notifications last described it.
struct Entry {
    status: DeviceStatus,
    /// Whether its listing is to be followed to its end: until it completes, fails, or a person
    /// cancels it.
    follow: bool,
}

impl DeviceTable {
    /// The name the device `key` last gave, if it was seen this session.
    pub(in crate::api::owner) fn label(&self, key: DeviceKey) -> Option<String> {
        self.names.get(&key).cloned()
    }

    /// The device's name, or its id when it was not seen this session.
    pub(in crate::api::owner) fn name(&self, key: DeviceKey) -> String {
        self.label(key)
            .unwrap_or_else(|| format!("the device {key}"))
    }

    /// Whether the device `key` is connected now.
    pub(in crate::api::owner) fn connected(&self, key: DeviceKey) -> bool {
        self.entry(key).is_some()
    }

    /// Why the connected device `key` cannot be read now, when it cannot: locked, or not ready.
    pub(in crate::api::owner) fn unreadable(&self, key: DeviceKey) -> Option<String> {
        let entry = self.entry(key)?;
        if self.readable(key).is_some() {
            return None;
        }
        Some(match entry.status.state {
            DeviceState::Locked => format!(
                "{} is locked: unlock it, or trust this computer on it",
                entry.status.info.name
            ),
            DeviceState::Opening if self.has_session(key.0) => still_read(&entry.status.info.name),
            _ => format!("{} is not ready to be read", entry.status.info.name),
        })
    }

    /// Follow the growing listing of the device `key` to its end, or no longer.
    pub(super) fn follow(&mut self, key: DeviceKey, follow: bool) {
        if let Some(entry) = self.entry_mut(key.0) {
            entry.follow = follow;
        }
    }

    /// Take the port's own word for how far the device `id`'s listing has come: a notification is
    /// a hint, and may be older than what the port answers now.
    fn read_progress(&mut self, id: DeviceId) {
        let Some(progress) = (self.port.as_ref())
            .and_then(|port| port.device(id))
            .and_then(|device| device.progress().ok())
        else {
            return;
        };
        if let Some(entry) = self.entry_mut(id) {
            entry.status.files = progress.files;
            entry.status.complete = progress.complete;
        }
    }

    fn entry(&self, key: DeviceKey) -> Option<&Entry> {
        self.connected
            .iter()
            .find(|entry| entry.status.info.id == key.0)
    }

    fn entry_mut(&mut self, id: DeviceId) -> Option<&mut Entry> {
        self.connected
            .iter_mut()
            .find(|entry| entry.status.info.id == id)
    }

    /// The port's handle on the connected device `key`, ready to be read: a lookup in its
    /// registry, which asks the device nothing.
    pub(in crate::api::owner) fn readable(
        &self,
        key: DeviceKey,
    ) -> Option<(Device, String, Option<bool>)> {
        let entry = self
            .entry(key)
            .filter(|entry| entry.status.state == DeviceState::Ready)?;
        let device = self.port.as_ref()?.device(key.0)?;
        Some((
            device,
            entry.status.info.name.clone(),
            entry.status.part_reads,
        ))
    }

    /// Whether the port still holds a session for the connected device `id`: a lookup in its
    /// registry, which asks the device nothing.
    fn has_session(&self, id: DeviceId) -> bool {
        self.port
            .as_ref()
            .is_some_and(|port| port.device(id).is_some())
    }

    /// The devices whose roots are online: connected, ready and readable.
    fn online(&self) -> Vec<DeviceKey> {
        self.connected
            .iter()
            .filter(|entry| entry.status.state == DeviceState::Ready)
            .map(|entry| DeviceKey(entry.status.info.id))
            .collect()
    }

    /// Stop the port as the owner stops: its threads end as it drops, and the forwarding thread
    /// as the port's channel closes. Nothing waits on a device.
    pub(super) fn shutdown(&mut self) {
        self.port = None;
    }
}

/// Start the host's device port, once, when `sources.devices` is on and the host gave one, and
/// begin listing what it reports: the lane runs, or a client asked about the disk or the devices.
pub(super) fn ensure(owner: &mut Owner) {
    if std::mem::replace(&mut owner.catalog.files.devices.started, true) {
        return;
    }
    let Some(starter) = owner.host.device_starter().cloned() else {
        return;
    };
    let (sender, events) = sync_channel(EVENT_BACKLOG);
    let port = starter.start(sender);
    let poster = owner.catalog.files.poster.clone();
    let forwarded = crate::device_source::forward(events, move |event| {
        poster.post(super::super::catalog::CatalogMessage::Files(
            super::FilesMessage::Device(event),
        ));
    });
    if forwarded.is_err() {
        return;
    }
    let devices = port.devices();
    owner.catalog.files.devices.port = Some(port);
    for status in devices {
        connected(owner, status);
    }
    changed(owner);
}

/// The index lane started: a device connected is listed from now on.
pub(super) fn lane_started(owner: &mut Owner) {
    ensure(owner);
    if owner.catalog.files.devices.port.is_none() {
        return;
    }
    let keys: Vec<DeviceKey> = owner.catalog.files.devices.online();
    changed(owner);
    for key in keys {
        list(owner, key);
    }
}

/// One notification from the device port.
pub(super) fn event(owner: &mut Owner, event: DeviceEvent) {
    match event {
        DeviceEvent::Connected(status) => connected(owner, status),
        DeviceEvent::Ready { id, part_reads } => {
            let table = &mut owner.catalog.files.devices;
            if let Some(entry) = table.entry_mut(id) {
                entry.status.state = DeviceState::Ready;
                entry.status.part_reads = Some(part_reads);
                entry.follow = true;
            }
            table.read_progress(id);
            // The roots are marked first, so the mark does not wait behind the listing.
            changed(owner);
            list(owner, DeviceKey(id));
            return;
        }
        DeviceEvent::Listing { id, .. } => {
            let table = &mut owner.catalog.files.devices;
            table.read_progress(id);
            // Its job follows the listing by itself. One that could not start, the lane's queue
            // being full, starts now.
            if table.entry(DeviceKey(id)).is_some_and(|entry| entry.follow) {
                list(owner, DeviceKey(id));
            }
            announce(owner);
            return;
        }
        DeviceEvent::Link { id, link } => {
            if let Some(entry) = owner.catalog.files.devices.entry_mut(id) {
                entry.status.link = Some(link);
                announce(owner);
            }
            return;
        }
        DeviceEvent::Locked(id) => {
            if let Some(entry) = owner.catalog.files.devices.entry_mut(id) {
                entry.status.state = DeviceState::Locked;
            }
        }
        DeviceEvent::Unlocked(id) => {
            if let Some(entry) = owner.catalog.files.devices.entry_mut(id) {
                entry.status.state = DeviceState::Opening;
                entry.status.files = 0;
                entry.status.complete = false;
            }
            owner.catalog.files.devices.listed.remove(&DeviceKey(id));
        }
        DeviceEvent::Disconnected(id) => {
            owner
                .catalog
                .files
                .devices
                .connected
                .retain(|entry| entry.status.info.id != id);
        }
        DeviceEvent::Resync => resync(owner),
    }
    changed(owner);
}

/// A device connected, or was found connected: recorded, and listed once it is ready.
fn connected(owner: &mut Owner, status: DeviceStatus) {
    let key = DeviceKey(status.info.id);
    let ready = status.state == DeviceState::Ready;
    let table = &mut owner.catalog.files.devices;
    table.names.insert(key, status.info.name.clone());
    match table.entry_mut(status.info.id) {
        Some(entry) => {
            entry.status = status;
            entry.follow |= ready;
        }
        None => {
            // What an earlier connection's listing found is not what this one has found so far.
            table.listed.remove(&key);
            table.connected.push(Entry {
                status,
                follow: ready,
            });
        }
    }
    if ready {
        list(owner, key);
    }
}

/// Read the port's device list again, after its notifications fell behind.
fn resync(owner: &mut Owner) {
    let Some(port) = owner.catalog.files.devices.port.clone() else {
        return;
    };
    let now = port.devices();
    owner.catalog.files.devices.connected.retain(|entry| {
        now.iter()
            .any(|status| status.info.id == entry.status.info.id)
    });
    for status in now {
        connected(owner, status);
    }
}

/// List the device `key` as an `index.refresh` job no request made, once the port runs, which is
/// once the lane runs or a client asked about the disk: a full queue leaves it unlisted until a
/// client refreshes it.
pub(super) fn list(owner: &mut Owner, key: DeviceKey) {
    let table = &owner.catalog.files.devices;
    let Some((_, name, _)) = table.readable(key) else {
        return;
    };
    let _ = start_refresh(
        owner,
        IndexSource::Device { device_id: key },
        Vec::new(),
        name,
        &unrequested(),
    );
}

/// The connected devices changed: their roots are marked online or offline on the lane, when it
/// runs, and the clients are woken as a volume mounted wakes them.
fn changed(owner: &mut Owner) {
    if owner.catalog.files.lane.is_some() {
        let online = owner.catalog.files.devices.online();
        let files = &mut owner.catalog.files;
        // One mark waits at most: a later change replaces what it marks.
        let waiting = files
            .waiting
            .iter_mut()
            .find_map(|queued| match &mut queued.task {
                Task::DevicesOnline(keys) => Some(keys),
                _ => None,
            });
        match waiting {
            Some(keys) => *keys = online,
            None => files.waiting.push_back(super::Queued {
                task: Task::DevicesOnline(online),
                origin: unrequested(),
            }),
        }
        dispatch(owner);
    }
    announce(owner);
}

/// Wake the clients: what `device.list` answers changed.
fn announce(owner: &mut Owner) {
    announce_once(&mut owner.announced, &unrequested());
    owner.record_announced();
}

/// A device's listing job ended with `result`: what it found is what `device.list` answers. Whether
/// the device was still reporting its files, so another job is to go on listing it.
pub(super) fn listed(
    owner: &mut Owner,
    key: DeviceKey,
    result: &Result<IndexReport, Error>,
) -> bool {
    let table = &mut owner.catalog.files.devices;
    let growing = match result {
        Ok(report) => {
            table
                .listed
                .insert(key, (Some(report.files), report.hidden));
            report.listing_complete == Some(false)
        }
        Err(_) => false,
    };
    let follow = growing && table.entry(key).is_some_and(|entry| entry.follow);
    table.follow(key, follow);
    follow
}

/// The device's listing job has found this much so far: `device.list` answers it, and the clients
/// are woken to ask.
pub(super) fn counted(owner: &mut Owner, key: DeviceKey, files: u32, hidden: u32) {
    let table = &mut owner.catalog.files.devices;
    if table.entry(key).is_some() {
        table.listed.insert(key, (Some(files), Some(hidden)));
        announce(owner);
    }
}

/// Why a device whose first files have not been reported yet is refused.
fn still_read(name: &str) -> String {
    format!("{name} is still being read by the Mac; its photographs appear as they are found")
}

/// The port's handle on the connected device `key`, its name and whether it answers part reads, for
/// work that may wait for its listing to complete: `not-ready` when this launch reaches no devices,
/// `source-unavailable` when it is not connected or is locked.
pub(super) fn reachable(
    owner: &Owner,
    key: DeviceKey,
) -> Result<(Device, String, Option<bool>), Error> {
    let table = &owner.catalog.files.devices;
    let Some(port) = &table.port else {
        return Err(Error::not_ready(if owner.host.device_starter().is_some() {
            "connected devices could not be reached"
        } else {
            "connected devices are off for this launch: turn on the sources.devices flag and \
             start again"
        }));
    };
    let Some(entry) = table.entry(key) else {
        return Err(Error::source_unavailable(format!(
            "{} is not connected",
            table.name(key)
        )));
    };
    let name = entry.status.info.name.clone();
    if entry.status.state == DeviceState::Locked {
        return Err(Error::source_unavailable(format!(
            "{name} is locked: unlock it, or trust this computer on it"
        )));
    }
    let device = port
        .device(key.0)
        .ok_or_else(|| Error::source_unavailable(format!("{name} is not ready to be read")))?;
    Ok((device, name, entry.status.part_reads))
}

/// `index.refresh` of `{kind: device, device_id}`: the device must be connected and readable, which
/// it is from the first files it reports.
pub(super) fn refresh(
    owner: &mut Owner,
    key: DeviceKey,
    origin: &crate::api::Origin,
) -> Result<Value, Error> {
    ensure(owner);
    let table = &mut owner.catalog.files.devices;
    let name = match (table.readable(key), table.unreadable(key)) {
        (Some((_, name, _)), _) => name,
        (None, Some(reason)) => return Err(Error::source_unavailable(reason)),
        (None, None) => {
            return Err(Error::source_unavailable(format!(
                "{} is not connected",
                table.name(key)
            )));
        }
    };
    // Asked for again, a listing cancelled before is followed to its end.
    table.follow(key, true);
    value(start_refresh(
        owner,
        IndexSource::Device { device_id: key },
        Vec::new(),
        name,
        origin,
    )?)
}

/// `device.list`: the connected cameras and phones, from what the port last reported.
pub(in crate::api) fn device_list(
    owner: &mut Owner,
    _: &Call<'_>,
    _: NoParams,
) -> Result<Value, Error> {
    ensure(owner);
    let running: Vec<DeviceKey> = owner.catalog.files.device_jobs();
    let table = &owner.catalog.files.devices;
    let mut devices = Vec::with_capacity(table.connected.len());
    for entry in &table.connected {
        let key = DeviceKey(entry.status.info.id);
        let state = match entry.status.state {
            _ if !table.has_session(key.0) => ConnectedState::Unavailable,
            DeviceState::Locked => ConnectedState::Locked,
            DeviceState::Opening => ConnectedState::Listing,
            DeviceState::Ready if running.contains(&key) || !entry.status.complete => {
                ConnectedState::Listing
            }
            DeviceState::Ready => ConnectedState::Ready,
        };
        let (files, hidden) = table.listed.get(&key).copied().unwrap_or((None, None));
        devices.push(ConnectedDevice {
            device: DeviceSummary {
                id: key,
                name: entry.status.info.name.clone(),
                kind: match entry.status.info.kind {
                    DeviceKind::Camera => ConnectedKind::Camera,
                    DeviceKind::Phone => ConnectedKind::Phone,
                },
            },
            state,
            part_reads: entry.status.part_reads,
            readable: table.readable(key).is_some(),
            listing_complete: entry.status.complete,
            files,
            cameras: Vec::new(),
            hidden: hidden.map(|count| HiddenItems { count }),
            link: entry.status.link.map(|link| ConnectedLink {
                mbit_per_s: link.mbit_per_s,
                slow: link.slow(),
            }),
        });
    }
    // The bodies its headers name, from the index the owner holds open; none before it opened.
    if let Some(index) = super::queries::index(owner)? {
        for device in &mut devices {
            device.cameras = database::cameras_under_place(
                index.connection(),
                &device.device.id.root().to_stored(),
                MAX_DEVICE_CAMERAS,
            )?
            .iter()
            .map(|camera| camera.label())
            .collect();
        }
    }
    value(DeviceList {
        supported: PLATFORM_SUPPORTED || owner.catalog.files.devices.port.is_some(),
        devices,
    })
}
