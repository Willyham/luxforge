//! The device read queue and the spool over the scripted device: the queue's order, a request
//! nobody wants leaving it, a passed read's worker let go, and the spool's bound, eviction and
//! failures.
use super::{
    DeviceReads, Opened, ReadClass, Stop,
    queue::{DEVICE_QUEUE_CAPACITY, never},
};
use crate::{
    ErrorKind,
    catalog_types::{DeviceLocator, FileSignature, VolumeId, device_volume},
};
use luxforge_devices::{
    DeviceError, DeviceId, ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest,
};
use luxforge_testbase::{Gate, paths::temp_dir, wait_for};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime},
};

/// When the scripted file numbered `n` was written.
fn written(n: usize) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + n as u64)
}

fn path(n: usize) -> String {
    format!("DCIM/100TEST/T_{n:04}.JPG")
}

/// The bytes of the scripted file numbered `n`, `length` of them.
fn bytes(n: usize, length: usize) -> Vec<u8> {
    (0..length).map(|at| (at * 31 + n * 7) as u8).collect()
}

/// A camera holding `count` files of `length` bytes each.
fn camera(count: usize, length: usize, part_reads: bool) -> ScriptedDevice {
    let mut device = ScriptedDevice::camera("Test");
    if !part_reads {
        device = device.without_part_reads();
    }
    for n in 0..count {
        device = device.file(ScriptedFile::new(&path(n), bytes(n, length)).modified(written(n)));
    }
    device
}

fn signature(n: usize, length: usize) -> FileSignature {
    FileSignature {
        len: length as u64,
        modified_ns: (1_800_000_000 + n as i64) * 1_000_000_000,
        identity: None,
    }
}

fn volume(id: &DeviceId) -> VolumeId {
    device_volume(id.as_str())
}

fn locator(id: &DeviceId, n: usize) -> DeviceLocator {
    DeviceLocator::new(volume(id), &path(n)).unwrap()
}

/// The files the device was asked to read or hand over, in order.
fn asked(devices: &ScriptedDevices) -> Vec<String> {
    devices
        .requests()
        .into_iter()
        .filter_map(|(_, request)| match request {
            ScriptedRequest::Read { path, .. } | ScriptedRequest::Download { path } => Some(path),
            ScriptedRequest::List | ScriptedRequest::Thumbnail { .. } => None,
        })
        .collect()
}

/// The device is asked in the lane's order — the look-ahead, visible cells, headers, the
/// background — whatever order the requests arrived in, one at a time. A waiting request whose
/// work was cancelled leaves the queue and never reaches the device; a running one lets its
/// caller go at once while the device finishes the range.
#[test]
fn device_previews_queue_serves_in_the_lanes_order_and_drops_what_nobody_wants() {
    let devices = ScriptedDevices::new();
    let id = devices.connect(camera(6, 64, true));
    let dir = temp_dir("device-previews-queue");
    let reads = DeviceReads::new(devices.port(), &dir);
    let queue = reads.queue(&volume(&id)).unwrap();
    let gate = Arc::new(Gate::new());
    gate.shut();
    {
        let gate = gate.clone();
        devices.before_each(move |_, _| gate.pass());
    }
    let flag = || {
        let flag = Arc::new(AtomicBool::new(false));
        let stop: Stop = {
            let flag = flag.clone();
            Arc::new(move || flag.load(Ordering::SeqCst))
        };
        (flag, stop)
    };
    let (passed, passed_stop) = flag();
    let (unwanted, unwanted_stop) = flag();
    thread::scope(|scope| {
        let read = |n: usize, class: ReadClass, stop: Stop| {
            let queue = queue.clone();
            scope.spawn(move || queue.read(&path(n), 0, 64, class, &stop))
        };
        // The device is busy with a range of a frame the loupe then passes.
        let running = read(0, ReadClass::LookAhead, passed_stop);
        gate.wait_reached(1, "the running read");
        let waiting = [
            (1, ReadClass::Background, never()),
            (2, ReadClass::Headers, never()),
            (3, ReadClass::Visible, unwanted_stop),
            (4, ReadClass::Visible, never()),
            (5, ReadClass::LookAhead, never()),
        ]
        .map(|(n, class, stop)| {
            let handle = read(n, class, stop);
            wait_for("the request to wait", || {
                (queue.waiting() == n).then_some(())
            });
            handle
        });
        // The passed frame's caller returns while its range still runs on the device.
        passed.store(true, Ordering::SeqCst);
        reads.wake();
        assert_eq!(running.join().unwrap(), Err(DeviceError::Cancelled));
        assert!(gate.holding(), "the device still holds the passed range");
        // The request nobody wants leaves the queue.
        unwanted.store(true, Ordering::SeqCst);
        reads.wake();
        wait_for("the unwanted request to leave", || {
            (queue.waiting() == 4).then_some(())
        });
        gate.open();
        let answers = waiting.map(|handle| handle.join().unwrap());
        assert_eq!(answers[2], Err(DeviceError::Cancelled));
        for (n, answer) in [(1, &answers[0]), (2, &answers[1]), (4, &answers[3])] {
            assert_eq!(answer.as_deref(), Ok(&bytes(n, 64)[..]), "file {n}");
        }
    });
    assert_eq!(
        asked(&devices),
        [path(0), path(5), path(4), path(2), path(1)],
        "the look-ahead, the visible cell, the header, the background; never the unwanted one"
    );
    assert_eq!(queue.waiting(), 0);
    assert!(queue.peak() <= DEVICE_QUEUE_CAPACITY);
    assert_eq!(queue.peak(), 5);
    assert_eq!(queue.sent(), 5, "one request at a time, each sent once");
    fs::remove_dir_all(dir).unwrap();
}

