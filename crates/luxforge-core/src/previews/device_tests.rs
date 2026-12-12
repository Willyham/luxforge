//! Previews of a connected device's files without the owner, over the scripted device port and the
//! same bytes on disk: every tier and the 100% region equal the disk's for a JPEG, a RAW with a
//! full-size embedded preview and a RAW without one (spooled and developed); a frame is read from
//! the device once; a passed frame stops after the range the device is answering; a device without
//! part reads draws its thumbnails at once, serves its frames through the spool and completes its
//! headers; a disconnect fails only that device's reads, is not the file's failure and reads again
//! after a reconnect, while cached tiers are still served; and the spool's bound, eviction and
//! start.
use super::{
    cache::{self, Store},
    device::DeviceAccess,
    lane::{self, Outcome, Task},
    preview_cache::{Fixture, camera_jpeg, header},
    region::{self, DeviceRegion, RegionRequest},
    spool::Spool,
};
use crate::{
    Error, ErrorKind, SourceTag,
    catalog_types::{
        DeviceKey, DeviceLocator, FileId, FilePlace, FileRecord, FileSignature, HeaderState,
        PixelRect, PreviewTier, SHARED_PREVIEW_BUDGET_BYTES, ViewItem, VolumeId,
    },
    index::{IndexDb, upsert_file},
    jobs::JobControl,
};
use luxforge_devices::{
    DeviceId, DevicePort, MAX_READ, Priority,
    scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest},
};
use luxforge_test_macros::slow;
use luxforge_testbase::Gate;
use std::{
    cell::Cell,
    fs,
    path::Path,
    sync::{Arc, mpsc::sync_channel},
    time::Duration,
};

const FOLDER: &str = "DCIM/100TEST";

fn port() -> ScriptedDevices {
    let (events, receiver) = sync_channel(256);
    // Nothing reads the port's events here: keep the receiver so the port never sees it gone.
    std::mem::forget(receiver);
    ScriptedDevices::new(events)
}

fn locator(id: DeviceId, name: &str) -> DeviceLocator {
    DeviceLocator::new(DeviceKey(id), &format!("{FOLDER}/{name}")).unwrap()
}

/// The signature a device's listing gives a file of `len` bytes.
fn listed(len: usize) -> FileSignature {
    FileSignature {
        len: len as u64,
        modified_ns: 1_790_000_000_000_000_000,
        identity: None,
    }
}

/// List `name` on device `id` in `index` as the device's listing would.
fn add_device_file(
    index: &mut IndexDb,
    id: DeviceId,
    name: &str,
    len: usize,
    kind: SourceTag,
    header: HeaderState,
) -> FileId {
    let place = locator(id, name);
    let record = FileRecord {
        folder: FilePlace::Device(place.folder()),
        path: FilePlace::Device(place),
        name: name.to_owned(),
        volume_id: VolumeId::parse("volume-device-0123").unwrap(),
        signature: listed(len),
        born_ns: None,
        kind,
        header,
        last_seen_ms: 0,
    };
    let tx = index.connection_mut().transaction().unwrap();
    let id = upsert_file(&tx, &record).unwrap();
    tx.commit().unwrap();
    id
}

fn store(fixture: &Fixture) -> Store {
    Store::new(
        fixture.index.connect().unwrap(),
        fixture.index.previews_dir(),
    )
}

fn access(port: &ScriptedDevices, id: DeviceId, spool: &Arc<Spool>) -> DeviceAccess {
    DeviceAccess {
        device: port.device(id),
        part_reads: true,
        priority: Priority::High,
        spool: Arc::clone(spool),
    }
}

fn task(file: FileId, tier: PreviewTier, device: Option<DeviceAccess>) -> Task {
    Task {
        key: (ViewItem::File(file), tier),
        control: JobControl::new(),
        budget: SHARED_PREVIEW_BUDGET_BYTES,
        develops: true,
        camera: None,
        device: device.map(Box::new),
        develop: None,
        hold: None,
        stage_hold: None,
    }
}

