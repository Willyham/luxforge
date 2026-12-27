//! What Luxforge knows about the filesystem it browses: volumes, mounted camera cards, the indexed
//! folders a person added, and the roots the index lists.
//!
//! None of it is Luxforge's to keep except the list of indexed folders and the volumes that picks
//! and photographs live on, which the catalog records (`volumes`, `indexed_folders`); the rest is
//! the index's cache.
use super::{DeviceKey, FilePlace, FileSignature, HeaderMetadata, VolumeId};
use crate::SourceTag;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A volume as the catalog records it (`volumes`): where it is mounted, what it is called, whether
/// it is removable, the platform's own identifier where one exists, and when it was last seen
/// mounted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    pub id: VolumeId,
    pub mount_point: PathBuf,
    pub label: String,
    pub removable: bool,
    /// The platform's volume identifier (the volume UUID on macOS), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_id: Option<String>,
    pub last_seen_ms: i64,
}

/// A mounted volume with a `DCIM` folder, as `card.list` answers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Card {
    pub volume: Volume,
    pub dcim: PathBuf,
    /// Supported files listed, once the card has been listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u32>,
    /// The bodies' labels, once their headers have been read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<String>,
    /// How many events its files fall into, once organized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<u32>,
}

/// What `card.list` answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cards {
    pub cards: Vec<Card>,
}

/// What `device.list` answers: whether this host can reach cameras and phones connected by cable,
/// and those connected now, as the device port last reported them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceList {
    pub supported: bool,
    pub devices: Vec<ConnectedDevice>,
}

/// A camera or phone connected by cable, as `device.list` answers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectedDevice {
    pub device: DeviceSummary,
    pub state: ConnectedState,
    /// Whether it answers reads of part of a file; `null` until its session is open.
    pub part_reads: Option<bool>,
    /// Whether its files can be browsed and read now: it has reported some, or that it holds none.
    pub readable: bool,
    /// Whether it has reported every file it holds. Until then `files` and `hidden` grow, and a
    /// file not listed yet may still appear.
    pub listing_complete: bool,
    /// Supported files listed since it connected: all of them once `listing_complete`, else those
    /// found so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u32>,
    /// The bodies' labels, once their headers have been read.
    #[serde(default)]
    pub cameras: Vec<String>,
    /// Its items of kinds Luxforge does not list (videos, sidecars), once it has been listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<HiddenItems>,
    /// The USB link it negotiated, where the platform says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<ConnectedLink>,
}

/// The USB link a connected device negotiated, read once a connection from the computer's own USB
/// stack, never from the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectedLink {
    /// Megabits per second: 480 is USB 2, 5000 and more USB 3.
    pub mbit_per_s: u32,
    /// Whether another cable may make it faster: the device is linked at USB 2 speed, declares a
    /// USB version that USB 3 devices declare there, and the computer has a USB 3 port for it. A
    /// hint: nothing is refused for it.
    pub slow: bool,
}

/// A connected device's identity: the id its places and its volume are named by, its own name and
/// what the platform says it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceSummary {
    pub id: DeviceKey,
    pub name: String,
    pub kind: ConnectedKind,
}

/// What the platform says a connected device is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectedKind {
    Camera,
    Phone,
}

/// Where a connected device stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectedState {
    /// Listed; its files browse from the index.
    Ready,
    /// Its session is opening, its files are still being reported, or it is being listed;
    /// `readable` says whether it browses already.
    Listing,
    /// It refuses access until it is unlocked or trusts this computer.
    Locked,
    /// It is connected but cannot be read: its session failed.
    Unavailable,
}

/// How many of a device's items are of kinds Luxforge does not list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HiddenItems {
    pub count: u32,
}

/// A volume as `volume.list` answers it: mounted now, or known to the catalog (a pick or a
/// photograph lives on it) and not mounted, which is offline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeState {
    pub volume: Volume,
    /// Not mounted now; its `last_seen_ms` says when it last was.
    pub offline: bool,
    /// Mounted with a `DCIM` folder: a camera card, listed by `card.list` too.
    pub card: bool,
    /// The startup disk.
    pub startup: bool,
}

/// What `volume.list` answers: the mounted volumes in the platform's order, the startup disk
/// first, then the known volumes that are offline.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Volumes {
    pub volumes: Vec<VolumeState>,
}

/// One subfolder, as `disk.folders` answers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskFolder {
    pub name: String,
    pub path: PathBuf,
}

/// What `disk.folders` answers: a folder's immediate subfolders in name order, without what
/// indexing skips, and whether the listing stopped at its bound.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskFolders {
    pub path: PathBuf,
    pub folders: Vec<DiskFolder>,
    #[serde(default)]
    pub truncated: bool,
}

/// A folder on disk the person added for events (`indexed_folders`), with its subfolders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexedFolder {
    pub path: PathBuf,
    pub volume_id: VolumeId,
    pub added_ms: i64,
    pub actor: String,
}

