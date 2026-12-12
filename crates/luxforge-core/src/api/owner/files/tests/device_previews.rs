//! Previews from a connected camera (`docs/design/connected-cameras.md`, "Reading from a
//! device"), through the catalog owner over the scripted device port: every tier and the 100%
//! region against the same file on disk, a held arrow over a device held at a range, a device
//! that does not read parts of files, and a device that leaves mid-read.
use super::{
    device_source::{Fixture, ago, volume},
    finished, put, refresh,
};
use crate::{
    catalog_types::{FileId, HeaderState},
    device_reads::{DEVICE_QUEUE_CAPACITY, SPOOL_BYTES},
    merge::hdr::hdr_bracket,
};
use luxforge_devices::{
    DeviceId, MAX_READ, ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest,
};
use luxforge_test_macros::slow;
use luxforge_testbase::{Gate, paths, wait_for};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// A 48 × 32 baseline JPEG, for a device's thumbnail and a RAW's reduced preview.
fn small_jpeg() -> Vec<u8> {
    fs::read(paths::fixture("s0/jpeg-scan-444-interleaved.jpg")).unwrap()
}

/// A JPEG of `width` × `height`: a ramp, so every region of it differs.
fn ramp_jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&[(x * 255 / width) as u8, (y * 255 / height) as u8, 96, 255]);
        }
    }
    let mut out = Vec::new();
    luxforge_jpeg::encode::<_, crate::Error>(
        &mut out,
        width,
        height,
        &rgba,
        &luxforge_jpeg::Settings {
            quality: 90,
            chroma: (2, 2),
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

/// One IFD entry: tag, type, count and its value's bytes.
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
    let mut payload = at + 2 + entries.len() * 12 + 4;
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
            out.extend_from_slice(&(payload as u32).to_le_bytes());
            tail.extend_from_slice(value);
            if value.len() % 2 == 1 {
                tail.push(0);
            }
            payload = at + 2 + entries.len() * 12 + 4 + tail.len();
        }
    }
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&tail);
    out
}