/// Run `task` on `store`: its outcome and how many thumbnail stages it wrote.
fn run(store: &mut Store, task: &Task) -> (Outcome, usize) {
    let stages = Cell::new(0);
    let outcome = lane::run(store, task, &|| stages.set(stages.get() + 1));
    (outcome, stages.get())
}

fn made(store: &mut Store, task: &Task) {
    let (outcome, _) = run(store, task);
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
}

/// The bytes of `file`'s `tier` as the cache holds it.
fn tier_bytes(fixture: &Fixture, file: FileId, tier: PreviewTier) -> Vec<u8> {
    let tiers = cache::file_tiers(fixture.index.connection(), file)
        .unwrap()
        .expect("the file is listed");
    fs::read(&tiers.tier(tier).expect("the tier is cached").path).unwrap()
}

fn rect(x: u32, y: u32, width: u32, height: u32) -> PixelRect {
    PixelRect {
        x,
        y,
        width,
        height,
    }
}

/// The region of the file on disk at `path`.
fn disk_region(path: &Path, kind: SourceTag, rect: PixelRect) -> region::RegionImage {
    let request = RegionRequest {
        path: path.to_path_buf(),
        kind,
        signature: FileSignature::of(&fs::metadata(path).unwrap()),
        rect,
        frame: None,
    };
    region::region(&request, JobControl::new().render_cancel()).unwrap()
}

/// The region of `name` on device `id`, through `access`.
fn device_region(
    id: DeviceId,
    name: &str,
    len: usize,
    kind: SourceTag,
    access: &DeviceAccess,
    rect: PixelRect,
) -> Result<region::RegionImage, Error> {
    let place = locator(id, name);
    region::device_region(
        &DeviceRegion {
            locator: &place,
            kind,
            signature: &listed(len),
            access,
            rect,
            frame: None,
        },
        &JobControl::new(),
    )
}

/// Quadrants of four colours, `width` × `height`, as a baseline JPEG.
fn quadrant_jpeg(width: u32, height: u32) -> Vec<u8> {
    let colours = [[220, 35, 45], [35, 190, 65], [40, 70, 220], [235, 195, 30]];
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let quadrant = usize::from(y >= height / 2) * 2 + usize::from(x >= width / 2);
            rgba.extend_from_slice(&colours[quadrant]);
            rgba.push(255);
        }
    }
    let mut out = Vec::new();
    luxforge_jpeg::encode::<_, Error>(
        &mut out,
        width,
        height,
        &rgba,
        &luxforge_jpeg::Settings {
            quality: 92,
            chroma: (1, 1),
            optimise: false,
            segments: &[],
            icc: None,
            pixels_per_inch: None,
        },
        &mut |_| Ok(()),
    )
    .unwrap();
    out
}

type Entry = (u16, u16, u32, Vec<u8>);

fn long(tag: u16, value: u32) -> Entry {
    (tag, 4, 1, value.to_le_bytes().to_vec())
}

fn short(tag: u16, value: u16) -> Entry {
    (tag, 3, 1, value.to_le_bytes().to_vec())
}

fn text(tag: u16, value: &str) -> Entry {
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    (tag, 2, bytes.len() as u32, bytes)
}

/// A little-endian IFD at `at` with its out-of-line values after it, and no next IFD.
fn ifd(at: usize, mut entries: Vec<Entry>) -> Vec<u8> {
    entries.sort_by_key(|entry| entry.0);
    let start = at + 2 + entries.len() * 12 + 4;
    let mut out = (entries.len() as u16).to_le_bytes().to_vec();
    let mut tail = Vec::new();
    for (tag, kind, count, value) in &entries {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        if value.len() <= 4 {
            let mut inline = [0_u8; 4];
            inline[..value.len()].copy_from_slice(value);
            out.extend_from_slice(&inline);
        } else {
            out.extend_from_slice(&((start + tail.len()) as u32).to_le_bytes());
            tail.extend_from_slice(value);
            if value.len() % 2 == 1 {
                tail.push(0);
            }
        }
    }
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&tail);
    out
}

