//! Where a file the index lists is: on disk at a path, or on a connected camera or phone at a
//! [`DeviceLocator`] (`docs/design/connected-cameras.md`, "Devices").
//!
//! A camera on a cable mounts no volume, so its files have no path. A device file is named by the
//! device's volume ([`device_volume`]) and the object's place on it, and that name is a type of
//! its own: [`DeviceLocator`] is not a path, converts to none and derefs to none, so nothing that
//! takes a `Path` can be handed one. Everything that carries a listed file's place — the index's
//! record, a pick, a view's row — carries a [`FileLocation`], and whoever is about to open a file
//! asks it for [`FileLocation::disk`], which a device file does not have.
//!
//! **The stored form.** The index's `files.path` and the catalog's `picks.path` are text columns
//! that hold absolute paths. A locator is stored in them as `device:<volume id>` followed by the
//! object's components, each after the platform's path separator
//! (`device:volume-ptp…/DCIM/100_FUJI/DSCF0001.RAF`), so the folder and subtree comparisons the
//! index makes over paths hold for it unchanged. That text is never an absolute path: it starts
//! with neither a separator nor a drive, on any platform. Reading a stored text back
//! ([`FileLocation::stored`]) gives the locator, never a path made from it.
use super::VolumeId;
use crate::Error;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    fmt,
    path::{MAIN_SEPARATOR, Path, PathBuf},
};

/// How a stored device locator starts.
pub const DEVICE_SCHEME: &str = "device:";

/// How a device's volume identity starts: `volume-ptp` and 32 hex digits.
const DEVICE_VOLUME_PREFIX: &str = "volume-ptp";

/// The volume a connected device is to the index and the catalog: `volume-ptp` and the first 16
/// bytes of the SHA-256 of the platform's persistent device identifier, in hex. The same device is
/// the same volume each time it is connected, and the platform's identifier, which may carry a
/// serial number, is neither stored nor shown.
pub fn device_volume(platform_id: &str) -> VolumeId {
    let digest = Sha256::digest(platform_id.as_bytes());
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    VolumeId::parse(format!("{DEVICE_VOLUME_PREFIX}{hex}")).expect("a hash makes a volume identity")
}

impl VolumeId {
    /// Whether this is a connected device's volume ([`device_volume`]), which is never mounted.
    pub fn is_device(&self) -> bool {
        self.as_str().starts_with(DEVICE_VOLUME_PREFIX)
    }
}

/// A file or folder on a connected device: the device's volume and the object's place on it,
/// folders joined by `/` as the device lists them (`DCIM/100_FUJI/DSCF0001.RAF`). The place is
/// empty for the device itself, the root its files are listed under.
///
/// Not a path: there is no conversion from it to `Path` or `PathBuf`, and none is to be added.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceLocator {
    device: VolumeId,
    object: String,
}

impl DeviceLocator {
    /// The file or folder at `object` on `device`. Refused unless `device` is a device's volume
    /// and `object` is made of plain components: none empty, none `.` or `..`, and none holding
    /// this platform's path separator, which the stored form puts between components.
    pub fn new(device: VolumeId, object: &str) -> Result<Self, Error> {
        if !device.is_device() {
            return Err(Error::validation(format!(
                "{device} is not a connected device"
            )));
        }
        let plain = |part: &str| {
            !part.is_empty() && part != "." && part != ".." && !part.contains(MAIN_SEPARATOR)
        };
        if !object.is_empty() && !object.split('/').all(plain) {
            return Err(Error::validation(format!(
                "{object:?} is not a place on a device"
            )));
        }
        Ok(Self {
            device,
            object: object.to_owned(),
        })
    }

    /// The device itself: the root its files are listed under.
    pub fn root(device: VolumeId) -> Result<Self, Error> {
        Self::new(device, "")
    }

    /// The device's volume.
    pub fn device(&self) -> &VolumeId {
        &self.device
    }

    /// The object's place on the device, as the device port names it; empty for the device itself.
    pub fn object(&self) -> &str {
        &self.object
    }

    /// The object's name, the last part of its place; empty for the device itself.
    pub fn name(&self) -> &str {
        self.object.rsplit('/').next().unwrap_or(&self.object)
    }

    /// The folder the object is in; the device itself for an object at its root, and for itself.
    pub fn parent(&self) -> Self {
        Self {
            device: self.device.clone(),
            object: self
                .object
                .rsplit_once('/')
                .map_or_else(String::new, |(folder, _)| folder.to_owned()),
        }
    }

