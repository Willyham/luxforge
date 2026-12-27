//! Copying everything off a scripted device into a folder, without an owner.
use super::*;
use crate::{ErrorKind, catalog_types::SyncReport, jobs::JobControl};
use luxforge_devices::{
    DeviceId, DevicePort,
    scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest},
};
use luxforge_test_macros::slow;
use luxforge_testbase::Gate;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{Receiver, sync_channel},
    },
    time::{SystemTime, UNIX_EPOCH},
};

const RAW: &str = "DCIM/100_FUJI/DSCF0001.RAF";
const VIDEO: &str = "DCIM/101_FUJI/DSCF0002.MOV";

fn bytes(seed: u32, len: usize) -> Vec<u8> {
    (0..len as u32)
        .map(|at| (at.wrapping_mul(31) + seed) as u8)
        .collect()
}

fn taken() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_790_000_000)
}

/// A folder to copy to, and the port of one connected device.
struct Rig {
    dir: PathBuf,
    port: ScriptedDevices,
    id: DeviceId,
    _events: Receiver<luxforge_devices::DeviceEvent>,
}

impl Rig {
    fn new(name: &str, device: ScriptedDevice) -> Self {
        let (events, received) = sync_channel(64);
        let port = ScriptedDevices::new(events);
        let id = port.connect(device);
        Self {
            dir: luxforge_testbase::paths::temp_dir(&format!("device-sync-{name}")),
            port,
            id,
            _events: received,
        }
    }

    fn sync(&self, control: &Arc<JobControl>) -> FolderSync {
        FolderSync {
            control: control.clone(),
            label: "X100VI".into(),
            folder: self.dir.clone(),
            only: None,
        }
    }

    fn device(&self) -> DeviceFiles {
        DeviceFiles {
            device: self.port.device(self.id).expect("connected"),
            key: DeviceKey(self.id),
            part_reads: None,
        }
    }

    fn run(&self) -> SyncReport {
        self.sync(&JobControl::new()).run(self.device()).unwrap()
    }

