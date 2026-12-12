//! The port's contract, over the scripted device: what every caller of the port may rely on,
//! whichever backend answers. A step that must happen while the device is busy is ordered by a
//! gate the device's thread is held at, never by waiting for long enough.
use luxforge_devices::{
    Device, DeviceError, DeviceEvent, DeviceFile, DeviceId, DeviceKind, DeviceReader, MAX_READ,
    Progress, ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest, Unavailable,
};
use luxforge_testbase::{Gate, paths::temp_dir};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, Mutex, mpsc::sync_channel},
    time::{Duration, SystemTime},
};

const RAF: &str = "DCIM/100_FUJI/DSCF0001.RAF";
const JPG: &str = "DCIM/100_FUJI/DSCF0001.JPG";

/// Bytes whose value says where they are, so a range read from the wrong place differs.
fn pattern(length: usize) -> Vec<u8> {
    (0..length).map(|index| (index % 251) as u8).collect()
}

/// A file longer than one read, with distinct bytes around the boundary.
fn long_file() -> Vec<u8> {
    let mut bytes = vec![7; MAX_READ + 1000];
    bytes[..1000].copy_from_slice(&pattern(1000));
    bytes[MAX_READ - 500..].copy_from_slice(&pattern(1500));
    bytes
}

fn camera() -> ScriptedDevice {
    ScriptedDevice::camera("X100VI")
        .file(ScriptedFile::new(RAF, pattern(1000)).raw())
        .file(
            ScriptedFile::new(JPG, pattern(300))
                .paired_raw(RAF)
                .thumbnail(b"thumbnail".to_vec()),
        )
}

/// A connected camera and its queue.
fn connected(device: ScriptedDevice) -> (ScriptedDevices, DeviceId, Device) {
    let devices = ScriptedDevices::new();
    let id = devices.connect(device);
    let queue = devices.port().open(&id);
    (devices, id, queue)
}

/// Hold the device's thread at a shut gate before each request `held` picks.
fn hold(
    devices: &ScriptedDevices,
    held: impl Fn(&ScriptedRequest) -> bool + Send + Sync + 'static,
) -> Arc<Gate> {
    let gate = Arc::new(Gate::new());
    gate.shut();
    let passed = gate.clone();
    devices.before_each(move |_, request| {
        if held(request) {
            passed.pass();
        }
    });
    gate
}

fn requests(devices: &ScriptedDevices) -> Vec<ScriptedRequest> {
    devices
        .requests()
        .into_iter()
        .map(|(_, request)| request)
        .collect()
}

fn read_request(path: &str, offset: u64, length: usize) -> ScriptedRequest {
    ScriptedRequest::Read {
        path: path.to_owned(),
        offset,
        length,
    }
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

const DISCONNECTED: DeviceError = DeviceError::SourceUnavailable(Unavailable::Disconnected);
const LOCKED: DeviceError = DeviceError::SourceUnavailable(Unavailable::Locked);

#[test]
fn devices_are_listed_and_every_change_is_notified() {
    let devices = ScriptedDevices::new();
    let port = devices.port();
    assert!(port.supported());
    assert!(port.devices().is_empty());
    let (sender, events) = sync_channel(8);
    port.subscribe(sender);

    let id = devices.connect(ScriptedDevice::phone("Anna's iPhone").locked());
    let listed = port.devices();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "Anna's iPhone");
    assert_eq!(listed[0].kind, DeviceKind::Phone);
    assert!(listed[0].locked);
    assert_eq!(
        events.try_recv(),
        Ok(DeviceEvent::Connected(listed[0].clone()))
    );

    devices.unlock(&id);
    assert_eq!(events.try_recv(), Ok(DeviceEvent::Unlocked(id.clone())));
    assert!(!port.devices()[0].locked);
    devices.lock(&id);
    assert_eq!(events.try_recv(), Ok(DeviceEvent::Locked(id.clone())));
    assert!(port.devices()[0].locked);

    devices.disconnect(&id);
    assert_eq!(events.try_recv(), Ok(DeviceEvent::Disconnected(id)));
    assert!(port.devices().is_empty());
    assert!(events.try_recv().is_err(), "nothing else was sent");
}