/// A DNG as cameras write one, whose IFD0 holds a full-size JPEG preview of its `width` ×
/// `height` mosaic, stored past the mosaic: a RAW with a full-size embedded preview.
fn dng_with_full_size_preview(width: u32, height: u32) -> Vec<u8> {
    let preview = quadrant_jpeg(width, height);
    let ifd0_entries = |sub: u32, jpeg: u32| {
        vec![
            long(254, 1),
            long(256, width),
            long(257, height),
            (
                258,
                3,
                3,
                [8_u16, 8, 8].iter().flat_map(|v| v.to_le_bytes()).collect(),
            ),
            short(259, 7),
            short(262, 6),
            text(271, "Example"),
            text(272, "Sensor"),
            long(273, jpeg),
            short(277, 3),
            long(278, height),
            long(279, preview.len() as u32),
            short(284, 1),
            long(330, sub),
            (50_706, 1, 4, vec![1, 4, 0, 0]),
        ]
    };
    let raw_entries = |data: u32| {
        vec![
            long(254, 0),
            long(256, width),
            long(257, height),
            short(258, 16),
            short(259, 1),
            short(262, 32_803),
            long(273, data),
            short(277, 1),
            long(278, height),
            long(279, width * height * 2),
            short(284, 1),
            (33_421, 3, 2, vec![2, 0, 2, 0]),
            (33_422, 1, 4, vec![0, 1, 1, 2]),
            long(50_717, 65_535),
        ]
    };
    let ifd0_len = ifd(8, ifd0_entries(0, 0)).len();
    let sub_at = (8 + ifd0_len).next_multiple_of(2);
    let sub_len = ifd(sub_at, raw_entries(0)).len();
    let raw_at = (sub_at + sub_len).next_multiple_of(2);
    let jpeg_at = raw_at + (width * height * 2) as usize;
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend(ifd(8, ifd0_entries(sub_at as u32, jpeg_at as u32)));
    out.resize(sub_at, 0);
    out.extend(ifd(sub_at, raw_entries(raw_at as u32)));
    out.resize(raw_at, 0);
    for i in 0..width * height {
        out.extend_from_slice(&((i * 37 % 60_000) as u16).to_le_bytes());
    }
    out.extend_from_slice(&preview);
    out
}

/// A JPEG original and a RAW with a full-size embedded preview: each tier made from the device
/// is byte for byte the tier made from the same bytes on disk, as is a 100% region; asking for a
/// tier again reads nothing from the device.
#[test]
#[slow]
fn device_previews_tiers_and_regions_equal_the_disk_and_a_frame_is_read_once() {
    let mut fixture = Fixture::new("device-previews-equal");
    let (jpeg, offset, len) = camera_jpeg((1200, 800), (160, 106), 6);
    let dng = dng_with_full_size_preview(1024, 768);
    let port = port();
    let id = port.connect(
        ScriptedDevice::camera("Z 6")
            .file(ScriptedFile::new(&format!("{FOLDER}/A.JPG"), jpeg.clone()))
            .file(ScriptedFile::new(&format!("{FOLDER}/B.DNG"), dng.clone())),
    );
    let spool = Spool::new(&fixture.root.join("catalog.index"));
    let access = access(&port, id, &spool);
    let cases = [
        (
            "A.JPG",
            jpeg,
            SourceTag::Jpeg,
            header(6, Some((offset, len, (160, 106)))),
            rect(100, 300, 240, 180),
        ),
        (
            "B.DNG",
            dng,
            SourceTag::Raw,
            header(1, None),
            rect(400, 300, 256, 200),
        ),
    ];
    for (name, bytes, kind, head, rect) in cases {
        let path = fixture.file(name, &bytes);
        let disk = fixture.add(&path, kind, head.clone());
        let device = add_device_file(&mut fixture.index, id, name, bytes.len(), kind, head);
        let mut store = store(&fixture);
        for tier in [PreviewTier::Grid, PreviewTier::Loupe] {
            made(&mut store, &task(disk, tier, None));
            made(&mut store, &task(device, tier, Some(access.clone())));
            assert!(
                tier_bytes(&fixture, device, tier) == tier_bytes(&fixture, disk, tier),
                "{name}'s {tier:?} tier"
            );
        }
        let served = port.requests(id).len();
        for tier in [PreviewTier::Grid, PreviewTier::Loupe] {
            made(&mut store, &task(device, tier, Some(access.clone())));
        }
        assert_eq!(
            port.requests(id).len(),
            served,
            "{name}: a tier asked for again reads nothing from the device"
        );
        let from_device = device_region(id, name, bytes.len(), kind, &access, rect).unwrap();
        assert!(
            from_device == disk_region(&path, kind, rect),
            "{name}'s region"
        );
        assert_eq!(
            from_device.origin,
            crate::catalog_types::PreviewOrigin::Embedded
        );
        // Neither the embedded preview nor the JPEG needed the whole file in the spool.
        assert!(!spool.holds(&locator(id, name), &listed(bytes.len())));
    }
    let reads: Vec<u64> = port
        .requests(id)
        .into_iter()
        .filter_map(|request| match request {
            ScriptedRequest::Read { length, .. } => Some(length),
            _ => None,
        })
        .collect();
    assert!(reads.iter().all(|length| *length <= MAX_READ), "{reads:?}");
}