/// An indexed folder as `index.folders` answers it: the record, whether its volume is mounted, what
/// its last listing found, and whether the index lane follows its changes as they happen, with why
/// not when it does not. (Not `deny_unknown_fields`, which serde does not support beside
/// `flatten`.)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedFolderState {
    #[serde(flatten)]
    pub folder: IndexedFolder,
    pub offline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed_ms: Option<i64>,
    /// Whether the platform's change notifications keep the folder's rows current now.
    #[serde(default)]
    pub watching: bool,
    /// Why they do not, when they do not: not watched yet, offline, on a network volume, or a
    /// platform limit reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unwatched: Option<String>,
    /// A listing the index lane ran on its own was cancelled or failed, so the folder's rows may
    /// miss what changed: it is listed again on its next change or as the catalog next opens, and
    /// is current once a listing of it completes. Omitted while it is current.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

/// What `index.add-folder` answers: the library change, the folder, the `index.refresh` job that
/// lists it, and whether this is a retry's answer (as `change.deduplicated` says too).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexFolderAnswer {
    pub change: super::LibraryAnswer,
    pub folder: IndexedFolderState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<crate::JobId>,
    #[serde(default)]
    pub deduplicated: bool,
}

/// What `index.folders` answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexFolders {
    pub folders: Vec<IndexedFolderState>,
}

/// An `index.refresh` job's result: what the listing found against what the index held.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexReport {
    /// The roots listed.
    pub roots: Vec<PathBuf>,
    /// Supported files found.
    pub files: u32,
    /// New rows, rows whose signature changed and were read again, rows carried across a move by
    /// file identity, rows dropped because their file vanished, and files whose header could not
    /// be read.
    pub added: u32,
    pub changed: u32,
    pub moved: u32,
    pub removed: u32,
    pub unreadable: u32,
    /// Headers read: the new and changed files' (an unchanged file's header is never read again).
    #[serde(default)]
    pub headers_read: u32,
    /// Subfolders that could not be read (no permission) and were skipped.
    #[serde(default)]
    pub unreadable_folders: u32,
    /// Roots not listed because their volume is not mounted; their rows stay, offline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offline: Vec<PathBuf>,
    /// Roots not listed because they are gone from a mounted volume; their rows stay until they
    /// are listed again or removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<PathBuf>,
    /// A connected device's listing: the items on it that are not of a kind the index lists
    /// (HEIC, video and the like), which no row names. Omitted for a listing of a disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<u32>,
    /// A connected device's listing that left its headers pending, and why: the device answers no
    /// part reads, so a header waits for its whole file to be fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers_pending: Option<String>,
    /// `false` when a connected device was still reporting its files as the job ended: `files` and
    /// `hidden` are those found so far, nothing was removed, and another job goes on. Omitted once
    /// a listing is complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing_complete: Option<bool>,
}

/// A `device.sync` or `card.sync` job's result: what copying everything off a device or a card into
/// `folder` came to. It names the device by `device_id` or the card by `volume_id`. Every
/// file is counted once: copied, skipped, or not copied (`not_copied`: the conflicts, the failures
/// and what `stopped` left).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<DeviceKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<VolumeId>,
    pub folder: PathBuf,
    /// The files the source's listing reported, but names starting with `.`; or, when the request
    /// named targets, those.
    pub files: u32,
    pub copied: u32,
    /// Files already at their place with the source file's length.
    pub skipped: u32,
    pub not_copied: u32,
    /// Files whose place holds something else, left as it is, and the first of their paths on the
    /// source.
    pub conflict_count: u32,
    pub conflicts: Vec<String>,
    /// Files that could not be copied, and the first of them with why.
    pub failed_count: u32,
    pub failed: Vec<SyncFailure>,
    /// The bytes copied.
    pub bytes: u64,
    /// Why the copy ended before every file was reached, when it did: the device or card was
    /// disconnected, the device locked, or the folder's volume filled up or went away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
}

/// One file a sync could not copy: its path on the device or card, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncFailure {
    pub path: String,
    pub error: String,
}

/// What `index.refresh` lists again: one indexed folder, a card, any folder being browsed, every
/// indexed folder, or a connected camera or phone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum IndexSource {
    IndexedFolder { path: PathBuf },
    Card { volume_id: VolumeId },
    Folder { path: PathBuf },
    AllIndexed,
    Device { device_id: DeviceKey },
}

/// What the index knows of one file's header (`files.header_state`).
#[derive(Clone, Debug, PartialEq)]
pub enum HeaderState {
    /// Read: what the header says.
    Ok(Box<HeaderMetadata>),
    /// Listed, header not read yet.
    Pending,
    /// The header could not be read; the error says why. The file is still listed, and shown as
    /// unreadable.
    Unreadable(String),
}