#[test]
fn a_device_keeps_its_identifier_across_connections() {
    let devices = ScriptedDevices::new();
    let first = devices.connect(ScriptedDevice::camera("X100VI").id("usb:1234"));
    devices.disconnect(&first);
    let second = devices.connect(ScriptedDevice::camera("X100VI").id("usb:1234"));
    assert_eq!(first, second);
    assert_eq!(DeviceId::new(first.as_str()), second);
}

#[test]
fn a_full_subscriber_is_never_waited_on() {
    let devices = ScriptedDevices::new();
    let port = devices.port();
    let (sender, events) = sync_channel(1);
    port.subscribe(sender);
    let first = devices.connect(ScriptedDevice::camera("one"));
    // The channel is full: this returns at once, and the event is dropped.
    devices.connect(ScriptedDevice::camera("two"));
    assert!(matches!(events.try_recv(), Ok(DeviceEvent::Connected(info)) if info.id == first));
    assert!(events.try_recv().is_err());
    // The unread event said to look again, and the list is the truth.
    assert_eq!(port.devices().len(), 2);
}

#[test]
fn a_listing_carries_what_the_device_says_of_each_file() {
    let taken = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let (_devices, _id, device) = connected(
        ScriptedDevice::camera("X100VI")
            .file(
                ScriptedFile::new(RAF, pattern(1000))
                    .raw()
                    .created(taken)
                    .modified(taken + Duration::from_secs(1))
                    .pixel_size(7728, 5152)
                    .orientation(6),
            )
            .file(ScriptedFile::new(JPG, pattern(300)).paired_raw(RAF)),
    );
    let listing = device.list().wait().unwrap();
    assert!(listing.part_reads);
    assert_eq!(
        listing.files,
        [
            DeviceFile {
                path: RAF.into(),
                length: 1000,
                created: Some(taken),
                modified: Some(taken + Duration::from_secs(1)),
                pixel_size: Some((7728, 5152)),
                orientation: Some(6),
                raw: true,
                paired_raw: None,
            },
            DeviceFile {
                path: JPG.into(),
                length: 300,
                created: None,
                modified: None,
                pixel_size: None,
                orientation: None,
                raw: false,
                paired_raw: Some(RAF.into()),
            },
        ]
    );
    assert_eq!(listing.files[0].name(), "DSCF0001.RAF");
    assert_eq!(listing.files[0].folder(), "DCIM/100_FUJI");
}

#[test]
fn a_range_is_read_from_where_it_was_asked() {
    let (devices, _id, device) = connected(camera());
    let bytes = pattern(1000);
    assert_eq!(device.read(RAF, 0, 16).wait().unwrap(), bytes[..16]);
    assert_eq!(device.read(RAF, 400, 100).wait().unwrap(), bytes[400..500]);
    assert_eq!(device.read(RAF, 999, 1).wait().unwrap(), bytes[999..]);
    assert_eq!(
        requests(&devices),
        [
            read_request(RAF, 0, 16),
            read_request(RAF, 400, 100),
            read_request(RAF, 999, 1),
        ]
    );
}

#[test]
fn a_range_ends_where_the_file_does() {
    let (devices, _id, device) = connected(camera());
    let bytes = pattern(1000);
    // Across the end: the bytes there are, and the device is asked for no more.
    assert_eq!(device.read(RAF, 990, 64).wait().unwrap(), bytes[990..]);
    assert_eq!(requests(&devices), [read_request(RAF, 990, 10)]);
    devices.clear_requests();
    // An empty range, the end and past the end are empty, and never reach the device.
    assert_eq!(device.read(RAF, 10, 0).wait(), Ok(Vec::new()));
    assert_eq!(device.read(RAF, 1000, 16).wait(), Ok(Vec::new()));
    assert_eq!(device.read(RAF, u64::MAX, 16).wait(), Ok(Vec::new()));
    assert_eq!(requests(&devices), []);
}