/// A RAW without a usable preview is fetched whole into the spool and developed from there: its
/// tiers and its 100% region equal the same file's developed on disk, and its next region reads
/// nothing from the device.
#[test]
#[slow]
fn device_previews_a_raw_without_a_preview_is_spooled_and_developed() {
    let mut fixture = Fixture::new("device-previews-developed");
    let bracket = crate::merge::hdr::hdr_bracket::Bracket::new(
        &crate::merge::hdr::hdr_bracket::BracketSpec {
            frames: 2,
            noise: false,
            ..crate::merge::hdr::hdr_bracket::BracketSpec::default()
        },
    );
    luxforge_raw::admit_test_cameras();
    let dng = bracket.dng(0);
    let port = port();
    let id = port.connect(
        ScriptedDevice::camera("Test camera")
            .file(ScriptedFile::new(&format!("{FOLDER}/C.DNG"), dng.clone())),
    );
    let spool = Spool::new(&fixture.root.join("catalog.index"));
    let access = access(&port, id, &spool);
    let path = fixture.file("C.DNG", &dng);
    let disk = fixture.add(&path, SourceTag::Raw, header(1, None));
    let device = add_device_file(
        &mut fixture.index,
        id,
        "C.DNG",
        dng.len(),
        SourceTag::Raw,
        header(1, None),
    );
    let mut store = store(&fixture);
    for tier in [PreviewTier::Grid, PreviewTier::Loupe] {
        made(&mut store, &task(disk, tier, None));
        made(&mut store, &task(device, tier, Some(access.clone())));
        assert!(
            tier_bytes(&fixture, device, tier) == tier_bytes(&fixture, disk, tier),
            "the {tier:?} tier"
        );
    }
    assert!(spool.holds(&locator(id, "C.DNG"), &listed(dng.len())));
    let rect = rect(200, 100, 320, 240);
    let from_device = device_region(id, "C.DNG", dng.len(), SourceTag::Raw, &access, rect).unwrap();
    assert!(from_device == disk_region(&path, SourceTag::Raw, rect));
    assert_eq!(
        from_device.origin,
        crate::catalog_types::PreviewOrigin::Developed
    );
    let served = port.requests(id).len();
    device_region(id, "C.DNG", dng.len(), SourceTag::Raw, &access, rect).unwrap();
    assert_eq!(port.requests(id).len(), served);
}