/// The spool never holds more than its bytes: a new file evicts the least recently used one
/// nothing holds, a held file stays, and a file waits for room while every other is held. A
/// spooled file is the device file's bytes with its signature's modification time; a file
/// already there is not read again; one larger than the spool is refused; and a fill the device
/// fails leaves nothing and frees what it reserved. With and without part reads.
#[test]
fn device_previews_spool_stays_within_its_bytes_and_evicts_the_least_recently_used() {
    const LENGTH: usize = 1000;
    for part_reads in [true, false] {
        let devices = ScriptedDevices::new();
        let id = devices.connect(camera(6, LENGTH, part_reads));
        let dir = temp_dir("device-previews-spool");
        // Room for two files and a half.
        let budget = 2 * LENGTH as u64 + LENGTH as u64 / 2;
        let reads = DeviceReads::with_spool(devices.port(), &dir, budget);
        let file = |n: usize| {
            reads.file(
                &locator(&id, n),
                signature(n, LENGTH),
                ReadClass::Visible,
                never(),
            )
        };
        let spooled = |n: usize| {
            file(n)
                .spooled()
                .unwrap_or_else(|error| panic!("{error:?}"))
        };

        let first = spooled(0);
        assert_eq!(first.path(), file(0).spool_path());
        assert!(first.path().starts_with(dir.join("devices").join("spool")));
        assert_eq!(fs::read(first.path()).unwrap(), bytes(0, LENGTH));
        let metadata = fs::metadata(first.path()).unwrap();
        assert!(FileSignature::of(&metadata).unchanged(&signature(0, LENGTH)));
        assert_eq!(metadata.modified().unwrap(), written(0));
        drop(first);
        drop(spooled(1));
        // The first again: it is there, and the device is not asked.
        let before = devices.requests().len();
        drop(spooled(0));
        assert_eq!(devices.requests().len(), before);
        // A third file takes the room of the least recently used, the second.
        let third = spooled(2);
        assert!(!file(1).spool_path().exists());
        assert!(file(0).spool_path().exists());
        // With the third and the first held, a fourth waits until one is let go.
        let held = spooled(0);
        thread::scope(|scope| {
            let waiting = scope.spawn(|| spooled(3));
            drop(held);
            let fourth = waiting.join().unwrap();
            assert_eq!(fs::read(fourth.path()).unwrap(), bytes(3, LENGTH));
        });
        assert!(third.path().exists(), "a held file is never evicted");
        assert!(!file(0).spool_path().exists());
        drop(third);

        // A file larger than the whole spool is refused, and nothing is read for it.
        let before = devices.requests().len();
        let large = reads.file(
            &locator(&id, 4),
            signature(4, budget as usize + 1),
            ReadClass::Visible,
            never(),
        );
        assert_eq!(
            large.spooled().map(drop).unwrap_err().kind,
            ErrorKind::ResourceLimit
        );
        assert_eq!(devices.requests().len(), before);

        // The device leaves mid-file: the read is `source-unavailable`, nothing is left behind,
        // and the bytes it reserved are free again. Making its room evicted one of the two.
        devices.disconnect_at(&id, &path(5), LENGTH as u64 / 2);
        let failed = file(5).spooled().map(drop).unwrap_err();
        assert_eq!(failed.kind, ErrorKind::SourceUnavailable, "{failed:?}");
        assert_eq!(reads.spool_usage().0, LENGTH as u64);
        let left: Vec<_> = fs::read_dir(dir.join("devices").join("spool"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(left.len(), 1, "the file still spooled: {left:?}");
        // The device is gone: the next read says so at once, and remembers nothing.
        let gone = file(5).spooled().map(drop).unwrap_err();
        assert_eq!(gone.kind, ErrorKind::SourceUnavailable, "{gone:?}");
        // Connected again, the same read works.
        devices.connect(camera(6, LENGTH, part_reads));
        assert_eq!(fs::read(spooled(5).path()).unwrap(), bytes(5, LENGTH));

        let (now, peak, _) = reads.spool_usage();
        assert!(peak <= budget, "{peak} of {budget}");
        assert!(now <= budget);
        let on_disk: u64 = fs::read_dir(dir.join("devices").join("spool"))
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .sum();
        assert_eq!(on_disk, now, "the spool counts what is on disk");
        let handed_over = devices
            .requests()
            .iter()
            .any(|(_, request)| matches!(request, ScriptedRequest::Download { .. }));
        assert_eq!(handed_over, !part_reads);
        fs::remove_dir_all(dir).unwrap();
    }
}

/// Opening a file asks the device for its first block, which tells a device that reads parts of
/// files from one that hands them over whole; the answer is kept, so it is asked once a device.
/// What an earlier process left in the spool is removed by the first fill.
#[test]
fn device_previews_a_device_without_part_reads_is_read_whole_through_the_spool() {
    let devices = ScriptedDevices::new();
    let id = devices.connect(camera(2, 300, false));
    let dir = temp_dir("device-previews-whole");
    let spool = dir.join("devices").join("spool");
    fs::create_dir_all(&spool).unwrap();
    fs::write(spool.join("left-by-an-earlier-process"), b"stale").unwrap();
    let reads = DeviceReads::new(devices.port(), &dir);
    let open = |n: usize| {
        reads
            .file(
                &locator(&id, n),
                signature(n, 300),
                ReadClass::Visible,
                never(),
            )
            .open()
            .unwrap_or_else(|error| panic!("{error:?}"))
    };
    for n in 0..2 {
        let Opened::Whole(spooled) = open(n) else {
            panic!("a device without part reads hands files over whole");
        };
        assert_eq!(fs::read(spooled.path()).unwrap(), bytes(n, 300));
    }
    assert!(!spool.join("left-by-an-earlier-process").exists());
    assert_eq!(
        devices
            .requests()
            .into_iter()
            .map(|(_, request)| request)
            .collect::<Vec<_>>(),
        // The one question is refused by the port, which knows from the listing; then each
        // file is handed over whole.
        [
            ScriptedRequest::Download { path: path(0) },
            ScriptedRequest::Download { path: path(1) },
        ]
    );
    let queue = reads.queue(&volume(&id)).unwrap();
    assert_eq!(queue.part_reads(), Some(false));
    assert_eq!(queue.sent(), 3, "the question was asked once");
    // A device that reads parts of files is read by ranges, and nothing is spooled.
    let ranged = devices.connect(camera(1, 300, true).id("scripted:ranged"));
    let file = reads.file(
        &locator(&ranged, 0),
        signature(0, 300),
        ReadClass::Visible,
        never(),
    );
    assert!(matches!(file.open(), Ok(Opened::Ranged(_))));
    assert!(!file.spool_path().exists());
    fs::remove_dir_all(dir).unwrap();
}
