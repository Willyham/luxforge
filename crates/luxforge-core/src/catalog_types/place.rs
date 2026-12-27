//! Where a file is: a path on disk, or an object on a connected camera or phone
//! (`docs/design/connected-cameras.md`, "Devices").
//!
//! A device's file has no path. It is named by a [`DeviceLocator`]: the device's identity and the
//! object's place on it (`DCIM/100_FUJI/DSCF0001.RAF`). The index, views and picks carry a file's
//! place as a [`FilePlace`], so a locator is a different type from a path wherever it travels and no
//! filesystem call can receive one: only [`FilePlace::disk`] gives a [`Path`], and it gives none for a
//! device's file.
//!
//! **Stored and on the wire** a place is one string. A path on disk is its absolute path, as before;
//! a device's file is `device:<device id>/<object path>`, which is never an absolute path on any
//! platform (it starts with neither a separator nor a drive), so a pick on a device file fits the
//! catalog's existing `picks.path` column and no reader of that column can take it for a file on
//! disk. [`FilePlace::from_stored`] is the one place the text is read back into a place.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    fmt,
    path::{Path, PathBuf},
};

pub use luxforge_devices::DeviceId;

use super::VolumeId;

/// How a stored device place starts.
pub const DEVICE_SCHEME: &str = "device:";

/// A connected device's identity as the API and the index name it: the port's [`DeviceId`], 32
/// lowercase hexadecimal digits, the same on every connection of the same device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceKey(pub DeviceId);

impl DeviceKey {
    pub fn parse(text: &str) -> Result<Self, crate::Error> {
        DeviceId::from_hex(text).map(Self).ok_or_else(|| {
            crate::Error::validation(format!(
                "device id {text} is not 32 lowercase hexadecimal digits"
            ))
        })
    }

    pub fn to_hex(self) -> String {
        self.0.to_hex()
    }

    /// The device as a volume of the index and the catalog (`volume-device-<id>`): what its files'
    /// rows, its picks and its root name as their volume.
    pub fn volume_id(self) -> VolumeId {
        VolumeId::parse(format!("{}device-{}", VolumeId::PREFIX, self.to_hex()))
            .expect("32 hex digits make a volume identity")
    }

    /// The device whose volume is `volume`, when it is a device's.
    pub fn of_volume(volume: &VolumeId) -> Option<Self> {
        volume
            .as_str()
            .strip_prefix(VolumeId::PREFIX)?
            .strip_prefix("device-")
            .and_then(DeviceId::from_hex)
            .map(Self)
    }

    /// The root the index lists the device's files under: `device:<id>`, every file's place
    /// beneath it.
    pub fn root(self) -> DeviceLocator {
        DeviceLocator {
            device: self,
            path: String::new(),
        }
    }
}

impl fmt::Display for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for DeviceKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for DeviceKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(|error| serde::de::Error::custom(error.detail))
    }
}

/// A file or folder on a connected device: the device and the object's place on it,
/// `/`-separated, without a leading or trailing `/` (empty for the device's root).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceLocator {
    pub device: DeviceKey,
    pub path: String,
}

impl DeviceLocator {
    /// The object at `path` on `device`; refused when the path is not a plain relative one (no
    /// empty, `.` or `..` part).
    pub fn new(device: DeviceKey, path: &str) -> Result<Self, crate::Error> {
        let path = path.trim_matches('/');
        if !path.is_empty()
            && path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(crate::Error::validation(format!(
                "{path} is not a place on a device"
            )));
        }
        Ok(Self {
            device,
            path: path.to_owned(),
        })
    }

    /// The folder it is in: the device's root for an object at the root.
    pub fn folder(&self) -> Self {
        Self {
            device: self.device,
            path: self
                .path
                .rsplit_once('/')
                .map_or_else(String::new, |(folder, _)| folder.to_owned()),
        }
    }

    /// Its last part: the file's name.
    pub fn name(&self) -> &str {
        self.path
            .rsplit_once('/')
            .map_or(&self.path, |(_, name)| name)
    }

    /// The object `name` inside this folder.
    pub fn join(&self, name: &str) -> Self {
        Self {
            device: self.device,
            path: if self.path.is_empty() {
                name.to_owned()
            } else {
                format!("{}/{name}", self.path)
            },
        }
    }

    /// The text it is stored and answered as: `device:<id>` for the root, else
    /// `device:<id>/<path>`.
    pub fn to_stored(&self) -> String {
        if self.path.is_empty() {
            format!("{DEVICE_SCHEME}{}", self.device)
        } else {
            format!("{DEVICE_SCHEME}{}/{}", self.device, self.path)
        }
    }

    /// Read a place written by [`Self::to_stored`].
    fn from_stored(text: &str) -> Option<Self> {
        let rest = text.strip_prefix(DEVICE_SCHEME)?;
        let (id, path) = rest.split_once('/').unwrap_or((rest, ""));
        let device = DeviceKey(DeviceId::from_hex(id)?);
        Self::new(device, path).ok()
    }
}

