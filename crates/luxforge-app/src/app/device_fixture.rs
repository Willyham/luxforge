//! `--evidence-devices DIR`: scripted cameras for an evidence launch, so a connected camera can be
//! browsed, picked from and developed in a real background launch without hardware
//! ([connected cameras](../../../../docs/design/connected-cameras.md)). Only an evidence launch
//! honours it (`main.rs` refuses it without `--evidence-dir`): an ordinary launch keeps the port
//! the platform gives it.
//!
//! Each immediate subfolder of DIR is one camera, named as the folder is, holding the folder's
//! files at their paths beneath it (`X100VI/DCIM/100_FUJI/DSCF0001.JPG` is `DCIM/100_FUJI/
//! DSCF0001.JPG` on the camera X100VI), each with its file's modification date. The files are read
//! into memory once, at launch, and the folder is never written to; nothing is connected until a
//! `device` step of the run's script connects a camera by its name, as plugging its cable in does,
//! and the same step takes it away again. The cameras stand in for the platform's port
//! (`HostConfig::devices`), so everything the editor and the core do with one is what they do
//! with a real device; the `sources.devices` flag still decides whether they are followed, and
//! the run turns it on as a person does, through Settings.
use luxforge_core::catalog_types::{VolumeId, device_volume};
use luxforge_devices::{DeviceId, ScriptedDevice, ScriptedDevices, ScriptedFile};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};

/// The most cameras a fixture folder may hold, files across them, and bytes across those: the
/// fixture is read into memory, so it is bounded.
const MAX_DEVICES: usize = 8;
const MAX_FILES: usize = 512;
const MAX_BYTES: u64 = 1 << 30;
/// How deep a camera's folders are read.
const MAX_DEPTH: usize = 8;

/// The scripted cameras of an evidence launch.
#[derive(Clone)]
pub(crate) struct DeviceFixture {
    devices: ScriptedDevices,
    /// Each camera by its name, as read from its folder.
    scripted: Arc<BTreeMap<String, ScriptedDevice>>,
    /// The cameras connected now, by name.
    connected: Arc<Mutex<BTreeMap<String, DeviceId>>>,
}

impl DeviceFixture {
    /// Read the cameras under `dir`. Nothing is connected yet.
    pub(crate) fn read(dir: &Path) -> Result<Self, String> {
        let unreadable =
            |error: std::io::Error| format!("--evidence-devices cannot be read: {}", error.kind());
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .map_err(unreadable)?
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        if names.is_empty() {
            return Err(
                "--evidence-devices names a folder with a subfolder for each camera".into(),
            );
        }
        if names.len() > MAX_DEVICES {
            return Err(format!(
                "--evidence-devices holds more than {MAX_DEVICES} cameras"
            ));
        }
        let mut budget = (MAX_FILES, MAX_BYTES);
        let mut scripted = BTreeMap::new();
        for name in names {
            let mut files = Vec::new();
            collect(&dir.join(&name), "", 0, &mut files, &mut budget)?;
            files.sort_by(|a, b| a.listed().path.cmp(&b.listed().path));
            let device = files
                .into_iter()
                .fold(ScriptedDevice::camera(&name), ScriptedDevice::file);
            scripted.insert(name, device);
        }
        Ok(Self {
            devices: ScriptedDevices::new(),
            scripted: Arc::new(scripted),
            connected: Arc::new(Mutex::new(BTreeMap::new())),
        })
    }

    /// The port the launch's host follows in place of the platform's.
    pub(crate) fn port(&self) -> Arc<dyn luxforge_devices::DevicePort> {
        self.devices.port()
    }

    /// Connect the camera named `name`, answering the volume the core knows it by.
    pub(crate) fn connect(&self, name: &str) -> Result<VolumeId, String> {
        let device = self
            .scripted
            .get(name)
            .ok_or_else(|| format!("the run has no scripted camera named {name:?}"))?;
        let mut connected = self
            .connected
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        if connected.contains_key(name) {
            return Err(format!("{name} is already connected"));
        }
        let id = self.devices.connect(device.clone());
        let volume = device_volume(id.as_str());
        connected.insert(name.to_owned(), id);
        Ok(volume)
    }

