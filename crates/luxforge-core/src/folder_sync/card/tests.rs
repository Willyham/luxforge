//! Copying everything off a card into a folder, without an owner: a scratch folder with a `DCIM`
//! tree stands in for the card.
use super::*;
use crate::{ErrorKind, catalog_types::SyncReport, jobs::JobControl};
use std::{
    collections::BTreeMap,
    fs,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RAW: &str = "DCIM/100_FUJI/DSCF0001.RAF";
const VIDEO: &str = "DCIM/101_FUJI/DSCF0002.MOV";
const OTHER: &str = "PRIVATE/settings.dat";

fn taken() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_790_000_000)
}

/// A card and a folder to copy it to, side by side.
struct Rig {
    dir: PathBuf,
    card: PathBuf,
    folder: PathBuf,
}

impl Rig {
    /// A card with a photograph, a video, another file, and what a card carries of its own.
    fn new(name: &str) -> Self {
        let dir = luxforge_testbase::paths::temp_dir(&format!("card-sync-{name}"))
            .canonicalize()
            .unwrap();
        let rig = Self {
            card: dir.join("Untitled"),
            folder: dir.join("Backup"),
            dir,
        };
        rig.put(RAW, &[1; 5000]);
        let raw = File::options()
            .write(true)
            .open(rig.card.join(RAW))
            .unwrap();
        raw.set_modified(taken()).unwrap();
        rig.put(VIDEO, &[2; 7000]);
        rig.put(OTHER, b"other");
        for system in [
            ".Spotlight-V100/store.db",
            ".fseventsd/0001",
            ".Trashes/501/DSCF0009.RAF",
            "System Volume Information/IndexerVolumeGuid",
            "DCIM/100_FUJI/._DSCF0001.RAF",
        ] {
            rig.put(system, b"system");
        }
        rig
    }

    fn put(&self, path: &str, bytes: &[u8]) {
        let at = self.card.join(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, bytes).unwrap();
    }

    fn source(&self) -> CardFiles {
        let volume = VolumeId::parse(format!("volume-{}", "07".repeat(16))).unwrap();
        CardFiles::at(volume, &self.card).unwrap()
    }

    fn sync(&self, control: &Arc<JobControl>) -> FolderSync {
        FolderSync {
            control: control.clone(),
            label: "Untitled".into(),
            folder: self.folder.clone(),
            only: None,
        }
    }

    fn run(&self) -> SyncReport {
        self.sync(&JobControl::new()).run(self.source()).unwrap()
    }