#[test]
fn a_read_is_at_most_four_mebibytes() {
    assert_eq!(MAX_READ, 4 * 1024 * 1024);
    let bytes = long_file();
    let (devices, _id, device) =
        connected(ScriptedDevice::camera("X100VI").file(ScriptedFile::new(RAF, bytes.clone())));
    assert!(device.read(RAF, 0, MAX_READ).wait().unwrap() == bytes[..MAX_READ]);
    assert_eq!(
        device.read(RAF, 0, MAX_READ + 1).wait(),
        Err(DeviceError::RangeTooLong)
    );
    assert_eq!(requests(&devices), [read_request(RAF, 0, MAX_READ)]);
}

#[test]
fn a_file_the_device_does_not_list_is_not_found() {
    let (devices, _id, device) = connected(camera());
    let missing = "DCIM/100_FUJI/DSCF9999.RAF";
    assert_eq!(
        device.read(missing, 0, 16).wait(),
        Err(DeviceError::NotFound)
    );
    assert_eq!(device.thumbnail(missing).wait(), Err(DeviceError::NotFound));
    let folder = temp_dir("devices-missing");
    assert_eq!(
        device.fetch(missing, &folder.join("copy"), None).wait(),
        Err(DeviceError::NotFound)
    );
    assert_eq!(names(&folder), [""; 0]);
    assert!(!requests(&devices).iter().any(|request| matches!(
        request,
        ScriptedRequest::Read { .. } | ScriptedRequest::Download { .. }
    )));
}

#[test]
fn a_thumbnail_is_the_devices_own() {
    let (devices, _id, device) = connected(camera());
    assert_eq!(device.thumbnail(JPG).wait().unwrap(), b"thumbnail");
    assert_eq!(device.thumbnail(RAF).wait(), Err(DeviceError::NoThumbnail));
    assert_eq!(
        requests(&devices),
        [
            ScriptedRequest::Thumbnail { path: JPG.into() },
            ScriptedRequest::Thumbnail { path: RAF.into() },
        ]
    );
}

#[test]
fn a_fetch_copies_the_whole_file_and_reports_its_progress() {
    let bytes = long_file();
    let (devices, _id, device) =
        connected(ScriptedDevice::camera("X100VI").file(ScriptedFile::new(RAF, bytes.clone())));
    let folder = temp_dir("devices-fetch");
    let destination = folder.join("DSCF0001.RAF");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let progress: Progress = {
        let seen = seen.clone();
        Box::new(move |done, length| seen.lock().unwrap().push((done, length)))
    };
    let length = bytes.len() as u64;
    assert_eq!(
        device.fetch(RAF, &destination, Some(progress)).wait(),
        Ok(length)
    );
    assert!(fs::read(&destination).unwrap() == bytes);
    assert_eq!(names(&folder), ["DSCF0001.RAF"], "no partial file is left");
    assert_eq!(
        *seen.lock().unwrap(),
        [(MAX_READ as u64, length), (length, length)]
    );
    assert_eq!(
        requests(&devices),
        [
            read_request(RAF, 0, MAX_READ),
            read_request(RAF, MAX_READ as u64, 1000),
        ]
    );
}

#[test]
fn a_fetch_never_replaces_a_file() {
    let (devices, _id, device) = connected(camera());
    let folder = temp_dir("devices-fetch-existing");
    let destination = folder.join("DSCF0001.RAF");
    fs::write(&destination, b"mine").unwrap();
    assert_eq!(
        device.fetch(RAF, &destination, None).wait(),
        Err(DeviceError::DestinationExists)
    );
    assert_eq!(fs::read(&destination).unwrap(), b"mine");
    assert_eq!(names(&folder), ["DSCF0001.RAF"]);
    assert_eq!(requests(&devices), []);
}

