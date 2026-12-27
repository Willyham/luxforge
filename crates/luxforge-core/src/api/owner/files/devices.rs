//! Connected cameras and phones on the owner (`docs/design/connected-cameras.md`): `device.list`,
//! and a device as what `index.refresh` lists.
//!
//! - **Only while the flag is on.** Nothing here asks the host for its device port until
//!   `sources.devices` is on ([`follow`]); off, `device.list` answers no devices, and neither the
//!   platform's browsing nor any device's thread starts.
//! - **Never a device call on the owner.** The index lane follows the port and posts the devices
//!   it reports ([`LaneEvent::Devices`](crate::index::lane::LaneEvent)); `device.list` answers
//!   from the last report, the index's rows and what the last listing learned. Only the calls made
//!   before the first report wait for it, parked as the first volume calls wait for the survey.
//! - **Listed as it connects.** A device that the report shows connected and unlocked, and the
//!   one before did not, is listed as an `index.refresh` job no request made, as a card mounted
//!   is.
//! - **Offline from the report.** The lane marks a device's root offline from the port's
//!   notification; a listing that failed on a device still connected shows it `unavailable`.
use super::{Call, Owner, OwnerCall, Queued, Task, queries, start_listing, unrequested};
use crate::{
    Error, ErrorKind,
    api::{Origin, methods::value, params::NoParams},
    catalog_types::{
        ConnectedDevice, ConnectedKind, DeviceEntry, DeviceList, DeviceState, HiddenItems,
        IndexSource, JobStarted, Volume, VolumeId, device_volume,
    },
    device_reads::DeviceReads,
    editor::now_ms,
    index::{
        database,
        lane::{DeviceFacts, DevicePlan, DevicesNow},
    },
};
use luxforge_devices::{DeviceInfo, DeviceKind};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// The bodies `device.list` names for one device.
const MAX_DEVICE_CAMERAS: usize = 16;

/// What the owner knows of the connected devices.
#[derive(Default)]
pub(super) struct Connected {
    /// Whether the lane was handed the port, or is about to be.
    asked: bool,
    /// What the port last reported, once it has.
    now: Option<DevicesNow>,
    /// What each device's last listing learned of it.
    facts: HashMap<VolumeId, DeviceFacts>,
    /// The devices whose last listing failed while they were connected.
    failed: HashSet<VolumeId>,
    /// The calls waiting for the first report.
    pub(super) waiting: Vec<OwnerCall>,
    /// The devices' read queues and spool, made when first wanted while the flag is on.
    reads: Option<Arc<DeviceReads>>,
}

impl Connected {
    /// The device `id` as last reported, connected now.
    fn info(&self, id: &VolumeId) -> Option<&DeviceInfo> {
        self.now
            .as_ref()?
            .devices
            .iter()
            .find(|device| device_volume(device.id.as_str()) == *id)
    }

    /// The volumes of the devices connected now, for a pick on one: no mount point, the device's
    /// name as the label, removable.
    pub(in crate::api::owner) fn volumes(&self) -> Vec<Volume> {
        let now = now_ms();
        self.now
            .iter()
            .flat_map(|report| &report.devices)
            .map(|device| Volume {
                id: device_volume(device.id.as_str()),
                mount_point: Default::default(),
                label: device.name.clone(),
                removable: true,
                platform_id: None,
                last_seen_ms: now,
            })
            .collect()
    }
}

impl Connected {
    /// The devices connected and unlocked now, each as its volume and the port's identifier for
    /// it: what a Develop's picks on a device are there by, and are read through.
    pub(in crate::api::owner) fn ready(&self) -> Vec<(Volume, luxforge_devices::DeviceId)> {
        let now = now_ms();
        self.now
            .iter()
            .flat_map(|report| &report.devices)
            .filter(|device| !device.locked)
            .map(|device| {
                let volume = Volume {
                    id: device_volume(device.id.as_str()),
                    mount_point: Default::default(),
                    label: device.name.clone(),
                    removable: true,
                    platform_id: None,
                    last_seen_ms: now,
                };
                (volume, device.id.clone())
            })
            .collect()
    }
}