impl fmt::Display for DeviceLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_stored())
    }
}

/// Where a file the index, a view or a pick names is: on disk, or on a connected device.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FilePlace {
    Disk(PathBuf),
    Device(DeviceLocator),
}

impl FilePlace {
    /// Read a place as the index and the catalog store it and a client names it: a device place
    /// when it is written as one ([`DeviceLocator::to_stored`]), else a path on disk. The one place
    /// stored text becomes a place.
    pub fn from_stored(text: impl Into<String>) -> Self {
        let text = text.into();
        match DeviceLocator::from_stored(&text) {
            Some(locator) => Self::Device(locator),
            None => Self::Disk(PathBuf::from(text)),
        }
    }

    /// The text it is stored and answered as.
    pub fn to_stored(&self) -> String {
        match self {
            Self::Disk(path) => path.to_string_lossy().into_owned(),
            Self::Device(locator) => locator.to_stored(),
        }
    }

    /// Its path when it is on disk: the only way a place reaches a filesystem call. A device's
    /// file has none.
    pub fn disk(&self) -> Option<&Path> {
        match self {
            Self::Disk(path) => Some(path),
            Self::Device(_) => None,
        }
    }

    /// Its path on disk, or `unsupported-input` naming what reads only files on disk (`what`, such
    /// as "merging"): a connected device's file is read through the device port, never a path.
    pub fn on_disk(&self, what: &str) -> Result<&Path, crate::Error> {
        self.disk().ok_or_else(|| self.device_refusal(what))
    }

    /// [`Self::on_disk`], taking the place.
    pub fn into_disk(self, what: &str) -> Result<PathBuf, crate::Error> {
        match self {
            Self::Disk(path) => Ok(path),
            Self::Device(_) => Err(self.device_refusal(what)),
        }
    }

    fn device_refusal(&self, what: &str) -> crate::Error {
        crate::Error::unsupported_input(format!(
            "{} is on a connected camera or phone, and {what} reads only files on disk",
            self.display()
        ))
    }

    /// Its locator when it is on a device.
    pub fn device(&self) -> Option<&DeviceLocator> {
        match self {
            Self::Disk(_) => None,
            Self::Device(locator) => Some(locator),
        }
    }

    /// The file's name, its last part.
    pub fn file_name(&self) -> Option<String> {
        match self {
            Self::Disk(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            Self::Device(locator) => (!locator.path.is_empty()).then(|| locator.name().to_owned()),
        }
    }

    /// The folder it is in.
    pub fn parent(&self) -> Option<Self> {
        match self {
            Self::Disk(path) => path.parent().map(|parent| Self::Disk(parent.to_path_buf())),
            Self::Device(locator) => {
                (!locator.path.is_empty()).then(|| Self::Device(locator.folder()))
            }
        }
    }

    /// The file `name` in this folder.
    pub fn join(&self, name: &str) -> Self {
        match self {
            Self::Disk(path) => Self::Disk(path.join(name)),
            Self::Device(locator) => Self::Device(locator.join(name)),
        }
    }

    /// Whether this place is `folder` or inside it, part by part, as a path's `starts_with` is.
    pub fn starts_with(&self, folder: &FilePlace) -> bool {
        match (self, folder) {
            (Self::Disk(path), Self::Disk(folder)) => path.starts_with(folder),
            (Self::Device(this), Self::Device(folder)) => {
                this.device == folder.device
                    && (folder.path.is_empty()
                        || this.path == folder.path
                        || this
                            .path
                            .strip_prefix(&folder.path)
                            .is_some_and(|rest| rest.starts_with('/')))
            }
            _ => false,
        }
    }

    /// The extension of its name, as written.
    pub fn extension(&self) -> Option<String> {
        let name = self.file_name()?;
        let (stem, extension) = name.rsplit_once('.')?;
        (!stem.is_empty()).then(|| extension.to_owned())
    }

    /// Something to show for it: the path, or the stored locator.
    pub fn display(&self) -> impl fmt::Display + '_ {
        PlaceDisplay(self)
    }
}