#[test]
fn a_cancelled_fetch_stops_between_ranges_and_leaves_no_file() {
    let (devices, _id, device) =
        connected(ScriptedDevice::camera("X100VI").file(ScriptedFile::new(RAF, long_file())));
    let folder = temp_dir("devices-fetch-cancelled");
    let gate = hold(&devices, |request| {
        matches!(request, ScriptedRequest::Read { offset: 0, .. })
    });
    let fetch = device.fetch(RAF, &folder.join("DSCF0001.RAF"), None);
    gate.wait_reached(1, "the fetch's first range");
    fetch.cancel();
    gate.open();
    assert_eq!(fetch.wait(), Err(DeviceError::Cancelled));
    assert_eq!(names(&folder), [""; 0]);
    assert_eq!(
        requests(&devices),
        [read_request(RAF, 0, MAX_READ)],
        "the second range was never asked for"
    );
}

#[test]
fn a_request_cancelled_while_it_waits_never_reaches_the_device() {
    let (devices, _id, device) = connected(camera());
    let gate = hold(&devices, |_| true);
    let first = device.read(RAF, 0, 16);
    gate.wait_reached(1, "the first read");
    let second = device.read(RAF, 16, 16);
    let dropped = device.thumbnail(JPG);
    second.cancel();
    drop(dropped);
    let third = device.read(RAF, 32, 16);
    gate.open();
    assert_eq!(first.wait().unwrap(), pattern(1000)[..16]);
    assert_eq!(second.wait(), Err(DeviceError::Cancelled));
    assert_eq!(third.wait().unwrap(), pattern(1000)[32..48]);
    assert_eq!(
        requests(&devices),
        [read_request(RAF, 0, 16), read_request(RAF, 32, 16)]
    );
}

#[test]
fn requests_are_answered_in_order_on_the_devices_one_thread() {
    let (devices, id, device) = connected(camera());
    let again = devices.port().open(&id);
    let (sender, answers) = sync_channel(4);
    for (queue, offset) in [(&device, 0), (&again, 100), (&device, 200), (&again, 300)] {
        let sender = sender.clone();
        queue.read_then(RAF, offset, 1, move |answer| {
            let thread = std::thread::current().id();
            sender.send((thread, answer.unwrap())).unwrap();
        });
    }
    let bytes = pattern(1000);
    let answered: Vec<_> = (0..4).map(|_| answers.recv().unwrap()).collect();
    assert_eq!(
        answered
            .iter()
            .map(|(_, bytes)| bytes[0])
            .collect::<Vec<_>>(),
        [bytes[0], bytes[100], bytes[200], bytes[300]]
    );
    assert!(answered.iter().all(|(thread, _)| *thread == answered[0].0));
    assert_ne!(answered[0].0, std::thread::current().id());
}

#[test]
fn a_device_without_part_reads_lists_shows_thumbnails_and_hands_files_over_whole() {
    let (devices, _id, device) = connected(camera().without_part_reads());
    assert!(!device.list().wait().unwrap().part_reads);
    assert_eq!(
        device.read(RAF, 0, 16).wait(),
        Err(DeviceError::PartReadsUnsupported)
    );
    assert_eq!(device.thumbnail(JPG).wait().unwrap(), b"thumbnail");
    let folder = temp_dir("devices-whole");
    let destination = folder.join("DSCF0001.RAF");
    assert_eq!(device.fetch(RAF, &destination, None).wait(), Ok(1000));
    assert_eq!(fs::read(&destination).unwrap(), pattern(1000));
    assert_eq!(names(&folder), ["DSCF0001.RAF"]);
    assert_eq!(
        requests(&devices),
        [
            ScriptedRequest::List,
            ScriptedRequest::Thumbnail { path: JPG.into() },
            ScriptedRequest::Download { path: RAF.into() },
        ],
        "the refused read never reached the device"
    );
}

#[test]
fn a_cancelled_hand_over_leaves_no_file() {
    let (devices, _id, device) = connected(
        ScriptedDevice::camera("X100VI")
            .without_part_reads()
            .file(ScriptedFile::new(RAF, pattern(200_000))),
    );
    let folder = temp_dir("devices-whole-cancelled");
    let gate = hold(&devices, |_| true);
    let fetch = device.fetch(RAF, &folder.join("DSCF0001.RAF"), None);
    gate.wait_reached(1, "the hand-over");
    fetch.cancel();
    gate.open();
    assert_eq!(fetch.wait(), Err(DeviceError::Cancelled));
    assert_eq!(names(&folder), [""; 0]);
}