    /// The text the index and the catalog store, as the module documents it.
    pub fn stored(&self) -> String {
        let mut text = format!("{DEVICE_SCHEME}{}", self.device);
        for part in self.object.split('/').filter(|part| !part.is_empty()) {
            text.push(MAIN_SEPARATOR);
            text.push_str(part);
        }
        text
    }

    /// The locator a stored text names, or none when the text is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let rest = text.strip_prefix(DEVICE_SCHEME)?;
        let (device, object) = match rest.split_once(MAIN_SEPARATOR) {
            Some((device, object)) => (device, object),
            None => (rest, ""),
        };
        let object: Vec<&str> = if object.is_empty() {
            Vec::new()
        } else {
            object.split(MAIN_SEPARATOR).collect()
        };
        if object.iter().any(|part| part.contains('/')) {
            return None;
        }
        Self::new(VolumeId::parse(device).ok()?, &object.join("/")).ok()
    }
}

impl fmt::Display for DeviceLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.stored())
    }
}

/// Where a listed file is. In JSON it is one string: the absolute path, or the device locator's
/// stored form.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FileLocation {
    /// On a file system, at this path.
    Disk(PathBuf),
    /// On a connected device. Nothing on a file system is named by it.
    Device(DeviceLocator),
}

impl FileLocation {
    /// The location a stored or named text is: the locator when it is one, else the path.
    pub fn stored(text: &str) -> Self {
        match DeviceLocator::parse(text) {
            Some(locator) => Self::Device(locator),
            None => Self::Disk(PathBuf::from(text)),
        }
    }

    /// The location a client named as a path: a device locator's stored form names that device
    /// file, and anything else the path.
    pub fn named(path: &Path) -> Self {
        match path.to_str().and_then(DeviceLocator::parse) {
            Some(locator) => Self::Device(locator),
            None => Self::Disk(path.to_path_buf()),
        }
    }

    /// The text the index and the catalog store.
    pub fn text(&self) -> Cow<'_, str> {
        match self {
            Self::Disk(path) => path.to_string_lossy(),
            Self::Device(locator) => Cow::Owned(locator.stored()),
        }
    }

    /// The path, for a file on a file system; none for a device file. The only way from a
    /// location to something a file system call takes.
    pub fn disk(&self) -> Option<&Path> {
        match self {
            Self::Disk(path) => Some(path),
            Self::Device(_) => None,
        }
    }

    /// The path of a file that must be on a file system for what the caller is about to do;
    /// `source-unavailable`, naming the file, for a device file, which has to be read through its
    /// device.
    pub fn on_disk(&self) -> Result<&Path, Error> {
        self.disk().ok_or_else(|| {
            Error::source_unavailable(format!(
                "{self} is on a connected device, not on a file system"
            ))
        })
    }

    /// The locator, for a device file.
    pub fn device(&self) -> Option<&DeviceLocator> {
        match self {
            Self::Disk(_) => None,
            Self::Device(locator) => Some(locator),
        }
    }

    /// The file's name, where it has one.
    pub fn file_name(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Disk(path) => path.file_name().map(|name| name.to_string_lossy()),
            Self::Device(locator) => Some(locator.name())
                .filter(|name| !name.is_empty())
                .map(Cow::Borrowed),
        }
    }

    /// The folder the file is in.
    pub fn parent(&self) -> Self {
        match self {
            Self::Disk(path) => Self::Disk(path.parent().unwrap_or(Path::new("")).to_path_buf()),
            Self::Device(locator) => Self::Device(locator.parent()),
        }
    }
}

impl fmt::Display for FileLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disk(path) => path.display().fmt(f),
            Self::Device(locator) => locator.fmt(f),
        }
    }
}

impl From<PathBuf> for FileLocation {
    fn from(path: PathBuf) -> Self {
        Self::named(&path)
    }
}

impl From<&Path> for FileLocation {
    fn from(path: &Path) -> Self {
        Self::named(path)
    }
}

impl From<&PathBuf> for FileLocation {
    fn from(path: &PathBuf) -> Self {
        Self::named(path)
    }
}

impl From<&str> for FileLocation {
    fn from(text: &str) -> Self {
        Self::stored(text)
    }
}

impl From<String> for FileLocation {
    fn from(text: String) -> Self {
        Self::stored(&text)
    }
}