struct PlaceDisplay<'a>(&'a FilePlace);

impl fmt::Display for PlaceDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            FilePlace::Disk(path) => path.display().fmt(f),
            FilePlace::Device(locator) => locator.fmt(f),
        }
    }
}

impl From<PathBuf> for FilePlace {
    fn from(path: PathBuf) -> Self {
        Self::Disk(path)
    }
}

impl From<&Path> for FilePlace {
    fn from(path: &Path) -> Self {
        Self::Disk(path.to_path_buf())
    }
}

impl From<DeviceLocator> for FilePlace {
    fn from(locator: DeviceLocator) -> Self {
        Self::Device(locator)
    }
}

/// Stored text read back: [`FilePlace::from_stored`].
impl From<String> for FilePlace {
    fn from(text: String) -> Self {
        Self::from_stored(text)
    }
}

impl From<&str> for FilePlace {
    fn from(text: &str) -> Self {
        Self::from_stored(text)
    }
}

impl Serialize for FilePlace {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            // As a path always was, so a path that is not valid Unicode keeps serde's own refusal.
            Self::Disk(path) => path.serialize(serializer),
            Self::Device(locator) => serializer.serialize_str(&locator.to_stored()),
        }
    }
}

impl<'de> Deserialize<'de> for FilePlace {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from_stored(String::deserialize(deserializer)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> DeviceKey {
        DeviceKey(DeviceId::derive("scripted", "X100VI"))
    }

    /// A device place round-trips through its stored text, is never an absolute path on any
    /// platform, and gives no path to a filesystem call; a path on disk stays a path.
    #[test]
    fn device_source_a_locator_is_stored_as_text_that_is_never_a_path_on_disk() {
        let locator = DeviceLocator::new(key(), "DCIM/100_FUJI/DSCF0001.RAF").unwrap();
        let place = FilePlace::from(locator.clone());
        let stored = place.to_stored();
        assert_eq!(
            stored,
            format!("device:{}/DCIM/100_FUJI/DSCF0001.RAF", key().to_hex())
        );
        assert!(!Path::new(&stored).is_absolute());
        assert!(!stored.starts_with('/') && !stored.starts_with('\\'));
        assert_eq!(FilePlace::from_stored(stored.clone()), place);
        assert_eq!(place.disk(), None, "no path reaches a filesystem call");
        assert_eq!(place.file_name().as_deref(), Some("DSCF0001.RAF"));
        assert_eq!(place.extension().as_deref(), Some("RAF"));
        assert_eq!(
            place.parent().unwrap().to_stored(),
            format!("device:{}/DCIM/100_FUJI", key().to_hex())
        );
        assert!(place.starts_with(&FilePlace::Device(key().root())));
        assert!(!place.starts_with(&FilePlace::Device(locator.folder().join("100"))));
        assert_eq!(
            serde_json::to_value(&place).unwrap(),
            serde_json::Value::String(stored.clone())
        );
        assert_eq!(
            serde_json::from_value::<FilePlace>(serde_json::Value::String(stored)).unwrap(),
            place
        );

        let disk = FilePlace::from_stored("/Volumes/CARD/DCIM/100_FUJI/DSCF0001.RAF");
        assert_eq!(
            disk.disk(),
            Some(Path::new("/Volumes/CARD/DCIM/100_FUJI/DSCF0001.RAF"))
        );
        // Text that only looks like a device place is a path, which every reader refuses as a
        // relative one.
        for text in ["device:nothex/DCIM/a.jpg", "device:", "device:00/a.jpg"] {
            assert!(FilePlace::from_stored(text).device().is_none(), "{text}");
        }
        assert!(DeviceLocator::new(key(), "DCIM/../a.jpg").is_err());
        assert_eq!(DeviceKey::of_volume(&key().volume_id()), Some(key()));
        assert_eq!(
            DeviceKey::of_volume(&VolumeId::parse("volume-0123456789").unwrap()),
            None
        );
    }
}