/// The connected devices' read queues and spool, which the index lane and the preview lane's
/// workers read device files through: none while the flag is off, so the host's port is not asked
/// for. Making them asks the port for nothing and touches no file.
pub(in crate::api::owner) fn reads(owner: &mut Owner) -> Option<Arc<DeviceReads>> {
    if !owner.host.devices_on() {
        return None;
    }
    if owner.catalog.files.devices.reads.is_none() {
        let reads = DeviceReads::new(owner.host.device_port(), owner.service.index_dir());
        owner.catalog.files.devices.reads = Some(reads);
    }
    owner.catalog.files.devices.reads.clone()
}

/// Follow the connected devices when the flag is on, handing the lane their read queues once:
/// whether the flag is on.
pub(super) fn follow(owner: &mut Owner) -> bool {
    let Some(reads) = reads(owner) else {
        return false;
    };
    if !owner.catalog.files.devices.asked {
        owner.catalog.files.devices.asked = true;
        // Ahead of the listings that wait: it is a moment's work, and calls wait for it.
        owner.catalog.files.waiting.push_front(Queued {
            task: Task::Devices(reads),
            origin: unrequested(),
        });
        super::dispatch(owner);
    }
    true
}

/// The lane could not be handed the port, or could not follow it: the calls waiting for its
/// first report are refused, and the next call asks again.
pub(super) fn unfollowed(owner: &mut Owner, error: &Error) {
    let devices = &mut owner.catalog.files.devices;
    devices.asked = false;
    for call in std::mem::take(&mut devices.waiting) {
        queries::refuse(owner.log.sequence, call, error.clone());
    }
}

/// The lane's work of following the port ended: without a report, it could not.
pub(super) fn watched(owner: &mut Owner) {
    if owner.catalog.files.devices.now.is_none() {
        unfollowed(
            owner,
            &Error::internal("the connected devices could not be followed"),
        );
    }
}

/// The port's devices, as the lane just read them: list each one newly connected and unlocked,
/// forget what was learned of those that left, and answer the calls that waited for the first
/// report.
pub(super) fn reported(owner: &mut Owner, now: DevicesNow) {
    let devices = &mut owner.catalog.files.devices;
    let ready = |report: &DevicesNow| -> Vec<(VolumeId, DeviceInfo)> {
        report
            .devices
            .iter()
            .filter(|device| !device.locked)
            .map(|device| (device_volume(device.id.as_str()), device.clone()))
            .collect()
    };
    let before: HashSet<VolumeId> = devices
        .now
        .as_ref()
        .map(|report| ready(report).into_iter().map(|(id, _)| id).collect())
        .unwrap_or_default();
    let connected = ready(&now);
    devices
        .failed
        .retain(|id| connected.iter().any(|(ready, _)| ready == id));
    // What `device.list` answers changed: clients following the events read it again. The first
    // report changes it only when it names a device.
    let named = |report: &DevicesNow| -> Vec<(VolumeId, bool)> {
        report
            .devices
            .iter()
            .map(|device| (device_volume(device.id.as_str()), device.locked))
            .collect()
    };
    let changed = match &devices.now {
        Some(before) => named(before) != named(&now),
        None => !now.devices.is_empty(),
    };
    devices.now = Some(now);
    let waiting = std::mem::take(&mut devices.waiting);
    if changed && owner.host.devices_on() {
        crate::api::announce_once(
            &mut owner.announced,
            &Origin::new(crate::catalog_types::DEVICES_EVENT, ""),
        );
    }
    if owner.host.devices_on() {
        for (id, device) in connected {
            if !before.contains(&id) {
                // A full queue leaves the device unlisted until a client refreshes it.
                let _ = list(owner, id, &device, &unrequested());
            }
        }
    }
    for call in waiting {
        queries::again(owner, call);
    }
}

/// A listing read a device's file list.
pub(super) fn listed(owner: &mut Owner, facts: DeviceFacts) {
    let devices = &mut owner.catalog.files.devices;
    devices.failed.remove(&facts.device);
    devices.facts.insert(facts.device.clone(), facts);
}

/// A listing of `source` ended with `result`: a device's that failed on the device, which is
/// still connected, leaves it unavailable until it is listed again.
pub(super) fn ended(owner: &mut Owner, source: &IndexSource, failed: Option<ErrorKind>) {
    let IndexSource::Device { device_id } = source else {
        return;
    };
    let devices = &mut owner.catalog.files.devices;
    match failed {
        Some(ErrorKind::SourceUnavailable)
            if devices.info(device_id).is_some_and(|info| !info.locked) =>
        {
            devices.failed.insert(device_id.clone());
        }
        Some(_) => {}
        None => {
            devices.failed.remove(device_id);
        }
    }
}