/// The held arrow over a slow device: the frame passed while its read is on the device stops
/// after that one range, and the next frame is read; the spool takes nothing for either.
#[test]
#[slow]
fn device_previews_a_passed_frame_stops_after_the_range_on_the_device() {
    let mut fixture = Fixture::new("device-previews-held-arrow");
    // A camera JPEG with bytes past its last EOI, three ranges long.
    let (mut passed, _, _) = camera_jpeg((640, 480), (160, 120), 1);
    passed.resize(2 * MAX_READ as usize + 4096, 0);
    let (next, _, _) = camera_jpeg((640, 480), (160, 120), 1);
    let gate = Arc::new(Gate::new());
    gate.shut();
    let held = Arc::clone(&gate);
    let port = port();
    let id = port.connect(
        ScriptedDevice::camera("Slow camera")
            .delay(Duration::from_millis(5))
            .file(ScriptedFile::new(
                &format!("{FOLDER}/P.JPG"),
                passed.clone(),
            ))
            .file(ScriptedFile::new(&format!("{FOLDER}/N.JPG"), next.clone()))
            .hold_at(&format!("{FOLDER}/P.JPG"), MAX_READ + 1, move || {
                held.pass()
            }),
    );
    let spool = Spool::new(&fixture.root.join("catalog.index"));
    let access = access(&port, id, &spool);
    let pending = HeaderState::Pending;
    let passed_file = add_device_file(
        &mut fixture.index,
        id,
        "P.JPG",
        passed.len(),
        SourceTag::Jpeg,
        pending.clone(),
    );
    let next_file = add_device_file(
        &mut fixture.index,
        id,
        "N.JPG",
        next.len(),
        SourceTag::Jpeg,
        pending,
    );
    let passed_task = task(passed_file, PreviewTier::Loupe, Some(access.clone()));
    let control = Arc::clone(&passed_task.control);
    let mut passed_store = store(&fixture);
    let worker = std::thread::spawn(move || run(&mut passed_store, &passed_task).0);
    gate.wait_reached(1, "the passed frame's second range");
    control.cancel("the arrow moved on");
    gate.open();
    let outcome = worker.join().unwrap();
    assert_eq!(
        outcome.result.as_ref().map_err(|error| error.kind),
        Err(ErrorKind::Cancelled),
        "{:?}",
        outcome.result
    );
    assert!(!outcome.permanent);
    made(
        &mut store(&fixture),
        &task(next_file, PreviewTier::Loupe, Some(access)),
    );
    let passed_reads: Vec<u64> = port
        .requests(id)
        .into_iter()
        .filter_map(|request| match request {
            ScriptedRequest::Read { path, offset, .. } if path.ends_with("P.JPG") => Some(offset),
            _ => None,
        })
        .collect();
    assert_eq!(
        passed_reads,
        [0, MAX_READ],
        "no range of the passed frame after the one on the device"
    );
    assert_eq!(spool.bytes(), 0);
}

