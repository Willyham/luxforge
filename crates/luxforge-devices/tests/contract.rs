//! The port's contract, run against the scripted device. Each check speaks only through the port
//! ([`DevicePort`], [`Device`], [`Pending`]) and compares with the file's known bytes, so the same
//! assertions hold a real device to it (`cargo xtask device-probe --compare` checks ranges of a
//! real one).
use luxforge_devices::{
    Device, DeviceError, DeviceEvent, DeviceId, DeviceKind, DeviceLink, DevicePort, DeviceState,
    MAX_READ, Priority, QUEUE_CAPACITY, Transfer,
    scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest},
};
use luxforge_test_macros::slow;
use luxforge_testbase::{Gate, paths::temp_dir};
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        mpsc::{Receiver, sync_channel},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RAW: &str = "DCIM/100_FUJI/DSCF0001.RAF";
const JPEG: &str = "DCIM/100_FUJI/DSCF0001.JPG";
/// Longer than one range, so reads and fetches cross the cap.
const RAW_LENGTH: usize = MAX_READ as usize + 1000;
const WAIT: Duration = Duration::from_secs(10);

fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length).map(|i| (i % 251) as u8 ^ seed).collect()
}

fn shut_gate() -> Arc<Gate> {
    let gate = Arc::new(Gate::new());
    gate.shut();
    gate
}

/// What the scripted device calls at a held byte: pass the test's gate.
fn held(gate: &Arc<Gate>) -> impl Fn() + Send + Sync + 'static {
    let gate = gate.clone();
    move || gate.pass()
}

fn camera() -> ScriptedDevice {
    let taken = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    ScriptedDevice::camera("X100VI")
        .persistent_id("0123-persistent")
        .file(
            ScriptedFile::new(RAW, pattern(RAW_LENGTH, 0))
                .dates(taken, taken)
                .size(7728, 5152)
                .orientation(1)
                .thumbnail(vec![0xFF, 0xD8, 0xFF, 0xD9]),
        )
        .file(
            ScriptedFile::new(JPEG, pattern(5000, 7))
                .dates(taken, taken)
                .size(7728, 5152)
                .orientation(6)
                .raw_pair(RAW),
        )
}

fn connect(device: ScriptedDevice) -> (ScriptedDevices, Receiver<DeviceEvent>, DeviceId, Device) {
    let (events, receiver) = sync_channel(64);
    let port = ScriptedDevices::new(events);
    let id = port.connect(device);
    let handle = port.device(id).expect("connected");
    (port, receiver, id, handle)
}

fn next(receiver: &Receiver<DeviceEvent>) -> DeviceEvent {
    receiver.recv_timeout(WAIT).expect("an event")
}

fn read(device: &Device, path: &str, offset: u64, length: u64) -> Result<Vec<u8>, DeviceError> {
    device.read(path, offset, length, Priority::Normal)?.wait()
}