    /// Take the camera named `name` away, answering the volume the core knew it by.
    pub(crate) fn disconnect(&self, name: &str) -> Result<VolumeId, String> {
        let mut connected = self
            .connected
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        let id = connected
            .remove(name)
            .ok_or_else(|| format!("{name} is not connected"))?;
        self.devices.disconnect(&id);
        Ok(device_volume(id.as_str()))
    }
}

/// The files under `folder`, each at `prefix` and its name, within what is left of `budget`
/// (files, bytes). Hidden entries and links are left out, as a camera lists none.
fn collect(
    folder: &Path,
    prefix: &str,
    depth: usize,
    files: &mut Vec<ScriptedFile>,
    budget: &mut (usize, u64),
) -> Result<(), String> {
    let unreadable = |error: std::io::Error| {
        format!(
            "--evidence-devices: a camera's folder cannot be read: {}",
            error.kind()
        )
    };
    if depth > MAX_DEPTH {
        return Err(format!(
            "--evidence-devices: a camera's folders nest deeper than {MAX_DEPTH}"
        ));
    }
    for entry in std::fs::read_dir(folder).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry.file_type().map_err(unreadable)?;
        if kind.is_dir() {
            collect(&entry.path(), &path, depth + 1, files, budget)?;
        } else if kind.is_file() {
            let metadata = entry.metadata().map_err(unreadable)?;
            if budget.0 == 0 || metadata.len() > budget.1 {
                return Err(format!(
                    "--evidence-devices holds more than {MAX_FILES} files or {MAX_BYTES} bytes"
                ));
            }
            let bytes = std::fs::read(entry.path()).map_err(unreadable)?;
            *budget = (budget.0 - 1, budget.1.saturating_sub(bytes.len() as u64));
            let mut file = ScriptedFile::new(&path, bytes);
            if let Ok(modified) = metadata.modified() {
                file = file.modified(modified);
            }
            files.push(file);
        }
    }
    Ok(())
}

/// The host this launch runs with, its device port replaced by the evidence fixture's when it
/// names one.
pub(crate) fn installed(
    fixture: Option<&DeviceFixture>,
    host: luxforge_core::HostConfig,
) -> luxforge_core::HostConfig {
    match fixture {
        Some(fixture) => luxforge_core::HostConfig {
            devices: Some(fixture.port()),
            ..host
        },
        None => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixture folder's subfolders are cameras holding its files at their paths, connected and
    /// taken away by name; a folder without one is refused.
    #[test]
    fn connected_camera_fixture_reads_each_subfolder_as_a_camera() {
        let dir = luxforge_testbase::paths::temp_dir("device-fixture");
        assert!(DeviceFixture::read(&dir).is_err(), "no camera's folder");
        let roll = dir.join("X100VI").join("DCIM").join("100_FUJI");
        std::fs::create_dir_all(&roll).unwrap();
        std::fs::write(roll.join("DSCF0002.JPG"), b"two").unwrap();
        std::fs::write(roll.join("DSCF0001.JPG"), b"one").unwrap();
        std::fs::write(roll.join(".hidden"), b"-").unwrap();

        let fixture = DeviceFixture::read(&dir).unwrap();
        let port = fixture.port();
        assert!(port.supported());
        assert!(port.devices().is_empty(), "nothing is connected at launch");
        assert!(fixture.connect("Z 6").is_err());
        let volume = fixture.connect("X100VI").unwrap();
        let devices = port.devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "X100VI");
        assert_eq!(device_volume(devices[0].id.as_str()), volume);
        let listing = port.open(&devices[0].id).list().wait().unwrap();
        let paths: Vec<String> = listing.files.into_iter().map(|file| file.path).collect();
        assert_eq!(
            paths,
            ["DCIM/100_FUJI/DSCF0001.JPG", "DCIM/100_FUJI/DSCF0002.JPG"]
        );
        assert!(fixture.connect("X100VI").is_err(), "already connected");
        assert_eq!(fixture.disconnect("X100VI").unwrap(), volume);
        assert!(port.devices().is_empty());
        assert!(fixture.disconnect("X100VI").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