#[test]
fn a_locked_device_answers_nothing_until_it_is_unlocked() {
    let (devices, id, device) = connected(camera().locked());
    assert_eq!(device.list().wait(), Err(LOCKED));
    assert_eq!(device.read(RAF, 0, 16).wait(), Err(LOCKED));
    assert_eq!(device.thumbnail(JPG).wait(), Err(LOCKED));
    let folder = temp_dir("devices-locked");
    assert_eq!(
        device.fetch(RAF, &folder.join("copy"), None).wait(),
        Err(LOCKED)
    );
    assert_eq!(names(&folder), [""; 0]);
    assert!(LOCKED.is_source_unavailable());

    devices.unlock(&id);
    assert_eq!(device.list().wait().unwrap().files.len(), 2);
    assert_eq!(device.read(RAF, 0, 16).wait().unwrap(), pattern(1000)[..16]);
}

#[test]
fn a_device_locked_during_a_read_fails_that_read() {
    let (devices, id, device) = connected(camera());
    let gate = hold(&devices, |_| true);
    let read = device.read(RAF, 0, 16);
    gate.wait_reached(1, "the read");
    devices.lock(&id);
    gate.open();
    assert_eq!(read.wait(), Err(LOCKED));
}

#[test]
fn a_device_that_leaves_at_a_byte_fails_the_read_that_reaches_it() {
    let (devices, id, device) = connected(camera());
    let (sender, events) = sync_channel(4);
    devices.port().subscribe(sender);
    devices.disconnect_at(&id, RAF, 500);
    assert_eq!(
        device.read(RAF, 0, 500).wait().unwrap(),
        pattern(1000)[..500]
    );
    assert_eq!(device.read(RAF, 400, 200).wait(), Err(DISCONNECTED));
    assert_eq!(events.try_recv(), Ok(DeviceEvent::Disconnected(id.clone())));
    assert!(devices.port().devices().is_empty());
    assert_eq!(device.list().wait(), Err(DISCONNECTED));
    assert_eq!(device.read(RAF, 0, 16).wait(), Err(DISCONNECTED));

    // The same queue answers again once the device is back.
    devices.connect(camera());
    assert_eq!(
        device.read(RAF, 400, 200).wait().unwrap(),
        pattern(1000)[400..600]
    );
}

#[test]
fn a_device_that_leaves_during_a_fetch_leaves_no_file() {
    let (devices, id, device) =
        connected(ScriptedDevice::camera("X100VI").file(ScriptedFile::new(RAF, long_file())));
    let folder = temp_dir("devices-fetch-disconnected");
    devices.disconnect_at(&id, RAF, MAX_READ as u64 + 10);
    assert_eq!(
        device.fetch(RAF, &folder.join("DSCF0001.RAF"), None).wait(),
        Err(DISCONNECTED)
    );
    assert_eq!(names(&folder), [""; 0]);
    assert_eq!(requests(&devices).len(), 2, "the first range was read");
}

#[test]
fn a_device_that_leaves_during_a_hand_over_leaves_no_file() {
    let (devices, id, device) = connected(
        ScriptedDevice::camera("X100VI")
            .without_part_reads()
            .file(ScriptedFile::new(RAF, pattern(200_000))),
    );
    let folder = temp_dir("devices-whole-disconnected");
    devices.disconnect_at(&id, RAF, 150_000);
    assert_eq!(
        device.fetch(RAF, &folder.join("DSCF0001.RAF"), None).wait(),
        Err(DISCONNECTED)
    );
    assert_eq!(names(&folder), [""; 0]);
    assert!(devices.port().devices().is_empty());
}