/// A device without part reads draws its grid at once from the thumbnails it keeps, serves the
/// frame through the spool with one download, and completes the header its listing left pending;
/// its tiers equal the disk's.
#[test]
#[slow]
fn device_previews_a_device_without_part_reads_serves_frames_through_the_spool() {
    let mut fixture = Fixture::new("device-previews-no-part-reads");
    let (jpeg, offset, len) = camera_jpeg((1200, 800), (160, 106), 6);
    let thumbnail = quadrant_jpeg(160, 106);
    let port = port();
    let id = port.connect(
        ScriptedDevice::camera("Old camera")
            .without_part_reads()
            .file(ScriptedFile::new(&format!("{FOLDER}/D.JPG"), jpeg.clone()).thumbnail(thumbnail)),
    );
    let spool = Spool::new(&fixture.root.join("catalog.index"));
    let access = DeviceAccess {
        part_reads: false,
        ..access(&port, id, &spool)
    };
    let path = fixture.file("D.JPG", &jpeg);
    let disk = fixture.add(
        &path,
        SourceTag::Jpeg,
        header(6, Some((offset, len, (160, 106)))),
    );
    let device = add_device_file(
        &mut fixture.index,
        id,
        "D.JPG",
        jpeg.len(),
        SourceTag::Jpeg,
        HeaderState::Pending,
    );
    let mut store = store(&fixture);
    made(&mut store, &task(disk, PreviewTier::Grid, None));
    let (outcome, stages) = run(
        &mut store,
        &task(device, PreviewTier::Grid, Some(access.clone())),
    );
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert_eq!(
        stages, 1,
        "the device's own thumbnail is the grid's first stage"
    );
    assert!(outcome.header_written);
    let record = crate::index::file(fixture.index.connection(), device)
        .unwrap()
        .unwrap();
    let disk_record = crate::index::file(fixture.index.connection(), disk)
        .unwrap()
        .unwrap();
    assert!(matches!(record.header, HeaderState::Ok(_)));
    assert!(
        record.header == crate::index::header_of_copy(&path),
        "the header read from the spooled copy is the disk file's"
    );
    let _ = disk_record;
    assert_eq!(
        record.signature,
        listed(jpeg.len()),
        "the listing's signature stays"
    );
    assert!(matches!(record.path, FilePlace::Device(_)));
    assert!(
        tier_bytes(&fixture, device, PreviewTier::Grid)
            == tier_bytes(&fixture, disk, PreviewTier::Grid)
    );
    made(&mut store, &task(disk, PreviewTier::Loupe, None));
    let (outcome, _) = run(&mut store, &task(device, PreviewTier::Loupe, Some(access)));
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert!(!outcome.header_written, "the header is written once");
    assert!(
        tier_bytes(&fixture, device, PreviewTier::Loupe)
            == tier_bytes(&fixture, disk, PreviewTier::Loupe)
    );
    let requests = port.requests(id);
    let downloads = requests
        .iter()
        .filter(|request| matches!(request, ScriptedRequest::Download { .. }))
        .count();
    let reads = requests
        .iter()
        .filter(|request| matches!(request, ScriptedRequest::Read { .. }))
        .count();
    assert_eq!((downloads, reads), (1, 0), "{requests:?}");
    assert!(
        requests
            .iter()
            .position(|request| matches!(request, ScriptedRequest::Thumbnail { .. }))
            < requests
                .iter()
                .position(|request| matches!(request, ScriptedRequest::Download { .. })),
        "the thumbnail before the download: {requests:?}"
    );
}

/// A device unplugged mid-read fails that read `source-unavailable`, which is not the file's
/// failure; another device's read goes on; the cached tier is still served while the device is
/// away; and the frame reads after it reconnects.
#[test]
#[slow]
fn device_previews_a_disconnect_fails_only_its_reads_and_reads_after_reconnect() {
    let mut fixture = Fixture::new("device-previews-disconnect");
    let (jpeg, offset, len) = camera_jpeg((800, 600), (160, 120), 1);
    let head = header(1, Some((offset, len, (160, 120))));
    let port = port();
    let shot = || ScriptedFile::new(&format!("{FOLDER}/E.JPG"), jpeg.clone());
    let unplugged = port.connect(
        ScriptedDevice::camera("Camera A")
            .file(shot())
            .disconnect_at(&format!("{FOLDER}/E.JPG"), 1000),
    );
    let other = port.connect(ScriptedDevice::camera("Camera B").file(shot()));
    let spool = Spool::new(&fixture.root.join("catalog.index"));
    let on_a = add_device_file(
        &mut fixture.index,
        unplugged,
        "E.JPG",
        jpeg.len(),
        SourceTag::Jpeg,
        head.clone(),
    );
    let on_b = add_device_file(
        &mut fixture.index,
        other,
        "E.JPG",
        jpeg.len(),
        SourceTag::Jpeg,
        head,
    );
    let mut store = store(&fixture);
    let (outcome, _) = run(
        &mut store,
        &task(
            on_a,
            PreviewTier::Loupe,
            Some(access(&port, unplugged, &spool)),
        ),
    );
    assert_eq!(
        outcome.result.as_ref().map_err(|error| error.kind),
        Err(ErrorKind::SourceUnavailable),
        "{:?}",
        outcome.result
    );
    assert!(
        !outcome.permanent,
        "a device that left is not the file's failure"
    );
    made(
        &mut store,
        &task(on_b, PreviewTier::Loupe, Some(access(&port, other, &spool))),
    );
    // Away, the device's file has no new tier, and its cached one is still served.
    let away = DeviceAccess {
        device: None,
        ..access(&port, other, &spool)
    };
    port.disconnect(other);
    made(
        &mut store,
        &task(on_b, PreviewTier::Loupe, Some(away.clone())),
    );
    let (outcome, _) = run(&mut store, &task(on_b, PreviewTier::Grid, Some(away)));
    assert_eq!(
        outcome.result.as_ref().map_err(|error| error.kind),
        Err(ErrorKind::SourceUnavailable)
    );
    assert!(!outcome.permanent);
    // Reconnected, the same camera's frame reads.
    let again = port.connect(ScriptedDevice::camera("Camera A").file(shot()));
    assert_eq!(again, unplugged);
    made(
        &mut store,
        &task(on_a, PreviewTier::Loupe, Some(access(&port, again, &spool))),
    );
}