fn entries(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("folder")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn connecting_reports_the_device_and_lists_its_files() {
    let (port, events, id, device) = connect(camera());
    assert!(port.supported());
    let DeviceEvent::Connected(status) = next(&events) else {
        panic!("connected first");
    };
    assert_eq!(status.info.name, "X100VI");
    assert_eq!(status.info.kind, DeviceKind::Camera);
    assert_eq!(
        next(&events),
        DeviceEvent::Ready {
            id,
            part_reads: true
        }
    );
    let status = &port.devices()[0];
    assert_eq!(
        (status.state, status.part_reads),
        (DeviceState::Ready, Some(true))
    );

    assert_eq!((status.files, status.complete), (2, true));

    let listing = device.list(Priority::Normal).unwrap().wait().unwrap();
    assert!(listing.complete);
    let files = listing.files;
    assert_eq!(files.len(), 2);
    let raw = &files[0];
    assert_eq!(
        (raw.folder.as_str(), raw.name.as_str()),
        ("DCIM/100_FUJI", "DSCF0001.RAF")
    );
    assert_eq!(raw.path(), RAW);
    assert_eq!(raw.length, RAW_LENGTH as u64);
    assert_eq!(
        (raw.width, raw.height, raw.orientation),
        (Some(7728), Some(5152), Some(1))
    );
    assert!(raw.raw && raw.raw_pair.is_none());
    assert!(raw.created.is_some_and(|t| t > SystemTime::UNIX_EPOCH));
    let jpeg = &files[1];
    assert!(!jpeg.raw);
    assert_eq!(jpeg.raw_pair.as_deref(), Some(RAW));
    assert_eq!(jpeg.orientation, Some(6));
}

#[test]
fn a_device_says_its_link_once_a_connection() {
    let link = DeviceLink {
        mbit_per_s: 480,
        usb_version: 0x0210,
        host_superspeed: true,
    };
    let (port, receiver, id, _device) = connect(camera().link(link));
    let said = std::iter::from_fn(|| Some(next(&receiver)))
        .take_while(|event| !matches!(event, DeviceEvent::Ready { .. }))
        .filter(|event| *event == DeviceEvent::Link { id, link })
        .count();
    assert_eq!(said, 1);
    assert_eq!(port.devices()[0].link, Some(link));
}

/// A file read whole in ranges, past the cap or not, and by download is the same bytes.
#[test]
fn a_timed_transfer_reads_the_whole_file_each_way() {
    let (_port, _receiver, _id, device) = connect(camera());
    let to = temp_dir("timed-transfer").join("download");
    let ways = [
        Transfer::Ranges {
            chunk: MAX_READ,
            in_flight: 2,
        },
        Transfer::Ranges {
            chunk: 2 * MAX_READ,
            in_flight: 1,
        },
        Transfer::Download { to },
    ];
    let digests: Vec<(u64, String)> = ways
        .into_iter()
        .map(|way| {
            let timed = device.time_transfer(RAW, way, Priority::Background);
            let timed = timed.unwrap().wait().unwrap();
            (timed.bytes, timed.sha256)
        })
        .collect();
    assert_eq!(digests[0].0, RAW_LENGTH as u64);
    assert!(digests.iter().all(|digest| *digest == digests[0]));
}

#[test]
fn a_device_keeps_its_identity_across_connections() {
    let (events, _receiver) = sync_channel(64);
    let port = ScriptedDevices::new(events);
    let first = port.connect(camera());
    port.disconnect(first);
    let second = port.connect(camera());
    assert_eq!(first, second);
    assert_eq!(DeviceId::from_hex(&first.to_hex()), Some(first));
    assert_ne!(first, port.connect(ScriptedDevice::camera("other")));
}

#[test]
fn ranged_reads_answer_exact_bytes_at_the_boundaries() {
    let (_port, _events, _id, device) = connect(camera());
    let bytes = pattern(RAW_LENGTH, 0);
    let length = RAW_LENGTH as u64;
    assert_eq!(read(&device, RAW, 0, 64).unwrap(), bytes[..64]);
    // Across the first range's end.
    let across = MAX_READ - 10;
    assert_eq!(
        read(&device, RAW, across, 20).unwrap(),
        bytes[across as usize..across as usize + 20]
    );
    // A whole range, the cap itself.
    assert_eq!(
        read(&device, RAW, 0, MAX_READ).unwrap(),
        bytes[..MAX_READ as usize]
    );
    assert_eq!(
        read(&device, RAW, length - 1, 1).unwrap(),
        bytes[RAW_LENGTH - 1..]
    );
    // Shortened where the file ends; empty at its end; refused past it.
    assert_eq!(
        read(&device, RAW, length - 4, 64).unwrap(),
        bytes[RAW_LENGTH - 4..]
    );
    assert_eq!(read(&device, RAW, length, 64).unwrap(), Vec::<u8>::new());
    assert_eq!(
        read(&device, RAW, length + 1, 1),
        Err(DeviceError::OutOfRange)
    );
    assert_eq!(
        device.read(RAW, 0, MAX_READ + 1, Priority::Normal).err(),
        Some(DeviceError::TooLarge)
    );
    assert_eq!(
        read(&device, "DCIM/100_FUJI/NONE.RAF", 0, 1),
        Err(DeviceError::NotFound)
    );
}

#[test]
fn thumbnails_are_the_devices_own() {
    let (_port, _events, _id, device) = connect(camera());
    let thumbnail = device
        .thumbnail(RAW, Priority::High)
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(thumbnail, vec![0xFF, 0xD8, 0xFF, 0xD9]);
    assert!(matches!(
        device.thumbnail(JPEG, Priority::High).unwrap().wait(),
        Err(DeviceError::Platform(_))
    ));
}

#[test]
fn a_fetch_copies_the_whole_file_and_never_replaces_one() {
    let (_port, _events, _id, device) = connect(camera());
    let folder = temp_dir("device-fetch");
    let destination = folder.join("DSCF0001.RAF");
    let pending = device
        .fetch(RAW, &destination, Priority::Background)
        .unwrap();
    let written = pending.wait().unwrap();
    assert_eq!(written, RAW_LENGTH as u64);
    assert_eq!(fs::read(&destination).unwrap(), pattern(RAW_LENGTH, 0));
    assert_eq!(entries(&folder), ["DSCF0001.RAF"]);

    let other = folder.join("taken.RAF");
    fs::write(&other, b"someone else's").unwrap();
    let refused = device
        .fetch(RAW, &other, Priority::Background)
        .unwrap()
        .wait();
    assert_eq!(refused, Err(DeviceError::Exists));
    assert_eq!(fs::read(&other).unwrap(), b"someone else's");
    assert_eq!(entries(&folder), ["DSCF0001.RAF", "taken.RAF"]);
}

#[test]
fn a_cancelled_fetch_leaves_no_file() {
    let gate = shut_gate();
    let (_port, _events, _id, device) = connect(camera().hold_at(RAW, MAX_READ, held(&gate)));
    let folder = temp_dir("device-fetch-cancel");
    let destination = folder.join("DSCF0001.RAF");
    let pending = device
        .fetch(RAW, &destination, Priority::Background)
        .unwrap();
    gate.wait_reached(1, "the device's thread");
    assert_eq!(pending.progress(), MAX_READ);
    pending.cancel();
    gate.open();
    assert_eq!(pending.wait(), Err(DeviceError::Cancelled));
    assert!(entries(&folder).is_empty());
}

#[test]
fn a_device_without_part_reads_serves_thumbnails_and_whole_files() {
    let (port, events, id, device) = connect(camera().without_part_reads());
    next(&events);
    assert_eq!(
        next(&events),
        DeviceEvent::Ready {
            id,
            part_reads: false
        }
    );
    assert_eq!(port.devices()[0].part_reads, Some(false));
    assert_eq!(read(&device, RAW, 0, 16), Err(DeviceError::NoPartReads));
    assert!(
        device
            .thumbnail(RAW, Priority::High)
            .unwrap()
            .wait()
            .is_ok()
    );
    let folder = temp_dir("device-download");
    let destination = folder.join("DSCF0001.RAF");
    let pending = device
        .fetch(RAW, &destination, Priority::Background)
        .unwrap();
    assert_eq!(pending.wait(), Ok(RAW_LENGTH as u64));
    assert_eq!(fs::read(&destination).unwrap(), pattern(RAW_LENGTH, 0));
    assert!(
        port.requests(id)
            .contains(&ScriptedRequest::Download { path: RAW.into() })
    );
}

#[test]
fn a_locked_device_answers_once_unlocked() {
    let (port, events, id, device) = connect(camera().locked());
    let DeviceEvent::Connected(status) = next(&events) else {
        panic!("connected first");
    };
    assert_eq!(status.state, DeviceState::Locked);
    assert_eq!(read(&device, RAW, 0, 4), Err(DeviceError::Locked));
    port.unlock(id);
    assert_eq!(next(&events), DeviceEvent::Unlocked(id));
    assert_eq!(
        next(&events),
        DeviceEvent::Ready {
            id,
            part_reads: true
        }
    );
    assert_eq!(read(&device, RAW, 0, 4).unwrap(), pattern(4, 0));
    port.lock(id);
    assert_eq!(next(&events), DeviceEvent::Locked(id));
    assert_eq!(port.devices()[0].state, DeviceState::Locked);
    assert_eq!(read(&device, RAW, 0, 4), Err(DeviceError::Locked));
}

#[test]
fn a_disconnect_mid_read_fails_it_and_everything_after() {
    let cut = MAX_READ + 10;
    let (port, events, id, device) = connect(camera().disconnect_at(RAW, cut));
    next(&events);
    next(&events);
    assert_eq!(read(&device, RAW, 0, 16).unwrap(), pattern(16, 0));
    assert_eq!(
        read(&device, RAW, MAX_READ, 64),
        Err(DeviceError::Unavailable)
    );
    assert_eq!(next(&events), DeviceEvent::Disconnected(id));
    assert!(port.device(id).is_none() && port.devices().is_empty());
    assert_eq!(
        device.read(RAW, 0, 16, Priority::Urgent).err(),
        Some(DeviceError::Unavailable)
    );
}

#[test]
fn a_disconnect_mid_fetch_leaves_no_file() {
    for device in [
        camera().disconnect_at(RAW, MAX_READ + 10),
        camera()
            .without_part_reads()
            .disconnect_at(RAW, MAX_READ + 10),
    ] {
        let (_port, _events, _id, device) = connect(device);
        let folder = temp_dir("device-fetch-cut");
        let destination = folder.join("DSCF0001.RAF");
        let pending = device
            .fetch(RAW, &destination, Priority::Background)
            .unwrap();
        assert_eq!(pending.wait(), Err(DeviceError::Unavailable));
        assert!(entries(&folder).is_empty());
    }
}

#[test]
fn the_most_urgent_wanted_request_is_served_first() {
    let gate = shut_gate();
    let (port, _events, id, device) = connect(camera().hold_at(JPEG, 0, held(&gate)));
    let held = device.read(JPEG, 0, 1, Priority::Normal).unwrap();
    gate.wait_reached(1, "the device's thread");
    let background = device.read(RAW, 100, 1, Priority::Background).unwrap();
    let withdrawn = device.read(RAW, 200, 1, Priority::Urgent).unwrap();
    let urgent = device.read(RAW, 300, 1, Priority::Urgent).unwrap();
    drop(withdrawn);
    gate.open();
    assert!(held.wait().is_ok() && urgent.wait().is_ok() && background.wait().is_ok());
    let reads: Vec<u64> = port
        .requests(id)
        .into_iter()
        .filter_map(|r| match r {
            ScriptedRequest::Read { offset, .. } => Some(offset),
            _ => None,
        })
        .collect();
    assert_eq!(reads, [0, 300, 100]);
}

#[test]
fn a_full_queue_refuses_without_waiting() {
    let gate = shut_gate();
    let (_port, _events, _id, device) = connect(camera().hold_at(JPEG, 0, held(&gate)));
    let _held = device.read(JPEG, 0, 1, Priority::Normal).unwrap();
    gate.wait_reached(1, "the device's thread");
    let queued: Vec<_> = (0..QUEUE_CAPACITY)
        .map(|i| device.read(RAW, i as u64, 1, Priority::Background).unwrap())
        .collect();
    assert_eq!(
        device.read(RAW, 0, 1, Priority::Urgent).err(),
        Some(DeviceError::Busy)
    );
    // Withdrawn requests give their places back.
    drop(queued);
    assert!(device.read(RAW, 0, 1, Priority::Urgent).is_ok());
    gate.open();
}

#[cfg(not(target_os = "macos"))]
#[test]
fn platforms_without_a_backend_report_unsupported() {
    let (events, _receiver) = sync_channel(4);
    let port = luxforge_devices::Devices::start(events);
    assert!(!port.supported());
    assert!(port.devices().is_empty());
}

/// A camera whose card is still being read is ready with its first files: they are listed, marked
/// partial, and read, while one not reported yet says so. Its growth is said, and its completion
/// once, after which a file not listed is not on the device.
#[test]
fn a_growing_listing_is_read_as_it_arrives() {
    let (port, events, id, device) = connect(camera().reporting(0));
    next(&events);
    assert_eq!(port.devices()[0].state, DeviceState::Opening);
    assert_eq!(device.progress().unwrap().files, 0);

    port.report(id, 1);
    assert_eq!(
        next(&events),
        DeviceEvent::Ready {
            id,
            part_reads: true
        }
    );
    let status = &port.devices()[0];
    assert_eq!(
        (status.state, status.files, status.complete),
        (DeviceState::Ready, 1, false)
    );
    let listing = device.list(Priority::Normal).unwrap().wait().unwrap();
    assert_eq!((listing.files.len(), listing.complete), (1, false));
    assert_eq!(read(&device, RAW, 0, 4).unwrap(), pattern(4, 0));
    assert_eq!(read(&device, JPEG, 0, 4), Err(DeviceError::NotYetListed));

    port.report(id, 1);
    assert_eq!(
        next(&events),
        DeviceEvent::Listing {
            id,
            files: 2,
            complete: false
        }
    );
    // Reported since the last listing: read without listing it first.
    assert!(read(&device, JPEG, 0, 4).is_ok());
    port.complete(id);
    assert_eq!(
        next(&events),
        DeviceEvent::Listing {
            id,
            files: 2,
            complete: true
        }
    );
    assert!(device.progress().unwrap().complete);
    assert_eq!(
        read(&device, "DCIM/none.JPG", 0, 4),
        Err(DeviceError::NotFound)
    );
}

/// Growth is coalesced: a burst of reports is said once at once and once more after the interval,
/// with the latest count.
#[test]
#[slow]
fn a_burst_of_growth_is_said_at_most_once_an_interval() {
    let files = (0..50).map(|at| ScriptedFile::new(&format!("DCIM/{at}.JPG"), vec![1]));
    let (port, events, id, _device) =
        connect(ScriptedDevice::camera("X100VI").files(files).reporting(1));
    next(&events);
    next(&events);
    for _ in 0..49 {
        port.report(id, 1);
    }
    let mut said = Vec::new();
    while said.last() != Some(&50) {
        let DeviceEvent::Listing {
            files,
            complete: false,
            ..
        } = next(&events)
        else {
            panic!("growth");
        };
        said.push(files);
    }
    assert!(said.len() <= 3, "{said:?}");
}