/// Queue the listing of a connected device as an `index.refresh` job, or join the one listing it.
fn list(
    owner: &mut Owner,
    volume: VolumeId,
    device: &DeviceInfo,
    origin: &Origin,
) -> Result<JobStarted, Error> {
    start_listing(
        owner,
        IndexSource::Device {
            device_id: volume.clone(),
        },
        Vec::new(),
        Some(DevicePlan {
            id: device.id.clone(),
            volume,
            name: device.name.clone(),
        }),
        device.name.clone(),
        origin,
    )
}

/// Wait for the port's first report: the handler's answer.
fn wait(owner: &mut Owner) -> Result<Value, Error> {
    owner.deferred = Some(super::Deferred::Devices);
    Ok(Value::Null)
}

/// `index.refresh` of a connected device: `not-ready` while the flag is off, `source-unavailable`
/// for a device that is not connected or is locked.
pub(super) fn refresh(
    owner: &mut Owner,
    device_id: VolumeId,
    origin: &Origin,
) -> Result<Value, Error> {
    if !follow(owner) {
        return Err(Error::not_ready(format!(
            "connected devices are an experiment that is off: turn on the flag {} to list one",
            crate::flags::SOURCES_DEVICES
        ))
        .with_data(serde_json::json!({ "flag": crate::flags::SOURCES_DEVICES })));
    }
    let devices = &owner.catalog.files.devices;
    if devices.now.is_none() {
        return wait(owner);
    }
    let device = match devices.info(&device_id) {
        Some(device) if device.locked => {
            return Err(Error::source_unavailable(format!(
                "{} is locked: unlock it and trust this computer",
                device.name
            )));
        }
        Some(device) => device.clone(),
        None => {
            return Err(Error::source_unavailable(format!(
                "no device {device_id} is connected"
            )));
        }
    };
    value(list(owner, device_id, &device, origin)?)
}

/// `device.list`: the connected cameras and phones, from the port's last report.
pub(in crate::api) fn device_list(
    owner: &mut Owner,
    _: &Call<'_>,
    _: NoParams,
) -> Result<Value, Error> {
    if !follow(owner) {
        return value(DeviceList::default());
    }
    let files = &owner.catalog.files;
    let Some(now) = &files.devices.now else {
        return wait(owner);
    };
    let index = queries::index(owner)?;
    let mut devices = Vec::with_capacity(now.devices.len());
    for device in &now.devices {
        let id = device_volume(device.id.as_str());
        let facts = files.devices.facts.get(&id);
        let listing = files
            .live_job(&IndexSource::Device {
                device_id: id.clone(),
            })
            .is_some();
        let state = if device.locked {
            DeviceState::Locked
        } else if listing {
            DeviceState::Listing
        } else if files.devices.failed.contains(&id) {
            DeviceState::Unavailable
        } else {
            DeviceState::Ready
        };
        let (count, cameras) = match &index {
            Some(index) => {
                let connection = index.connection();
                (
                    database::device_root(connection, &id)?.and_then(|root| root.file_count),
                    database::cameras_on(connection, &id, MAX_DEVICE_CAMERAS)?
                        .iter()
                        .map(|camera| camera.label())
                        .collect(),
                )
            }
            None => (None, Vec::new()),
        };
        devices.push(DeviceEntry {
            device: ConnectedDevice {
                id,
                name: device.name.clone(),
                kind: match device.kind {
                    DeviceKind::Camera => ConnectedKind::Camera,
                    DeviceKind::Phone => ConnectedKind::Phone,
                },
            },
            state,
            // Until a listing says otherwise: the platform names no capability before one.
            part_reads: facts.is_none_or(|facts| facts.part_reads),
            files: count,
            cameras,
            hidden: facts
                .filter(|facts| facts.hidden > 0)
                .map(|facts| HiddenItems {
                    count: facts.hidden,
                }),
        });
    }
    value(DeviceList {
        supported: now.supported,
        devices,
    })
}
