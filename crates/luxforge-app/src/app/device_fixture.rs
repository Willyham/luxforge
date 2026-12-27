//! `--evidence-devices FILE`: scripted cameras and phones for an evidence launch, so Select's
//! Cameras and cards section, the connection notice, a device's view and Develop N's copy can be
//! captured in a real background launch without hardware. The core's own scripted port
//! ([`luxforge_devices::scripted`]) stands in for the platform's; evidence steps connect and
//! disconnect its devices by name. Only an evidence launch honours it (`main.rs` refuses it
//! without `--evidence-dir`), and it turns `sources.devices` on for that launch alone: an ordinary
//! launch keeps the platform's port and never builds a scripted one.
//!
//! The file is one JSON object:
//!
//! ```json
//! {"devices": [{"name": "X100VI", "kind": "camera", "connected": false,
//!               "files": [{"path": "DCIM/100_FUJI/DSCF0001.JPG", "source": "/abs/0001.jpg"},
//!                         {"path": "DCIM/100_FUJI/DSCF0002.MOV", "bytes": 4096}]}]}
//! ```
//!
//! - `kind` is `camera` (the default) or `phone`; `part_reads: false` and `locked: true` script a
//!   device without part reads or one connected locked.
//! - `link: {"mbit_per_s": 480, "usb_version": 528, "host_superspeed": true}` scripts the USB link it
//!   negotiated, that one a USB 3 camera on a USB 2 cable.
//! - `reporting: N` connects it with only its first N files reported, its listing never completing,
//!   as a camera whose card is still being read.
//! - Each file holds the bytes of its `source`, read once as the launch reads the fixture, or
//!   `bytes` zero bytes, for an item of a kind Luxforge does not read.
//! - A device with `connected: true` connects as the port starts; the others wait for a
//!   `{"device": {"connect": NAME}}` step.
use luxforge_core::device_source::DevicePortStarter;
use luxforge_devices::{
    DeviceId, DeviceLink,
    scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// The fixture, as the file holds it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    devices: Vec<DeviceScript>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceScript {
    name: String,
    #[serde(default)]
    kind: Kind,
    #[serde(default)]
    connected: bool,
    #[serde(default = "yes")]
    part_reads: bool,
    #[serde(default)]
    locked: bool,
    #[serde(default)]
    reporting: Option<usize>,
    #[serde(default)]
    link: Option<LinkScript>,
    files: Vec<FileScript>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkScript {
    mbit_per_s: u32,
    usb_version: u16,
    host_superspeed: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    #[default]
    Camera,
    Phone,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileScript {
    path: String,
    #[serde(default)]
    source: Option<PathBuf>,
    #[serde(default)]
    bytes: Option<usize>,
}

fn yes() -> bool {
    true
}

/// The scripted devices of one evidence launch: their files, read as the launch starts, and the
/// port once the owner has started it.
pub(crate) struct DeviceFixture {
    devices: Vec<(String, ScriptedDevice)>,
    /// The devices connected as the port starts.
    at_start: Vec<String>,
    port: Mutex<Option<Arc<ScriptedDevices>>>,
    /// The devices connected so far, by name, and their identities.
    connected: Mutex<BTreeMap<String, DeviceId>>,
}

impl std::fmt::Debug for DeviceFixture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceFixture")
            .field("devices", &self.devices.len())
            .finish()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DeviceFixture {
    /// Read the fixture at `path` and every source file it names.
    pub(crate) fn read(path: &Path) -> Result<Arc<Self>, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let script: Script = serde_json::from_str(&text)
            .map_err(|error| format!("{} is not a device fixture: {error}", path.display()))?;
        let mut devices = Vec::with_capacity(script.devices.len());
        let mut connect = Vec::new();
        for device in script.devices {
            let mut scripted = match device.kind {
                Kind::Camera => ScriptedDevice::camera(&device.name),
                Kind::Phone => ScriptedDevice::phone(&device.name),
            };
            for file in &device.files {
                let bytes: Vec<u8> = match (&file.source, file.bytes) {
                    (Some(source), None) => std::fs::read(source)
                        .map_err(|error| format!("cannot read {}: {error}", source.display()))?,
                    (None, Some(length)) => vec![0; length],
                    _ => {
                        return Err(format!(
                            "{}: a device file names a source or a length of bytes",
                            file.path
                        ));
                    }
                };
                scripted = scripted.file(ScriptedFile::new(&file.path, bytes));
            }
            if !device.part_reads {
                scripted = scripted.without_part_reads();
            }
            if device.locked {
                scripted = scripted.locked();
            }
            if let Some(files) = device.reporting {
                scripted = scripted.reporting(files);
            }
            if let Some(link) = device.link {
                scripted = scripted.link(DeviceLink {
                    mbit_per_s: link.mbit_per_s,
                    usb_version: link.usb_version,
                    host_superspeed: link.host_superspeed,
                });
            }
            if device.connected {
                connect.push(device.name.clone());
            }
            devices.push((device.name, scripted));
        }
        Ok(Arc::new(Self {
            devices,
            at_start: connect,
            port: Mutex::new(None),
            connected: Mutex::new(BTreeMap::new()),
        }))
    }

    /// What starts the port: the core's scripted one, its `connected` devices connected at once.
    pub(crate) fn starter(self: &Arc<Self>) -> DevicePortStarter {
        let fixture = self.clone();
        DevicePortStarter::new(move |events| {
            let port = Arc::new(ScriptedDevices::new(events));
            *lock(&fixture.port) = Some(port.clone());
            for name in &fixture.at_start {
                let _ = fixture.connect(name);
            }
            port
        })
    }

    /// Connect the device the fixture names `name`, and answer its identity.
    pub(crate) fn connect(&self, name: &str) -> Result<DeviceId, String> {
        let port = lock(&self.port)
            .clone()
            .ok_or("the device port has not started: is sources.devices on?")?;
        if lock(&self.connected).contains_key(name) {
            return Err(format!("{name} is already connected"));
        }
        let device = self
            .devices
            .iter()
            .find(|(named, _)| named == name)
            .map(|(_, device)| device.clone())
            .ok_or_else(|| format!("the device fixture names no device {name:?}"))?;
        let id = port.connect(device);
        lock(&self.connected).insert(name.to_owned(), id);
        Ok(id)
    }

    /// Disconnect the connected device named `name`, and answer its identity.
    pub(crate) fn disconnect(&self, name: &str) -> Result<DeviceId, String> {
        let port = lock(&self.port)
            .clone()
            .ok_or("the device port has not started")?;
        let id = lock(&self.connected)
            .remove(name)
            .ok_or_else(|| format!("{name} is not connected"))?;
        port.disconnect(id);
        Ok(id)
    }

    /// The identity of the device named `name`, connected or not: the scripted port's, derived
    /// from its name.
    pub(crate) fn id(&self, name: &str) -> Option<DeviceId> {
        self.devices
            .iter()
            .any(|(named, _)| named == name)
            .then(|| DeviceId::derive("scripted", name))
    }

    /// Every call each device the port has met served, by name, as a frame records them: `list`,
    /// `read` (with its path), `thumbnail` and `download`.
    pub(crate) fn requests(&self) -> Value {
        let Some(port) = lock(&self.port).clone() else {
            return json!({});
        };
        let mut all = serde_json::Map::new();
        for (name, _) in &self.devices {
            let Some(id) = self.id(name) else { continue };
            let requests: Vec<Value> = port
                .requests(id)
                .into_iter()
                .map(|request| match request {
                    ScriptedRequest::List => json!({"kind": "list"}),
                    ScriptedRequest::Read {
                        path,
                        offset,
                        length,
                    } => json!({"kind": "read", "path": path, "offset": offset, "length": length}),
                    ScriptedRequest::Thumbnail { path } => {
                        json!({"kind": "thumbnail", "path": path})
                    }
                    ScriptedRequest::Download { path } => {
                        json!({"kind": "download", "path": path})
                    }
                })
                .collect();
            all.insert(name.clone(), Value::Array(requests));
        }
        Value::Object(all)
    }
}