impl From<DeviceLocator> for FileLocation {
    fn from(locator: DeviceLocator) -> Self {
        Self::Device(locator)
    }
}

impl PartialEq<Path> for FileLocation {
    fn eq(&self, other: &Path) -> bool {
        self.disk() == Some(other)
    }
}

impl PartialEq<PathBuf> for FileLocation {
    fn eq(&self, other: &PathBuf) -> bool {
        self.disk() == Some(other.as_path())
    }
}

impl Serialize for FileLocation {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Disk(path) => path.serialize(serializer),
            Self::Device(locator) => serializer.serialize_str(&locator.stored()),
        }
    }
}

impl<'de> Deserialize<'de> for FileLocation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        PathBuf::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> VolumeId {
        device_volume("scripted:X100VI")
    }

    #[test]
    fn device_source_volume_is_stable_and_never_a_mounted_volumes() {
        let volume = device();
        assert_eq!(volume, device_volume("scripted:X100VI"));
        assert_ne!(volume, device_volume("scripted:Z6"));
        assert!(volume.is_device());
        assert_eq!(volume.as_str().len(), "volume-ptp".len() + 32);
        assert!(
            !volume.as_str().contains("X100VI"),
            "the identifier is hashed"
        );
        assert!(
            !VolumeId::parse("volume-dev0000000000000803")
                .unwrap()
                .is_device()
        );
        assert!(
            !VolumeId::parse(format!("volume-{}", "07".repeat(16)))
                .unwrap()
                .is_device()
        );
    }

    #[test]
    fn device_source_locator_round_trips_through_its_stored_form() {
        let file = DeviceLocator::new(device(), "DCIM/100_FUJI/DSCF0001.RAF").unwrap();
        assert_eq!(file.name(), "DSCF0001.RAF");
        assert_eq!(file.object(), "DCIM/100_FUJI/DSCF0001.RAF");
        assert_eq!(file.parent().object(), "DCIM/100_FUJI");
        let stored = file.stored();
        let separator = MAIN_SEPARATOR;
        assert_eq!(
            stored,
            format!(
                "device:{}{separator}DCIM{separator}100_FUJI{separator}DSCF0001.RAF",
                device()
            )
        );
        assert_eq!(DeviceLocator::parse(&stored), Some(file.clone()));
        assert_eq!(
            FileLocation::stored(&stored),
            FileLocation::Device(file.clone())
        );
        // The folder's stored form is the file's without its name, as a path's is.
        assert_eq!(
            format!("{}{separator}DSCF0001.RAF", file.parent().stored()),
            stored
        );
        let root = DeviceLocator::root(device()).unwrap();
        assert_eq!(root.stored(), format!("device:{}", device()));
        assert_eq!(DeviceLocator::parse(&root.stored()), Some(root.clone()));
        assert_eq!(file.parent().parent().parent(), root);
        assert_eq!(root.parent(), root);
        // JSON is the stored text, and reads back as the locator.
        let location = FileLocation::Device(file);
        let json = serde_json::to_value(&location).unwrap();
        assert_eq!(json, serde_json::Value::String(stored));
        assert_eq!(
            serde_json::from_value::<FileLocation>(json).unwrap(),
            location
        );
        let disk: FileLocation = serde_json::from_value(serde_json::json!("/card/a.jpg")).unwrap();
        assert_eq!(disk, FileLocation::Disk("/card/a.jpg".into()));
    }

    #[test]
    fn device_source_locator_refuses_what_is_not_a_place_on_a_device() {
        for object in ["/DCIM", "DCIM/", "DCIM//a.jpg", "DCIM/../a.jpg", "./a.jpg"] {
            assert!(DeviceLocator::new(device(), object).is_err(), "{object}");
        }
        let mounted = VolumeId::parse(format!("volume-{}", "07".repeat(16))).unwrap();
        assert!(DeviceLocator::new(mounted.clone(), "DCIM/a.jpg").is_err());
        for text in [
            "/Volumes/card/DCIM/a.jpg".to_owned(),
            "device:".to_owned(),
            "device:volume-x".to_owned(),
            format!("device:{mounted}{MAIN_SEPARATOR}a.jpg"),
            format!("device:{}{MAIN_SEPARATOR}{MAIN_SEPARATOR}a.jpg", device()),
            format!("device:{}{MAIN_SEPARATOR}..{MAIN_SEPARATOR}a.jpg", device()),
        ] {
            assert_eq!(DeviceLocator::parse(&text), None, "{text}");
        }
    }
}