#[test]
fn a_device_error_fails_the_read_and_leaves_the_device_connected() {
    let (devices, id, device) = connected(camera());
    devices.fail_at(&id, RAF, 0);
    let failed = device.read(RAF, 0, 16).wait().unwrap_err();
    assert!(matches!(
        failed,
        DeviceError::SourceUnavailable(Unavailable::Failed(_))
    ));
    assert_eq!(devices.port().devices().len(), 1);
    assert_eq!(device.read(RAF, 0, 16).wait().unwrap(), pattern(1000)[..16]);
}

#[test]
fn a_reader_reads_and_seeks_through_windows_of_the_file() {
    let (devices, _id, device) = connected(camera());
    let file = device.list().wait().unwrap().files.remove(0);
    devices.clear_requests();
    let bytes = pattern(1000);
    let mut reader = DeviceReader::new(&device, &file).with_window(256);
    assert_eq!(reader.length(), 1000);

    // A header taken a few bytes at a time asks the device once.
    let mut header = [0; 8];
    for start in [0, 8, 16] {
        reader.read_exact(&mut header).unwrap();
        assert_eq!(header, bytes[start..start + 8]);
    }
    assert_eq!(requests(&devices), [read_request(RAF, 0, 256)]);

    // A seek asks for nothing; the next read asks for the window there.
    assert_eq!(reader.seek(SeekFrom::End(-100)).unwrap(), 900);
    assert_eq!(reader.seek(SeekFrom::Current(-100)).unwrap(), 800);
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, bytes[800..]);
    assert_eq!(
        requests(&devices),
        [read_request(RAF, 0, 256), read_request(RAF, 800, 200)]
    );

    // A read larger than the window asks for all of it at once.
    reader.rewind().unwrap();
    let mut whole = vec![0; 1000];
    reader.read_exact(&mut whole).unwrap();
    assert_eq!(whole, bytes);
    assert_eq!(requests(&devices).last(), Some(&read_request(RAF, 0, 1000)));
    assert_eq!(reader.read(&mut header).unwrap(), 0, "the end of the file");
    assert!(reader.seek(SeekFrom::Current(-2000)).is_err());
}

#[test]
fn a_reader_reports_the_devices_failure() {
    let (devices, id, device) = connected(camera());
    let file = device.list().wait().unwrap().files.remove(0);
    let mut reader = DeviceReader::new(&device, &file);
    devices.disconnect(&id);
    let failed = reader.read(&mut [0; 16]).unwrap_err();
    assert_eq!(DeviceError::of(&failed), Some(&DISCONNECTED));

    let (_devices, _id, device) = connected(camera().without_part_reads());
    let failed = DeviceReader::new(&device, &file)
        .read(&mut [0; 16])
        .unwrap_err();
    assert_eq!(
        DeviceError::of(&failed),
        Some(&DeviceError::PartReadsUnsupported)
    );
}

#[test]
fn a_platform_without_a_backend_reports_devices_as_unsupported() {
    let port = ScriptedDevices::unsupported();
    assert!(!port.supported());
    assert!(port.devices().is_empty());
    let device = port.open(&DeviceId::new("anything"));
    assert_eq!(device.list().wait(), Err(DeviceError::Unsupported));
    assert_eq!(
        device.read(RAF, 0, 16).wait(),
        Err(DeviceError::Unsupported)
    );
    assert_eq!(device.thumbnail(RAF).wait(), Err(DeviceError::Unsupported));
    let folder = temp_dir("devices-unsupported");
    assert_eq!(
        device.fetch(RAF, &folder.join("copy"), None).wait(),
        Err(DeviceError::Unsupported)
    );
    assert_eq!(names(&folder), [""; 0]);
}

/// This host's own port: unsupported off macOS, and answering without waiting on any device on
/// it. What a connected camera answers is the probe's to show, never a test's.
#[test]
fn the_platform_port_answers_for_this_host() {
    let port = luxforge_devices::platform();
    assert_eq!(port.supported(), cfg!(target_os = "macos"));
    #[cfg(not(target_os = "macos"))]
    {
        assert!(port.devices().is_empty());
        let device = port.open(&DeviceId::new("anything"));
        assert_eq!(device.list().wait(), Err(DeviceError::Unsupported));
    }
}