    /// Every file under the folder, hidden ones included, by its path in it.
    fn files(&self) -> Vec<String> {
        fn walk(root: &Path, at: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(at).unwrap().map(Result::unwrap) {
                if entry.file_type().unwrap().is_dir() {
                    walk(root, &entry.path(), out);
                } else {
                    let path = entry.path();
                    let place = path.strip_prefix(root).unwrap();
                    out.push(place.to_str().unwrap().replace('\\', "/"));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.dir, &self.dir, &mut out);
        out.sort();
        out
    }

    /// What the device was asked for beyond its listings.
    fn asked(&self) -> Vec<ScriptedRequest> {
        self.port
            .requests(self.id)
            .into_iter()
            .filter(|request| *request != ScriptedRequest::List)
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A photograph, a video longer than one range, and a hidden file.
fn camera(video: &[u8]) -> ScriptedDevice {
    ScriptedDevice::camera("X100VI")
        .file(ScriptedFile::new(RAW, bytes(1, 5000)).dates(taken(), taken()))
        .file(ScriptedFile::new(VIDEO, video.to_vec()))
        .file(ScriptedFile::new("DCIM/.Trashes", vec![0; 10]))
}

/// Photographs and videos land at the camera's own places with its bytes and date, hidden files are
/// left out, and a second sync reads nothing.
#[test]
fn device_sync_mirrors_everything_and_a_second_sync_skips_it() {
    let video = bytes(2, MAX_READ as usize + 7);
    let rig = Rig::new("mirror", camera(&video));
    let report = rig.run();
    assert_eq!((report.files, report.copied, report.skipped), (2, 2, 0));
    assert_eq!(report.bytes, 5000 + video.len() as u64);
    assert_eq!((report.not_copied, &report.stopped), (0, &None));
    assert_eq!(rig.files(), [RAW, VIDEO]);
    assert_eq!(fs::read(rig.dir.join(RAW)).unwrap(), bytes(1, 5000));
    assert!(fs::read(rig.dir.join(VIDEO)).unwrap() == video);
    let modified = fs::metadata(rig.dir.join(RAW)).unwrap().modified().unwrap();
    assert_eq!(modified, taken());

    let asked = rig.asked();
    let report = rig.run();
    assert_eq!((report.files, report.copied, report.skipped), (2, 0, 2));
    assert_eq!(report.bytes, 0);
    assert_eq!(rig.asked(), asked, "nothing is read again");
}

/// A file of the same name and another length is a conflict: untouched and unread, while the rest
/// are copied.
#[test]
fn device_sync_leaves_a_different_file_at_its_place_alone() {
    let rig = Rig::new("conflict", camera(b"video"));
    let at = rig.dir.join(RAW);
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    fs::write(&at, b"the person's own").unwrap();
    let report = rig.run();
    assert_eq!(fs::read(&at).unwrap(), b"the person's own");
    assert_eq!(
        (report.conflict_count, report.conflicts),
        (1, vec![RAW.to_owned()])
    );
    assert_eq!((report.copied, report.not_copied), (1, 1));
    assert_eq!(rig.files(), [RAW, VIDEO]);
}

/// A place that would leave the folder is refused, and nothing is written there.
#[test]
fn device_sync_never_writes_outside_the_folder() {
    let device = ScriptedDevice::camera("X100VI")
        .file(ScriptedFile::new("DCIM/../../escape.JPG", vec![1; 10]))
        .file(ScriptedFile::new(RAW, vec![1; 10]));
    let rig = Rig::new("outside", device);
    let report = rig.run();
    assert_eq!((report.copied, report.failed_count), (1, 1));
    assert_eq!(report.failed[0].path, "DCIM/../../escape.JPG");
    assert_eq!(rig.files(), [RAW]);
}

/// A cancel in the middle of a file, by ranged reads or a whole-file fetch, keeps the finished copy
/// and leaves nothing of the other.
#[test]
fn device_sync_a_cancel_leaves_no_partial_file() {
    for part_reads in [true, false] {
        let gate = Arc::new(Gate::new());
        gate.shut();
        let held = gate.clone();
        let video = bytes(2, MAX_READ as usize + 7);
        let mut device = camera(&video).hold_at(VIDEO, MAX_READ, move || held.pass());
        if !part_reads {
            device = device.without_part_reads();
        }
        let rig = Rig::new(&format!("cancel-{part_reads}"), device);
        let control = JobControl::new();
        let (sync, device) = (rig.sync(&control), rig.device());
        let running = std::thread::spawn(move || sync.run(device));
        gate.wait_reached(1, "the video's second range");
        control.cancel("the test");
        gate.open();
        let error = running.join().unwrap().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(rig.files(), [RAW], "part reads: {part_reads}");
    }
}

/// A device that leaves in the middle of a file ends the sync with what it copied, says how many
/// were not, and leaves no partial file.
#[test]
fn device_sync_a_disconnect_ends_with_what_it_copied() {
    for part_reads in [true, false] {
        let mut device = camera(&bytes(2, 9000))
            .file(ScriptedFile::new("DCIM/102_FUJI/DSCF0003.JPG", vec![3; 10]))
            .disconnect_at(VIDEO, 4000);
        if !part_reads {
            device = device.without_part_reads();
        }
        let rig = Rig::new(&format!("disconnect-{part_reads}"), device);
        let report = rig.run();
        assert_eq!(report.stopped.as_deref(), Some("X100VI was disconnected"));
        assert_eq!(
            (report.files, report.copied, report.not_copied),
            (3, 1, 2),
            "part reads: {part_reads}"
        );
        assert_eq!(rig.files(), [RAW]);
    }
}

/// A device that answers no part reads, found by its first range, is copied by whole-file fetches,
/// with its date.
#[test]
fn device_sync_without_part_reads_fetches_whole_files() {
    let rig = Rig::new("whole", camera(b"a video").without_part_reads());
    let report = rig.run();
    assert_eq!((report.copied, report.not_copied), (2, 0));
    assert_eq!(rig.files(), [RAW, VIDEO]);
    assert_eq!(fs::read(rig.dir.join(RAW)).unwrap(), bytes(1, 5000));
    let modified = fs::metadata(rig.dir.join(RAW)).unwrap().modified().unwrap();
    assert_eq!(modified, taken());
    assert_eq!(
        rig.asked(),
        [RAW, VIDEO].map(|path| ScriptedRequest::Download { path: path.into() })
    );
}

/// A sync of named files copies those alone, and one the device no longer holds is a failure.
#[test]
fn device_sync_copies_only_the_files_it_is_given() {
    let rig = Rig::new("only", camera(b"a video"));
    let gone = "DCIM/100_FUJI/DSCF0009.RAF";
    let mut sync = rig.sync(&JobControl::new());
    sync.only = Some(Arc::new([RAW, gone].map(str::to_owned).into()));
    let report = sync.run(rig.device()).unwrap();
    assert_eq!(
        (report.files, report.copied, report.not_copied),
        (2, 1, 1),
        "{report:?}"
    );
    assert_eq!(report.failed[0].path, gone);
    assert_eq!(report.failed[0].error, "it is no longer on X100VI");
    assert_eq!(rig.files(), [RAW]);
}

/// What is to be copied is decided from the whole listing: a sync of a device still reporting its
/// files copies nothing until it has reported them all, then everything; a cancel ends the wait.
#[test]
#[slow]
fn device_sync_waits_for_the_whole_listing() {
    let rig = Rig::new("growing", camera(&bytes(3, 100)).reporting(1));
    let cancelled = JobControl::new();
    let (waiting, device) = (rig.sync(&cancelled), rig.device());
    let thread = std::thread::spawn(move || waiting.run(device));
    cancelled.cancel("not now");
    assert_eq!(
        thread.join().unwrap().unwrap_err().kind,
        ErrorKind::Cancelled
    );

    let control = JobControl::new();
    let (sync, device) = (rig.sync(&control), rig.device());
    let thread = std::thread::spawn(move || sync.run(device));
    rig.port.report(rig.id, 1);
    assert_eq!(rig.files(), Vec::<String>::new());
    rig.port.complete(rig.id);
    let report = thread.join().unwrap().unwrap();
    assert_eq!((report.files, report.copied), (2, 2), "{report:?}");
}