impl HeaderState {
    /// The state as the index stores it.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ok(_) => "ok",
            Self::Pending => "pending",
            Self::Unreadable(_) => "unreadable",
        }
    }

    /// The header when it has been read.
    pub fn header(&self) -> Option<&HeaderMetadata> {
        match self {
            Self::Ok(header) => Some(header),
            _ => None,
        }
    }
}

/// One file as the index records it (`files`): where it is, its signature, its kind and what its
/// header says. A connected device's file is at a device place, its signature its length and its
/// file dates (modified as `modified_ns`, created as `born_ns`), with no identity.
#[derive(Clone, Debug, PartialEq)]
pub struct FileRecord {
    pub path: FilePlace,
    /// The directory it is in.
    pub folder: FilePlace,
    /// Its file name.
    pub name: String,
    pub volume_id: VolumeId,
    pub signature: FileSignature,
    /// Its birth time ([`born_ns`](super::born_ns)), where the file system records one: what
    /// tells this file moved from a file new with this file's identity once this file is gone.
    pub born_ns: Option<i64>,
    pub kind: SourceTag,
    pub header: HeaderState,
    /// When a listing last wrote its row: found it new, changed or moved. An unchanged file's row
    /// is not written again.
    pub last_seen_ms: i64,
}

/// One root the index lists (`roots`): an indexed folder, a card or a folder being browsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexRoot {
    pub path: PathBuf,
    pub kind: RootKind,
    pub volume_id: VolumeId,
    /// When its last complete listing finished; none before the first.
    pub listed_ms: Option<i64>,
    /// Supported files that listing found.
    pub file_count: Option<u32>,
    /// Its volume is not mounted: its cached rows and previews stay browsable.
    pub offline: bool,
}

/// Why the index lists a root (`roots.kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RootKind {
    /// An indexed folder: organized into events, watched for changes.
    Indexed,
    /// A mounted camera card: organized into events, listed again when it mounts.
    Card,
    /// A folder opened from On disk: listed while it is browsed, in no event.
    Browsed,
    /// A connected camera or phone (`device:<id>`): organized into events while it is connected,
    /// as a card is, and listed again when it connects. Its root names no folder on disk.
    Device,
}

impl RootKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Indexed => "indexed",
            Self::Card => "card",
            Self::Browsed => "browsed",
            Self::Device => "device",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Indexed, Self::Card, Self::Browsed, Self::Device]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

/// Broad filesystem containers are navigable, but must not start a recursive photo scan.
/// `home` is supplied by the host; known user-parent layouts cover other users and platforms.
pub fn broad_folder(path: &std::path::Path, home: Option<&std::path::Path>) -> bool {
    if path.parent().is_none() || home.is_some_and(|home| home.starts_with(path)) {
        return true;
    }
    let spelling = path.to_string_lossy().replace('\\', "/");
    let parts: Vec<_> = spelling
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let parts: Vec<_> = parts.iter().map(|part| part.to_ascii_lowercase()).collect();
    let parts = parts.as_slice();
    match parts {
        [drive] if drive.ends_with(':') => true,
        [root] if ["users", "home", "root", "volumes"].contains(&root.as_str()) => true,
        [root, _] if ["users", "home", "volumes"].contains(&root.as_str()) => true,
        [root, users, _] if root == "home" && users == "users" => true,
        [drive, users]
            if drive.ends_with(':')
                && ["users", "documents and settings"].contains(&users.as_str()) =>
        {
            true
        }
        [drive, users, _]
            if drive.ends_with(':')
                && ["users", "documents and settings"].contains(&users.as_str()) =>
        {
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod broad_folder_tests {
    use super::*;
    use std::path::Path;
    #[test]
    fn roots_and_user_containers_are_navigable_without_recursive_scanning() {
        for path in [
            "/",
            "/Users",
            "/Users/alice",
            "/home",
            "/home/alice",
            "/home/users",
            "/home/users/alice",
            "/root",
            "/Volumes",
            "/Volumes/Photos",
            "C:/",
            "C:/Users",
            "C:/Users/Alice",
            "C:\\Users\\Alice",
        ] {
            assert!(broad_folder(Path::new(path), None), "{path}");
        }
        for path in [
            "/Users/alice/Pictures",
            "/home/alice/trip",
            "/home/users/alice/trip",
            "/Volumes/Photos/trip",
            "C:/Users/Alice/Pictures",
            "/photos/users",
            "/tmp/luxforge",
        ] {
            assert!(!broad_folder(Path::new(path), None), "{path}");
        }
        let home = Path::new("/custom/accounts/alice");
        assert!(broad_folder(home, Some(home)));
        assert!(broad_folder(Path::new("/custom/accounts"), Some(home)));
        assert!(!broad_folder(&home.join("Pictures"), Some(home)));
    }
}