/// The spool fetches a file once, evicts the least recently used file no one uses to stay
/// within its bound, never one in use, refuses a file larger than its bound, and starts empty.
#[test]
fn device_previews_the_spool_evicts_at_its_bound_and_starts_empty() {
    let fixture = Fixture::new("device-previews-spool");
    let names = ["F1.JPG", "F2.JPG", "F3.JPG", "F4.JPG", "BIG.JPG"];
    let port = port();
    let mut device = ScriptedDevice::camera("Spooling camera").without_part_reads();
    for (at, name) in names.iter().enumerate() {
        let len = if *name == "BIG.JPG" { 4000 } else { 1000 };
        device = device.file(ScriptedFile::new(
            &format!("{FOLDER}/{name}"),
            vec![at as u8; len],
        ));
    }
    let id = port.connect(device);
    let handle = port.device(id).unwrap();
    let dir = fixture.root.join("spool");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("left-by-an-earlier-run.jpg"), b"old").unwrap();
    let spool = Spool::with_budget(dir.clone(), 3000);
    let control = JobControl::new();
    let fetch = |name: &str| {
        let len = if name == "BIG.JPG" { 4000 } else { 1000 };
        spool.fetch(
            &handle,
            &locator(id, name),
            &listed(len),
            Priority::Background,
            &control,
        )
    };
    let first = fetch("F1.JPG").unwrap();
    assert!(
        !dir.join("left-by-an-earlier-run.jpg").exists(),
        "the spool starts empty"
    );
    assert_eq!(fs::read(first.path()).unwrap(), vec![0; 1000]);
    drop(first);
    drop(fetch("F2.JPG").unwrap());
    let third = fetch("F3.JPG").unwrap();
    // F1 is the least recently used and in use by no one.
    let fourth = fetch("F4.JPG").unwrap();
    assert!(!spool.holds(&locator(id, "F1.JPG"), &listed(1000)));
    assert!(spool.holds(&locator(id, "F2.JPG"), &listed(1000)));
    assert_eq!(spool.files_on_disk().len(), 3);
    assert!(spool.bytes() <= 3000);
    let downloads = || {
        port.requests(id)
            .iter()
            .filter(|request| matches!(request, ScriptedRequest::Download { .. }))
            .count()
    };
    let before = downloads();
    let second = fetch("F2.JPG").unwrap();
    assert_eq!(downloads(), before, "a spooled file is not fetched again");
    // Every file in the spool is in use: nothing is evicted, and the fetch waits for room.
    assert_eq!(fetch("F1.JPG").unwrap_err().kind, ErrorKind::NotReady);
    assert_eq!(fetch("BIG.JPG").unwrap_err().kind, ErrorKind::ResourceLimit);
    assert!(third.path().exists() && fourth.path().exists() && second.path().exists());
    assert_eq!(spool.files_on_disk().len(), 3, "no partial file is left");
}