    /// Every file under `root`, hidden ones included, with its bytes and date.
    fn files(root: &Path) -> BTreeMap<String, (Vec<u8>, SystemTime)> {
        let mut out = BTreeMap::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.map(Result::unwrap) {
                let path = entry.path();
                let metadata = path.symlink_metadata().unwrap();
                if metadata.is_dir() {
                    folders.push(path);
                } else if metadata.is_file() {
                    let name = named(path.strip_prefix(root).unwrap()).unwrap();
                    let bytes = fs::read(&path).unwrap();
                    out.insert(name, (bytes, metadata.modified().unwrap()));
                }
            }
        }
        out
    }

    fn copied(&self) -> Vec<String> {
        Self::files(&self.folder).into_keys().collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Everything but hidden and system entries and links lands at the card's own places with its bytes
/// and date, a second sync skips it all, and the card is as it was.
#[test]
fn card_sync_mirrors_everything_and_a_second_sync_skips_it() {
    let rig = Rig::new("mirror");
    #[cfg(unix)]
    std::os::unix::fs::symlink(rig.card.join("DCIM"), rig.card.join("Loop")).unwrap();
    let before = Rig::files(&rig.card);
    let report = rig.run();
    assert_eq!((report.files, report.copied, report.not_copied), (3, 3, 0));
    assert_eq!(report.bytes, 12_005);
    assert_eq!(report.device_id, None);
    assert!(report.volume_id.is_some());
    let copies = Rig::files(&rig.folder);
    assert_eq!(copies.keys().collect::<Vec<_>>(), [RAW, VIDEO, OTHER]);
    for (path, copy) in &copies {
        assert_eq!(copy, &before[path], "{path}");
    }
    assert_eq!(copies[RAW].1, taken());

    let mut again = rig.source();
    again.before_read = Some(Box::new(|path| panic!("{path} is read again")));
    let report = rig.sync(&JobControl::new()).run(again).unwrap();
    assert_eq!((report.files, report.copied, report.skipped), (3, 0, 3));
    assert_eq!(Rig::files(&rig.card), before);
}

/// A file of the same name and another length is left as it is while the rest are copied.
#[test]
fn card_sync_leaves_a_different_file_at_its_place_alone() {
    let rig = Rig::new("conflict");
    let at = rig.folder.join(RAW);
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    fs::write(&at, b"the person's own").unwrap();
    let report = rig.run();
    assert_eq!(fs::read(&at).unwrap(), b"the person's own");
    assert_eq!(report.conflicts, [RAW]);
    assert_eq!((report.copied, report.not_copied), (2, 1));
    assert_eq!(rig.copied(), [RAW, VIDEO, OTHER]);
}

/// Named files are copied alone, and one the card no longer holds is a failure.
#[test]
fn card_sync_copies_only_the_files_it_is_given() {
    let rig = Rig::new("only");
    let gone = "DCIM/100_FUJI/DSCF0009.RAF";
    let mut sync = rig.sync(&JobControl::new());
    sync.only = Some(Arc::new([RAW, gone].map(str::to_owned).into()));
    let report = sync.run(rig.source()).unwrap();
    assert_eq!((report.files, report.copied, report.not_copied), (2, 1, 1));
    assert_eq!(report.failed[0].path, gone);
    assert_eq!(report.failed[0].error, "it is no longer on Untitled");
    assert_eq!(rig.copied(), [RAW]);
}

/// A cancel in the middle of a file keeps the finished copy and leaves nothing of the other.
#[test]
fn card_sync_a_cancel_leaves_no_partial_file() {
    let rig = Rig::new("cancel");
    let control = JobControl::new();
    let mut card = rig.source();
    let cancels = control.clone();
    let reads = std::cell::Cell::new(0);
    card.before_read = Some(Box::new(move |path| {
        if path == VIDEO {
            reads.set(reads.get() + 1);
            if reads.get() == 2 {
                cancels.cancel("the test");
            }
        }
        Ok(())
    }));
    let error = rig.sync(&control).run(card).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(rig.copied(), [RAW]);
}

/// A card taken out in the middle of a file ends the sync with what it copied, says how many were
/// not, and leaves no partial file.
#[test]
fn card_sync_an_ejected_card_ends_with_what_it_copied() {
    let rig = Rig::new("ejected");
    let mut card = rig.source();
    let (root, away) = (rig.card.clone(), rig.dir.join("away"));
    card.before_read = Some(Box::new(move |path| {
        if path != VIDEO {
            return Ok(());
        }
        fs::rename(&root, &away).unwrap();
        Err(IoError::other("the card is gone"))
    }));
    let report = rig.sync(&JobControl::new()).run(card).unwrap();
    assert_eq!(report.stopped.as_deref(), Some("Untitled was disconnected"));
    assert_eq!((report.files, report.copied, report.not_copied), (3, 1, 2));
    assert_eq!(rig.copied(), [RAW]);
}

/// A file whose bytes are not the listed length any more is a failure, and the rest are copied.
#[test]
fn card_sync_refuses_a_file_that_changed() {
    let rig = Rig::new("changed");
    let mut card = rig.source();
    let at = rig.card.join(VIDEO);
    card.before_read = Some(Box::new(move |path| {
        if path == VIDEO {
            fs::write(&at, b"shorter").unwrap();
        }
        Ok(())
    }));
    let report = rig.sync(&JobControl::new()).run(card).unwrap();
    assert_eq!((report.copied, report.failed_count), (2, 1));
    assert_eq!(report.failed[0].path, VIDEO);
    assert_eq!(rig.copied(), [RAW, OTHER]);
}

/// A place on the card is known whether it exists or not, and through a link; and a link in the
/// folder that leads back to the card is never written through.
#[cfg(unix)]
#[test]
fn card_sync_never_writes_on_the_card() {
    let rig = Rig::new("held");
    let link = rig.dir.join("link");
    std::os::unix::fs::symlink(&rig.card, &link).unwrap();
    let card = rig.source();
    assert!(card.holds(&rig.card));
    assert!(card.holds(&rig.card.join("DCIM/new/folder")));
    assert!(card.holds(&link.join("Backup")));
    assert!(!card.holds(&rig.folder));
    assert!(!card.holds(&rig.dir.join("Untitled 2")));

    fs::create_dir_all(&rig.folder).unwrap();
    std::os::unix::fs::symlink(rig.card.join("PRIVATE"), rig.folder.join("DCIM")).unwrap();
    let before = Rig::files(&rig.card);
    let report = rig.run();
    assert_eq!((report.copied, report.failed_count), (1, 2), "{report:?}");
    assert_eq!(Rig::files(&rig.card), before);
    assert!(!rig.card.join("PRIVATE/100_FUJI").exists());
}