/// A DNG laid out as cameras write one: IFD0 holds `preview`, a JPEG of `preview_size`, with the
/// make, model and DNG version, and its one SubIFD a 16-bit RGGB mosaic of `width` × `height`.
/// The preview is stored last, past the mosaic, so reading it is a read of its own.
fn dng_with_preview(preview: &[u8], preview_size: (u32, u32), width: u32, height: u32) -> Vec<u8> {
    let ifd0_entries = |sub: u32, jpeg: u32| {
        vec![
            long(254, 1),
            long(256, preview_size.0),
            long(257, preview_size.1),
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
            long(278, preview_size.1),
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
    // Sizes do not depend on the offsets, so lay out once with zeros, then for real.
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
    out.extend_from_slice(preview);
    out
}

/// A JPEG original of more than two of a device's ranges: a small picture and, after its end,
/// what a camera may leave there, which every reader cuts off.
fn long_jpeg(seed: u8) -> Vec<u8> {
    let mut bytes = ramp_jpeg(96 + u32::from(seed), 64);
    bytes.resize(2 * MAX_READ + 300_000 + usize::from(seed), 0);
    bytes
}

const FOLDER: &str = "DCIM/100TEST";

fn on_device(name: &str) -> String {
    format!("{FOLDER}/{name}")
}

/// The index's file named `name`: the one on the device, or the one on disk.
fn file(fixture: &Fixture, name: &str, device: bool) -> FileId {
    fixture
        .records()
        .into_iter()
        .find(|(_, record)| record.name == name && record.path.device().is_some() == device)
        .unwrap_or_else(|| panic!("{name} is listed"))
        .0
}

fn item(file: FileId) -> Value {
    json!({"kind": "file", "file_id": file.0})
}

/// Ask for `file`'s `tier` at `priority`: the answer.
fn read(fixture: &Fixture, file: FileId, tier: &str, priority: &str) -> Value {
    fixture.ok(
        "preview.read",
        json!({"item": item(file), "tier": tier, "priority": priority}),
    )
}

/// `file`'s `tier` once it is made: what the lane says of it, and its JPEG.
fn tier(fixture: &Fixture, file: FileId, tier: &str) -> (Value, Vec<u8>) {
    let answer = read(fixture, file, tier, "visible");
    let preview = if answer["state"] == "ready" {
        answer["preview"].clone()
    } else {
        let job = finished(fixture.owner(), fixture.client, &answer["job_id"]);
        assert_eq!(job["status"], "ready", "{job}");
        job["result"].clone()
    };
    let bytes = fs::read(preview["path"].as_str().unwrap()).unwrap();
    (
        json!({
            "width": preview["width"],
            "height": preview["height"],
            "origin": preview["origin"],
        }),
        bytes,
    )
}

/// The 100% region `rect` of `file`: what the lane says of it and its JPEG, or its error's code.
fn region(fixture: &Fixture, file: FileId, rect: [u32; 4]) -> Result<(Value, Vec<u8>), String> {
    let started = fixture.ok(
        "preview.region",
        json!({
            "item": item(file),
            "rect": {"x": rect[0], "y": rect[1], "width": rect[2], "height": rect[3]},
        }),
    );
    let job = finished(fixture.owner(), fixture.client, &started["job_id"]);
    if job["status"] != "ready" {
        return Err(job["error"]["code"].as_str().unwrap().to_owned());
    }
    let answer = &job["result"];
    let bytes = fs::read(answer["path"].as_str().unwrap()).unwrap();
    Ok((
        json!({
            "rect": answer["rect"],
            "frame": answer["frame"],
            "origin": answer["origin"],
        }),
        bytes,
    ))
}

/// The requests the device received for `name`, by kind: ranges, thumbnails, hand-overs.
fn asked(devices: &ScriptedDevices, name: &str) -> (usize, usize, usize) {
    let wanted = on_device(name);
    let mut counts = (0, 0, 0);
    for (_, request) in devices.requests() {
        match request {
            ScriptedRequest::Read { path, .. } if path == wanted => counts.0 += 1,
            ScriptedRequest::Thumbnail { path } if path == wanted => counts.1 += 1,
            ScriptedRequest::Download { path } if path == wanted => counts.2 += 1,
            _ => {}
        }
    }
    counts
}

/// Every tier and the 100% region of a device file equal the same file's from disk, byte for
/// byte, over a device that reads parts of files and one that hands them over whole: a JPEG
/// original, a RAW with a full-size embedded preview, a RAW with a reduced preview (its tiers
/// from the preview by ranges; its region needs a development Luxforge cannot make of that
/// camera, on disk as on the device), and a RAW with no preview at all, developed from the
/// spooled file. A tier already made is served from the cache: the device is not read again.
#[test]
#[slow]
fn device_previews_every_tier_and_region_equal_the_same_files_from_disk() {
    luxforge_raw::admit_test_cameras();
    let bracket = hdr_bracket::Bracket::new(&hdr_bracket::BracketSpec {
        frames: 2,
        noise: false,
        ..hdr_bracket::BracketSpec::default()
    });
    let files: Vec<(&str, Vec<u8>)> = vec![
        (
            "A_0001.JPG",
            fs::read(paths::fixture("s0/orientation-6.jpg")).unwrap(),
        ),
        (
            "B_0002.DNG",
            dng_with_preview(&ramp_jpeg(64, 48), (64, 48), 64, 48),
        ),
        (
            "C_0003.DNG",
            dng_with_preview(&small_jpeg(), (48, 32), 1024, 768),
        ),
        ("D_0004.DNG", bracket.dng(0)),
    ];
    for part_reads in [true, false] {
        let devices = ScriptedDevices::new();
        let fixture = Fixture::new(
            if part_reads {
                "previews-equal"
            } else {
                "previews-equal-whole"
            },
            devices.port(),
        );
        fixture.turn_on();
        let card = fixture.dir.join("card");
        let mut camera = ScriptedDevice::camera("Z 6");
        if !part_reads {
            camera = camera.without_part_reads();
        }
        for (at, (name, bytes)) in files.iter().enumerate() {
            put(&card.join(FOLDER).join(name), bytes);
            camera = camera
                .file(ScriptedFile::new(&on_device(name), bytes.clone()).modified(ago(at as u64)));
        }
        refresh(
            fixture.owner(),
            fixture.client,
            json!({"kind": "folder", "path": card}),
        );
        let id = devices.connect(camera);
        let entry = fixture.listed(&volume(&id));
        assert_eq!(entry["part_reads"], part_reads, "{entry}");
        devices.clear_requests();

        for (name, bytes) in &files {
            let (disk, device) = (file(&fixture, name, false), file(&fixture, name, true));
            for which in ["grid", "loupe"] {
                let expected = tier(&fixture, disk, which);
                let made = tier(&fixture, device, which);
                assert_eq!(
                    made.0, expected.0,
                    "{name} {which}, part reads {part_reads}"
                );
                assert!(
                    made.1 == expected.1,
                    "{name} {which}: the tier's bytes, part reads {part_reads}"
                );
            }
            // The region around the frame's middle, at the size the smallest frame allows.
            let rect = [8, 4, 24, 16];
            let expected = region(&fixture, disk, rect);
            let made = region(&fixture, device, rect);
            match (&made, &expected) {
                (Ok(made), Ok(expected)) => {
                    assert_eq!(made.0, expected.0, "{name}, part reads {part_reads}");
                    assert!(
                        made.1 == expected.1,
                        "{name}: the region's bytes, part reads {part_reads}"
                    );
                }
                (Err(made), Err(expected)) => {
                    assert_eq!(made, expected, "{name}, part reads {part_reads}");
                }
                _ => panic!(
                    "{name}: the device answered {:?}, the disk {:?}",
                    made.as_ref().map(|answer| &answer.0),
                    expected.as_ref().map(|answer| &answer.0)
                ),
            }
            let expected_region = match *name {
                "A_0001.JPG" | "B_0002.DNG" => Ok("embedded"),
                "C_0003.DNG" => Err("unsupported-input"),
                _ => Ok("developed"),
            };
            assert_eq!(
                made.as_ref()
                    .map(|answer| answer.0["origin"].as_str().unwrap())
                    .map_err(String::as_str),
                expected_region,
                "{name}, part reads {part_reads}"
            );
            let origin = tier(&fixture, device, "loupe").0["origin"].clone();
            assert_eq!(
                origin,
                if *name == "D_0004.DNG" {
                    "developed"
                } else {
                    "embedded"
                },
                "{name}"
            );
            // A device that reads no parts of files hands each over once, for its header, and
            // every later read is of the spooled file.
            let (ranges, _, whole) = asked(&devices, name);
            if part_reads {
                assert!(ranges > 0 && whole == 0, "{name}: {ranges} {whole}");
                assert!(
                    ranges <= 4 * bytes.len().div_ceil(256 * 1024) + 8,
                    "{name}: {ranges} ranges"
                );
            } else {
                assert_eq!((ranges, whole), (0, 0), "{name}: spooled with its header");
            }
        }
        // Every tier is cached by the file's signature: asked again, nothing reaches the device.
        devices.clear_requests();
        for (name, _) in &files {
            let device = file(&fixture, name, true);
            for which in ["grid", "loupe"] {
                assert_eq!(read(&fixture, device, which, "visible")["state"], "ready");
            }
        }
        assert_eq!(devices.requests(), []);
        let reads = fixture.owner().device_reads().expect("devices are on");
        let (held, peak, _) = reads.spool_usage();
        assert!(held <= SPOOL_BYTES && peak <= SPOOL_BYTES);
        for (_, queue) in reads.queues() {
            assert!(queue.peak() <= DEVICE_QUEUE_CAPACITY);
            assert_eq!(queue.waiting(), 0);
        }
        crate::previews::region::release_development();
    }
}

/// A held arrow over a slow device: each frame the loupe passes has its look-ahead read
/// cancelled. The frame whose range the device was reading costs that one range and no more;
/// the frames passed while it ran never reach the device; the frame the arrow stops on is read
/// whole. The queue stays within its bound and the spool is not used.
#[test]
fn device_previews_a_held_arrow_leaves_no_passed_frames_read_running_beyond_one_range() {
    const FRAMES: usize = 6;
    let name = |n: usize| format!("F_{n:04}.JPG");
    let devices = ScriptedDevices::new();
    let fixture = Fixture::new("previews-held-arrow", devices.port());
    fixture.turn_on();
    let mut camera = ScriptedDevice::camera("Z 6");
    for n in 0..FRAMES {
        camera = camera.file(
            ScriptedFile::new(&on_device(&name(n)), long_jpeg(n as u8)).modified(ago(n as u64)),
        );
    }
    let id = devices.connect(camera);
    fixture.listed(&volume(&id));
    devices.clear_requests();

    // The device is slow: its first range of a frame is held until the arrow is released.
    let gate = Arc::new(Gate::new());
    gate.shut();
    {
        let gate = gate.clone();
        devices.before_each(move |_, request| {
            if matches!(request, ScriptedRequest::Read { .. }) {
                gate.pass();
            }
        });
    }
    let frames: Vec<FileId> = (0..FRAMES)
        .map(|n| file(&fixture, &name(n), true))
        .collect();
    let ask = |n: usize| {
        let answer = read(&fixture, frames[n], "loupe", "look-ahead");
        assert_eq!(answer["state"], "queued", "{answer}");
        answer["job_id"].clone()
    };
    let first = ask(0);
    gate.wait_reached(1, "the first frame's first range");
    let mut passed = vec![first];
    for n in 1..FRAMES - 1 {
        // The arrow moves on: the frame passed is cancelled, the next asked for.
        let cancelled = fixture.ok("job.cancel", json!({"job_id": passed[n - 1]}));
        assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
        passed.push(ask(n));
    }
    let cancelled = fixture.ok("job.cancel", json!({"job_id": passed[FRAMES - 2]}));
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    let last = ask(FRAMES - 1);
    // Every passed frame's worker has let go while the device still holds the one range.
    let reads = fixture.owner().device_reads().expect("devices are on");
    let queue = reads.queues().pop().expect("the device's queue").1;
    wait_for("the last frame alone to wait for the device", || {
        (queue.waiting() == 1).then_some(())
    });
    assert!(
        gate.holding(),
        "the device still reads the first frame's range"
    );
    assert_eq!(gate.reached(), 1);
    gate.open();
    let job = finished(fixture.owner(), fixture.client, &last);
    assert_eq!(job["status"], "ready", "{job}");

    assert_eq!(
        asked(&devices, &name(0)),
        (1, 0, 0),
        "the range running when the frame was passed, and no more"
    );
    for n in 1..FRAMES - 1 {
        assert_eq!(
            asked(&devices, &name(n)),
            (0, 0, 0),
            "frame {n} never reached the device"
        );
    }
    let (ranges, _, whole) = asked(&devices, &name(FRAMES - 1));
    assert_eq!(whole, 0);
    assert_eq!(
        ranges,
        1 + (long_jpeg(0).len() - 256 * 1024).div_ceil(MAX_READ),
        "the frame is read once: its first block, then the rest a range at a time"
    );
    assert!(devices.requests().iter().all(|(_, request)| !matches!(
        request,
        ScriptedRequest::Read { length, .. } if *length > MAX_READ
    )));
    assert!(queue.peak() <= DEVICE_QUEUE_CAPACITY);
    assert_eq!(queue.waiting(), 0);
    assert_eq!(reads.spool_usage(), (0, 0, 0), "nothing was spooled");
    // A passed frame is not remembered as a failure: asked for again, it is read.
    let again = ask(1);
    let job = finished(fixture.owner(), fixture.client, &again);
    assert_eq!(job["status"], "ready", "{job}");
}

/// A device that does not read parts of files draws its thumbnails at once: a visible cell's
/// thumbnail is asked for ahead of the whole files the headers wait for, and is the grid's first
/// stage before any of the file itself is read. The visible frame is then served from the file
/// handed over into the spool, once, and its header is read from the same spooled file.
#[test]
fn device_previews_without_part_reads_draw_thumbnails_at_once_and_read_through_the_spool() {
    let names = ["W_0001.JPG", "W_0002.JPG", "W_0003.JPG", "W_0004.JPG"];
    let picture = fs::read(paths::fixture("s0/orientation-1.jpg")).unwrap();
    let devices = ScriptedDevices::new();
    let fixture = Fixture::new("previews-whole-files", devices.port());
    fixture.turn_on();
    let mut camera = ScriptedDevice::camera("Z 6").without_part_reads();
    for (at, name) in names.iter().enumerate() {
        camera = camera.file(
            ScriptedFile::new(&on_device(name), picture.clone())
                .modified(ago(at as u64))
                .thumbnail(small_jpeg()),
        );
    }
    // The same picture on disk, for what the visible frame must equal.
    let card = fixture.dir.join("card");
    put(&card.join("DISK.JPG"), &picture);
    refresh(
        fixture.owner(),
        fixture.client,
        json!({"kind": "folder", "path": card}),
    );

    // The device is held at the first whole file it hands over, for a header.
    let gate = Arc::new(Gate::new());
    gate.shut();
    {
        let (gate, held) = (gate.clone(), AtomicBool::new(false));
        devices.before_each(move |_, request| {
            if matches!(request, ScriptedRequest::Download { .. })
                && !held.swap(true, Ordering::SeqCst)
            {
                gate.pass();
            }
        });
    }
    // The first `device.list` starts following the devices.
    assert_eq!(fixture.ok("device.list", json!({}))["devices"], json!([]));
    let id = devices.connect(camera);
    let device_id = volume(&id);
    gate.wait_reached(1, "the first header's file");
    // The rows are there from the listing alone. The oldest file's header is the last read.
    let oldest = names[names.len() - 1];
    let visible = wait_for("the listing's rows", || {
        fixture
            .records()
            .into_iter()
            .find(|(_, record)| record.name == oldest && record.path.device().is_some())
            .map(|(id, _)| id)
    });
    let answer = read(&fixture, visible, "grid", "visible");
    assert_eq!(answer["state"], "queued", "{answer}");
    assert_eq!(answer.get("fallback"), None, "{answer}");
    // The thumbnail waits behind the one file being handed over, with the other header worker's.
    let reads = fixture.owner().device_reads().expect("devices are on");
    let queue = wait_for("the device's queue", || reads.queues().pop()).1;
    wait_for("the thumbnail to wait for the device", || {
        (queue.waiting() == 2).then_some(())
    });
    gate.open();
    let job = finished(fixture.owner(), fixture.client, &answer["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    let entry = fixture.listed(&device_id);
    assert_eq!(entry["part_reads"], false, "{entry}");

    let requests: Vec<ScriptedRequest> = devices
        .requests()
        .into_iter()
        .map(|(_, request)| request)
        .collect();
    assert_eq!(requests[0], ScriptedRequest::List);
    assert!(
        matches!(&requests[1], ScriptedRequest::Download { path } if *path != on_device(oldest)),
        "{requests:?}"
    );
    // The visible cell's thumbnail is the first thing asked once the device is free, ahead of
    // the headers' files that were waiting before it, and before its own file is handed over.
    assert_eq!(
        requests[2],
        ScriptedRequest::Thumbnail {
            path: on_device(oldest)
        },
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| !matches!(request, ScriptedRequest::Read { .. })),
        "{requests:?}"
    );
    // Each file is handed over once: its header and its preview read the one spooled file.
    for name in names {
        assert_eq!(asked(&devices, name).2, 1, "{name}");
    }
    assert!(
        fixture
            .records()
            .iter()
            .all(|(_, record)| matches!(record.header, HeaderState::Ok(_))),
        "every header was read through the spool"
    );
    // The frame is the same file's from disk.
    let disk = file(&fixture, "DISK.JPG", false);
    let (expected, made) = (
        tier(&fixture, disk, "grid"),
        tier(&fixture, visible, "grid"),
    );
    assert_eq!(made.0, expected.0);
    assert!(made.1 == expected.1, "the grid tier's bytes");
    let (held, peak, fills) = reads.spool_usage();
    assert_eq!(fills, names.len() as u64);
    assert!(held <= SPOOL_BYTES && peak <= SPOOL_BYTES);
    assert_eq!(peak, (names.len() * picture.len()) as u64);
    assert!(queue.peak() <= DEVICE_QUEUE_CAPACITY);
}

/// The grid's first stage is the device's thumbnail, drawn before the file is read.
#[test]
fn device_previews_the_grids_first_stage_is_the_devices_thumbnail() {
    let devices = ScriptedDevices::new();
    let fixture = Fixture::new("previews-thumbnail", devices.port());
    fixture.turn_on();
    let picture = fs::read(paths::fixture("s0/orientation-1.jpg")).unwrap();
    let id = devices.connect(
        ScriptedDevice::camera("Z 6").file(
            ScriptedFile::new(&on_device("T_0001.JPG"), picture)
                .modified(ago(1))
                .thumbnail(small_jpeg()),
        ),
    );
    fixture.listed(&volume(&id));
    devices.clear_requests();
    let frame = file(&fixture, "T_0001.JPG", true);
    let gate = Arc::new(Gate::new());
    gate.shut();
    fixture.owner().hold_preview_stages(Some(gate.clone()));
    let answer = read(&fixture, frame, "grid", "visible");
    gate.wait_reached(1, "the thumbnail stage");
    // The stage is written and nothing of the file has been read.
    assert_eq!(
        devices.requests(),
        [(
            id.clone(),
            ScriptedRequest::Thumbnail {
                path: on_device("T_0001.JPG")
            }
        )]
    );
    let staged = read(&fixture, frame, "grid", "visible");
    assert_eq!(staged["state"], "queued", "{staged}");
    assert_eq!(staged["fallback"]["origin"], "exif-thumbnail", "{staged}");
    assert_eq!(
        (&staged["fallback"]["width"], &staged["fallback"]["height"]),
        (&json!(48), &json!(32)),
        "{staged}"
    );
    fixture.owner().hold_preview_stages(None);
    gate.open();
    let job = finished(fixture.owner(), fixture.client, &answer["job_id"]);
    assert_eq!(job["result"]["origin"], "embedded", "{job}");
}

/// A device that leaves mid-read fails the read that was waiting on it with
/// `source-unavailable`, and only that: a tier already cached is still served, the failure is
/// not remembered as the file's, and once the device is connected again the same read is made.
#[test]
fn device_previews_a_disconnect_mid_read_fails_only_the_reads_waiting_on_it() {
    let devices = ScriptedDevices::new();
    let fixture = Fixture::new("previews-disconnect", devices.port());
    fixture.turn_on();
    let camera = || {
        ScriptedDevice::camera("Z 6")
            .file(ScriptedFile::new(&on_device("L_0001.JPG"), long_jpeg(1)).modified(ago(1)))
            .file(ScriptedFile::new(&on_device("L_0002.JPG"), long_jpeg(2)).modified(ago(2)))
    };
    let id: DeviceId = devices.connect(camera());
    let device_id = volume(&id);
    fixture.listed(&device_id);
    let (leaves, stays) = (
        file(&fixture, "L_0001.JPG", true),
        file(&fixture, "L_0002.JPG", true),
    );
    // One frame is read while the device is there.
    let cached = tier(&fixture, stays, "loupe");

    // The device leaves in the second range of the other.
    devices.disconnect_at(&id, &on_device("L_0001.JPG"), MAX_READ as u64 + 10);
    let answer = read(&fixture, leaves, "loupe", "visible");
    let job = finished(fixture.owner(), fixture.client, &answer["job_id"]);
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["error"]["code"], "source-unavailable", "{job}");
    wait_for("the device to leave the list", || {
        (fixture.ok("device.list", json!({}))["devices"] == json!([])).then_some(())
    });

    // What was cached is still served, and the grid does not call the file unreadable.
    let still = read(&fixture, stays, "loupe", "visible");
    assert_eq!(still["state"], "ready", "{still}");
    assert!(fs::read(still["preview"]["path"].as_str().unwrap()).unwrap() == cached.1);
    assert_eq!(
        fixture.owner().preview_grid_states(vec![leaves]),
        [crate::catalog_types::PreviewState::Pending]
    );
    // Asked again while the device is away, the read is tried and fails the same way, at once.
    devices.clear_requests();
    let away = read(&fixture, leaves, "loupe", "visible");
    assert_eq!(away["state"], "queued", "{away}");
    let job = finished(fixture.owner(), fixture.client, &away["job_id"]);
    assert_eq!(job["error"]["code"], "source-unavailable", "{job}");
    assert_eq!(devices.requests(), [], "a device that is away is not asked");

    // Connected again, the same read is made.
    devices.connect(camera());
    fixture.listed(&device_id);
    let (made, bytes) = tier(&fixture, leaves, "loupe");
    assert_eq!(made["origin"], "embedded");
    assert!(!bytes.is_empty());
}
