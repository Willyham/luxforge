//! `device-probe`: open a connected camera or phone read-only through `luxforge-devices` and
//! report what it answers: when it was discovered, when it reported its first files and when its
//! listing was complete, with how it grew in between, its files' counts and bytes by
//! extension, part reads at several offsets and sizes, thumbnails and its capabilities. With
//! `--compare DIR` (the same card in a reader) it checks that sampled ranges read through the
//! device equal the same ranges of the files on disk. With `--transfers` it times one large file
//! read whole each way the platform offers, and what the copy itself adds, writing only under the
//! output and deleting it.
//!
//! The report names no file, serial number or device identifier: files are described by
//! extension and role ("largest RAW"), the device by its kind. Nothing is written to the device;
//! the port offers no such operation. With no device connected within the timeout the probe says
//! so and fails: a skipped check is not a pass.
use crate::*;
use luxforge_devices::{
    Device, DeviceError, DeviceEvent, DeviceFile, DeviceKind, DeviceLink, DevicePort, DeviceState,
    Devices, MAX_READ, Priority, Transfer, main_thread_delay, serve_main_thread,
};
use sha2::{Digest as _, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::File,
    io::{Read as _, Seek, SeekFrom, Write as _},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, sync_channel},
    },
    time::{Duration, Instant},
};

/// How long the probe waits for a device to connect unless told otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long it waits for a connected device's first files, and then for its complete listing: a full
/// card takes minutes.
const LISTING_TIMEOUT: Duration = Duration::from_secs(600);
const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
/// The read sizes tried at each offset.
const SIZES: [u64; 3] = [64 * KIB, MIB, MAX_READ];
/// How many thumbnails are timed.
const THUMBNAILS: usize = 8;
/// How many times each way of reading a whole file is timed, each round in a rotated order.
const ROUNDS: usize = 3;

fn ms(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 1e5).round() / 100.0
}

fn extension(file: &DeviceFile) -> String {
    file.name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_uppercase())
        .unwrap_or_else(|| "(none)".into())
}

fn kind(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Camera => "camera",
        DeviceKind::Phone => "phone",
    }
}

/// The files the probe reads from, each with a role that names it in the report.
fn samples(files: &[DeviceFile]) -> Vec<(String, &DeviceFile)> {
    let jpeg = |f: &&DeviceFile| matches!(extension(f).as_str(), "JPG" | "JPEG");
    let candidates = [
        (
            "largest RAW",
            files.iter().filter(|f| f.raw).max_by_key(|f| f.length),
        ),
        (
            "newest RAW",
            files.iter().filter(|f| f.raw).max_by_key(|f| f.modified),
        ),
        (
            "largest JPEG",
            files.iter().filter(jpeg).max_by_key(|f| f.length),
        ),
        (
            "smallest file",
            files
                .iter()
                .filter(|f| f.length > 0)
                .min_by_key(|f| f.length),
        ),
    ];
    let mut chosen: Vec<(String, &DeviceFile)> = Vec::new();
    for (role, file) in candidates {
        if let Some(file) = file
            && file.length > 0
            && !chosen.iter().any(|(_, c)| c.path() == file.path())
        {
            chosen.push((format!("{role} (.{})", extension(file)), file));
        }
    }
    chosen
}

/// The file on disk at the device file's place under `root`, or by its name alone.
fn on_disk(root: &Path, file: &DeviceFile) -> Option<PathBuf> {
    [root.join(file.path()), root.join(&file.name)]
        .into_iter()
        .find(|p| p.is_file())
}

fn disk_range(path: &Path, offset: u64, length: usize) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity(length);
    file.take(length as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn wait_for(
    events: &Receiver<DeviceEvent>,
    deadline: Instant,
    mut wanted: impl FnMut(&DeviceEvent) -> bool,
) -> Option<DeviceEvent> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(left) {
            Ok(event) if wanted(&event) => return Some(event),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

/// The probe's phases, by which the main thread's delays are reported.
const PHASES: [&str; 6] = [
    "waiting for the platform's catalogue",
    "listing",
    "part reads",
    "thumbnails",
    "whole-file transfers",
    "done",
];

/// Samples, from its own thread, how long a block waits on the main queue while the probe's
/// device requests pass through it. A sample that did not run within a second counts as one.
struct Heartbeat {
    phase: Arc<AtomicUsize>,
    samples: Arc<Mutex<Vec<(usize, f64)>>>,
}

impl Heartbeat {
    fn new() -> Self {
        Self {
            phase: Arc::new(AtomicUsize::new(0)),
            samples: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Sample until the last phase is entered.
    fn sample(&self) {
        loop {
            let now = self.phase.load(Ordering::Relaxed);
            if now + 1 >= PHASES.len() {
                return;
            }
            let limit = Duration::from_secs(1);
            let delay = main_thread_delay(limit).unwrap_or(limit);
            if let Ok(mut samples) = self.samples.lock() {
                samples.push((now, ms(delay)));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn enter(&self, phase: usize) {
        self.phase.store(phase, Ordering::Relaxed);
    }

    fn report(&self) -> Value {
        let samples = self.samples.lock().map(|s| s.clone()).unwrap_or_default();
        let rows: Vec<Value> = (0..PHASES.len() - 1)
            .filter_map(|phase| {
                let mut delays: Vec<f64> = samples
                    .iter()
                    .filter(|(at, _)| *at == phase)
                    .map(|(_, delay)| *delay)
                    .collect();
                if delays.is_empty() {
                    return None;
                }
                delays.sort_by(f64::total_cmp);
                let at = |q: f64| delays[((delays.len() - 1) as f64 * q).round() as usize];
                Some(json!({
                    "phase": PHASES[phase],
                    "samples": delays.len(),
                    "p50_ms": at(0.5),
                    "p99_ms": at(0.99),
                    "max_ms": at(1.0),
                }))
            })
            .collect();
        json!(rows)
    }
}

/// One digest of every file's place, length and dates, in path order: equal before and after a
/// journey when the listing did not change. It names no file.
fn listing_digest(files: &[DeviceFile]) -> String {
    let mut rows: Vec<String> = files
        .iter()
        .map(|f| {
            let ns = |t: Option<std::time::SystemTime>| {
                t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
            };
            format!(
                "{}\t{}\t{:?}\t{:?}",
                f.path(),
                f.length,
                ns(f.created),
                ns(f.modified)
            )
        })
        .collect();
    rows.sort();
    let mut hash = Sha256::new();
    for row in rows {
        hash.update(row.as_bytes());
        hash.update(b"\n");
    }
    format!("{:x}", hash.finalize())
}

struct Outcome {
    report: Value,
    failures: Vec<String>,
}

/// The USB link the device negotiated.
fn link_report(link: DeviceLink) -> Value {
    json!({
        "mbit_per_s": link.mbit_per_s,
        "bcd_usb": format!("0x{:04x}", link.usb_version),
        "host_superspeed": link.host_superspeed,
        "slow": link.slow(),
    })
}

fn mb_per_s(bytes: u64, elapsed: Duration) -> f64 {
    (bytes as f64 / 1e6 / elapsed.as_secs_f64().max(1e-9) * 10.0).round() / 10.0
}

/// One large RAW file read whole each way, [`ROUNDS`] times, and then copied as `device.sync`
/// copies it with each step timed. Everything written goes under `scratch`, which is deleted.
fn transfers_report(
    device: &Device,
    files: &[DeviceFile],
    scratch: &Path,
    failures: &mut Vec<String>,
) -> Value {
    let Some(file) = (files.iter().filter(|f| f.raw))
        .chain(files)
        .find(|f| f.length > 0)
        .and_then(|first| {
            files
                .iter()
                .filter(|f| f.raw == first.raw)
                .max_by_key(|f| f.length)
        })
    else {
        return json!({"error": "no file with bytes"});
    };
    if let Err(error) = fs::create_dir_all(scratch) {
        failures.push(format!("transfers: {error}"));
        return Value::Null;
    }
    let to = scratch.join("download");
    let ranges = |mib: u64, in_flight| {
        let name = match in_flight {
            1 => format!("{mib} MiB ranges, one at a time"),
            more => format!("{mib} MiB ranges, {more} at once"),
        };
        let chunk = mib * MIB;
        (name, Transfer::Ranges { chunk, in_flight })
    };
    let ways = [
        ranges(4, 1),
        ranges(8, 1),
        ranges(16, 1),
        ranges(32, 1),
        ranges(4, 2),
        ranges(4, 4),
        (
            "the platform's download".to_owned(),
            Transfer::Download { to: to.clone() },
        ),
    ];
    let mut times: Vec<Vec<f64>> = vec![Vec::new(); ways.len()];
    let mut errors: Vec<Option<String>> = vec![None; ways.len()];
    let mut digests = std::collections::BTreeSet::new();
    for round in 0..ROUNDS {
        for step in 0..ways.len() {
            let at = (round + step) % ways.len();
            let (name, transfer) = &ways[at];
            if errors[at].is_some() {
                continue;
            }
            let answer = device
                .time_transfer(&file.path(), transfer.clone(), Priority::Background)
                .and_then(|pending| pending.wait());
            let _ = fs::remove_file(&to);
            match answer {
                Ok(timed) if timed.bytes == file.length => {
                    times[at].push(mb_per_s(timed.bytes, timed.elapsed));
                    digests.insert(timed.sha256);
                }
                Ok(timed) => {
                    errors[at] = Some(format!("{} bytes of {}", timed.bytes, file.length));
                    failures.push(format!("transfers: {name} answered the wrong length"));
                }
                // A platform that refuses one of the ways is a finding, not a failure.
                Err(error) => errors[at] = Some(error.to_string()),
            }
        }
    }
    if digests.len() > 1 {
        failures.push("transfers: the ways of reading one file gave different bytes".into());
    }
    let rows: Vec<Value> = ways
        .iter()
        .zip(times.iter().zip(&errors))
        .map(|((name, _), (times, error))| {
            let mut sorted = times.clone();
            sorted.sort_by(f64::total_cmp);
            json!({
                "way": name,
                "mb_per_s": times,
                "median_mb_per_s": sorted.get(sorted.len() / 2),
                "error": error,
            })
        })
        .collect();
    let copy = match copy_steps(device, file, scratch) {
        Ok(copy) => copy,
        Err(error) => {
            failures.push(format!("transfers: the copy failed: {error}"));
            Value::Null
        }
    };
    if let Err(error) = fs::remove_dir_all(scratch) {
        failures.push(format!(
            "transfers: the scratch files were not deleted: {error}"
        ));
    }
    json!({
        "file": format!("largest .{}", extension(file)),
        "file_bytes": file.length,
        "rounds": ROUNDS,
        "bytes_agree": digests.len() == 1,
        "ways": rows,
        "copy": copy,
    })
}

/// One file copied as `device.sync` copies it, with each step's time: ranges read, hashed and
/// written in turn, the file flushed to disk, then read back and hashed.
fn copy_steps(device: &Device, file: &DeviceFile, scratch: &Path) -> Result<Value> {
    let path = scratch.join("copy");
    let mut out = File::create_new(&path)?;
    let [mut read, mut hashing, mut writing] = [Duration::ZERO; 3];
    let mut hash = Sha256::new();
    let started = Instant::now();
    let mut at = 0;
    while at < file.length {
        let begun = Instant::now();
        let bytes = device
            .read(&file.path(), at, MAX_READ, Priority::Background)
            .and_then(|pending| pending.wait())?;
        read += begun.elapsed();
        let begun = Instant::now();
        hash.update(&bytes);
        hashing += begun.elapsed();
        let begun = Instant::now();
        out.write_all(&bytes)?;
        writing += begun.elapsed();
        at += bytes.len() as u64;
    }
    let begun = Instant::now();
    out.sync_all()?;
    drop(out);
    let flush = begun.elapsed();
    let begun = Instant::now();
    let mut back = Sha256::new();
    let mut source = File::open(&path)?;
    let mut buffer = vec![0; MIB as usize];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        back.update(&buffer[..count]);
    }
    let verify = begun.elapsed();
    let whole = started.elapsed();
    ensure(
        back.finalize() == hash.finalize(),
        "the copy differs from what the device sent",
    )?;
    Ok(json!({
        "read_ms": ms(read),
        "hash_ms": ms(hashing),
        "write_ms": ms(writing),
        "flush_ms": ms(flush),
        "verify_ms": ms(verify),
        "total_ms": ms(whole),
        "mb_per_s": mb_per_s(file.length, whole),
        "overhead_percent":
            ((whole - read).as_secs_f64() / whole.as_secs_f64() * 1000.0).round() / 10.0,
    }))
}

fn probe(timeout: Duration, compare: Option<&Path>, scratch: Option<&Path>) -> Outcome {
    let heartbeat = Heartbeat::new();
    std::thread::scope(|scope| {
        scope.spawn(|| heartbeat.sample());
        let outcome = probe_device(timeout, compare, scratch, &heartbeat);
        heartbeat.enter(PHASES.len() - 1);
        outcome
    })
}

fn probe_device(
    timeout: Duration,
    compare: Option<&Path>,
    scratch: Option<&Path>,
    heartbeat: &Heartbeat,
) -> Outcome {
    let mut failures = Vec::new();
    let (sender, events) = sync_channel(64);
    let started = Instant::now();
    let port = Devices::start(sender);
    let mut report = json!({
        "tool": "device-probe",
        "platform": std::env::consts::OS,
        "supported": port.supported(),
        "connect_timeout_s": timeout.as_secs_f64(),
    });
    if !port.supported() {
        failures.push("connected devices are not supported on this platform".into());
        report["status"] = json!("unsupported");
        return Outcome { report, failures };
    }
    let Some(DeviceEvent::Connected(status)) = wait_for(&events, started + timeout, |e| {
        matches!(e, DeviceEvent::Connected(_))
    }) else {
        failures.push(format!(
            "no camera or phone connected within {} s",
            timeout.as_secs()
        ));
        report["status"] = json!("no-device");
        return Outcome { report, failures };
    };
    let id = status.info.id;
    let discovered = started.elapsed();
    report["device"] = json!({ "kind": kind(status.info.kind) });
    report["discovery_ms"] = json!(ms(discovered));
    let others = port.devices().len().saturating_sub(1);
    if others > 0 {
        report["other_devices_ignored"] = json!(others);
    }

    let ready = wait_for(&events, Instant::now() + LISTING_TIMEOUT, |e| {
        matches!(e, DeviceEvent::Ready { id: ready, .. } if *ready == id)
            || matches!(e, DeviceEvent::Disconnected(gone) if *gone == id)
    });
    let state = port
        .devices()
        .into_iter()
        .find(|s| s.info.id == id)
        .map(|s| s.state);
    if !matches!(ready, Some(DeviceEvent::Ready { .. })) {
        let reason = match state {
            Some(DeviceState::Locked) => "the device is locked: unlock it and trust this computer",
            None => "the device disconnected before its listing completed",
            _ => "the device reported none of its files",
        };
        failures.push(reason.into());
        report["status"] = json!(if state == Some(DeviceState::Locked) {
            "locked"
        } else {
            "not-ready"
        });
        return Outcome { report, failures };
    }
    // Ready means browsable: the first files are reported, and the listing may still grow.
    report["first_items_after_connect_ms"] = json!(ms(started.elapsed() - discovered));
    let Some(device) = port.device(id) else {
        failures.push("the device disconnected".into());
        return Outcome { report, failures };
    };
    // Looked up before the first files are waited for, so it is known by now if it ever is.
    report["link"] = port
        .devices()
        .iter()
        .find(|s| s.info.id == id)
        .and_then(|s| s.link)
        .map_or(Value::Null, link_report);
    let first = device.progress().unwrap_or_default();
    report["first_items"] = json!(first.files);
    // A read while the card is still being read is what browsing it then costs.
    if !first.complete {
        report["read_while_listing"] = read_while_listing(&device);
    }
    let mut growth = Vec::new();
    let mut complete = device.progress().is_ok_and(|now| now.complete);
    let deadline = Instant::now() + LISTING_TIMEOUT;
    while !complete {
        let event = wait_for(&events, deadline, |e| {
            matches!(e, DeviceEvent::Listing { id: grown, .. } if *grown == id)
                || matches!(e, DeviceEvent::Disconnected(gone) | DeviceEvent::Locked(gone)
                    if *gone == id)
        });
        let Some(DeviceEvent::Listing {
            files,
            complete: done,
            ..
        }) = event
        else {
            break;
        };
        growth.push(json!({"ms": ms(started.elapsed() - discovered), "files": files}));
        complete = done;
    }
    let events_sent = growth.len();
    // At most about forty points, the last among them.
    let every = events_sent.div_ceil(40).max(1);
    let kept: Vec<Value> = growth.into_iter().rev().step_by(every).collect();
    report["growth"] = json!(kept.into_iter().rev().collect::<Vec<_>>());
    report["growth_events"] = json!(events_sent);
    if !complete {
        failures.push("the device's listing did not complete".into());
        report["status"] = json!("listing-incomplete");
        return Outcome { report, failures };
    }
    report["complete_after_connect_ms"] = json!(ms(started.elapsed() - discovered));

    heartbeat.enter(1);
    let listing_started = Instant::now();
    let files = match device.list(Priority::Urgent).and_then(|p| p.wait()) {
        Ok(listing) => listing.files,
        Err(error) => {
            failures.push(format!("listing failed: {error}"));
            return Outcome { report, failures };
        }
    };
    report["listing_ms"] = json!(ms(listing_started.elapsed()));
    let part_reads = port
        .devices()
        .iter()
        .find(|s| s.info.id == id)
        .and_then(|s| s.part_reads);
    report["capabilities"] = json!({ "part_reads": part_reads });

    let mut by_extension: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for file in &files {
        let entry = by_extension.entry(extension(file)).or_default();
        entry.0 += 1;
        entry.1 += file.length;
    }
    let folders: std::collections::BTreeSet<&str> =
        files.iter().map(|f| f.folder.as_str()).collect();
    report["files"] = json!({
        "count": files.len(),
        "bytes": files.iter().map(|f| f.length).sum::<u64>(),
        "raw": files.iter().filter(|f| f.raw).count(),
        "jpeg_paired_with_raw": files.iter().filter(|f| f.raw_pair.is_some()).count(),
        "with_pixel_size": files.iter().filter(|f| f.width.is_some()).count(),
        "with_orientation": files.iter().filter(|f| f.orientation.is_some()).count(),
        "with_dates": files.iter().filter(|f| f.created.is_some()).count(),
        "folders": folders.len(),
        "listing_sha256": listing_digest(&files),
        "by_extension": by_extension
            .iter()
            .map(|(ext, (count, bytes))| json!({"extension": ext, "count": count, "bytes": bytes}))
            .collect::<Vec<_>>(),
    });

    heartbeat.enter(2);
    let (reads, compared) = part_reads_report(&device, &files, compare, &mut failures);
    report["part_reads"] = json!(reads);
    if let Some(compared) = compared {
        report["compare"] = compared;
    }
    heartbeat.enter(3);
    report["thumbnails"] = thumbnails_report(&device, &files, &mut failures);
    if let Some(scratch) = scratch {
        heartbeat.enter(4);
        report["transfers"] = transfers_report(&device, &files, scratch, &mut failures);
    }
    report["main_thread_delay"] = heartbeat.report();
    report["status"] = json!(if failures.is_empty() {
        "passed"
    } else {
        "failed"
    });
    report["total_ms"] = json!(ms(started.elapsed()));
    Outcome { report, failures }
}

/// How long the first 64 KiB of a file and a thumbnail take while the device is still reporting its
/// files, or why they were not answered.
fn read_while_listing(device: &Device) -> Value {
    let listing = match device.list(Priority::Urgent).and_then(|p| p.wait()) {
        Ok(listing) => listing,
        Err(error) => return json!({"error": error.to_string()}),
    };
    let Some(file) = listing.files.iter().find(|file| file.length > 0) else {
        return json!({"error": "no file with bytes reported yet"});
    };
    let timed = |answer: std::result::Result<Vec<u8>, DeviceError>, begun: Instant| {
        json!({
            "ms": ms(begun.elapsed()),
            "bytes": answer.as_ref().map_or(0, Vec::len),
            "error": answer.err().map(|error| error.to_string()),
        })
    };
    let begun = Instant::now();
    let read = device
        .read(&file.path(), 0, 64 * KIB, Priority::Urgent)
        .and_then(|p| p.wait());
    let read = timed(read, begun);
    let begun = Instant::now();
    let thumbnail = device
        .thumbnail(&file.path(), Priority::Urgent)
        .and_then(|p| p.wait());
    json!({
        "listing_complete": listing.complete,
        "still_growing_after": device.progress().is_ok_and(|now| !now.complete),
        "read_64_kib": read,
        "thumbnail": timed(thumbnail, begun),
    })
}

fn part_reads_report(
    device: &Device,
    files: &[DeviceFile],
    compare: Option<&Path>,
    failures: &mut Vec<String>,
) -> (Vec<Value>, Option<Value>) {
    let mut reads = Vec::new();
    let (mut matched, mut mismatched, mut missing) = (0, 0, 0);
    for (role, file) in samples(files) {
        let disk = compare.and_then(|root| on_disk(root, file));
        if compare.is_some() && disk.is_none() {
            missing += 1;
        }
        let last = file.length.saturating_sub(MIB);
        for (place, offset) in [
            ("start", 0),
            ("middle", file.length / 2),
            ("last MiB", last),
        ] {
            for size in SIZES {
                let begun = Instant::now();
                let answer = device
                    .read(&file.path(), offset, size, Priority::Urgent)
                    .and_then(|p| p.wait());
                let elapsed = begun.elapsed();
                let mut row = json!({
                    "file": role,
                    "file_bytes": file.length,
                    "at": place,
                    "offset": offset,
                    "requested": size,
                    "ms": ms(elapsed),
                });
                match answer {
                    Ok(bytes) => {
                        row["bytes"] = json!(bytes.len());
                        if !elapsed.is_zero() {
                            row["mb_per_s"] = json!(
                                (bytes.len() as f64 / 1e6 / elapsed.as_secs_f64() * 10.0).round()
                                    / 10.0
                            );
                        }
                        if let Some(disk) = &disk {
                            match disk_range(disk, offset, bytes.len()) {
                                Ok(expected) if expected == bytes => {
                                    matched += 1;
                                    row["equals_disk"] = json!(true);
                                }
                                Ok(_) => {
                                    mismatched += 1;
                                    row["equals_disk"] = json!(false);
                                    failures.push(format!(
                                        "{role} at {place}, {size} bytes: the device's bytes differ from the disk's"
                                    ));
                                }
                                Err(error) => failures
                                    .push(format!("reading the card's copy failed: {error}")),
                            }
                        }
                    }
                    Err(DeviceError::NoPartReads) => {
                        row["error"] = json!("no-part-reads");
                    }
                    Err(error) => {
                        row["error"] = json!(error.to_string());
                        failures.push(format!("{role} at {place}, {size} bytes: {error}"));
                    }
                }
                reads.push(row);
            }
        }
    }
    let compared = compare.map(|_| {
        if matched == 0 {
            failures.push("--compare: no range could be compared with a file on disk".into());
        }
        json!({ "ranges_equal": matched, "ranges_differ": mismatched, "files_not_found_on_disk": missing })
    });
    (reads, compared)
}

fn thumbnails_report(device: &Device, files: &[DeviceFile], failures: &mut Vec<String>) -> Value {
    let mut timed = Vec::new();
    let mut errors = Vec::new();
    let step = (files.len() / THUMBNAILS).max(1);
    for file in files.iter().step_by(step).take(THUMBNAILS) {
        let begun = Instant::now();
        match device
            .thumbnail(&file.path(), Priority::Urgent)
            .and_then(|p| p.wait())
        {
            Ok(bytes) => timed.push(json!({
                "extension": extension(file),
                "bytes": bytes.len(),
                "ms": ms(begun.elapsed()),
            })),
            // The error names no file: a code, or the port's own refusal.
            Err(error) => errors.push(json!({
                "extension": extension(file),
                "error": error.to_string(),
                "ms": ms(begun.elapsed()),
            })),
        }
    }
    if timed.is_empty() && !files.is_empty() {
        failures.push("no thumbnail could be read".into());
    }
    json!({ "read": timed, "failed": errors.len(), "errors": errors })
}

fn markdown(report: &Value, failures: &[String]) -> String {
    let mut md = String::from("# Device probe\n\n");
    let field = |key: &str| {
        report
            .get(key)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into())
    };
    for (label, key) in [
        ("Status", "status"),
        ("Platform", "platform"),
        ("Discovery (ms)", "discovery_ms"),
        ("Ready after connecting (ms)", "ready_after_connect_ms"),
        ("Listing (ms)", "listing_ms"),
    ] {
        let _ = writeln!(md, "- {label}: {}", field(key));
    }
    if let Some(device) = report.get("device") {
        let _ = writeln!(md, "- Device: {}", device["kind"]);
    }
    if let Some(link) = report.get("link").filter(|link| !link.is_null()) {
        let _ = writeln!(
            md,
            "- USB link: {} Mbit/s, bcdUSB {}, faster port on this computer: {}, slow: {}",
            link["mbit_per_s"],
            link["bcd_usb"].as_str().unwrap_or("?"),
            link["host_superspeed"],
            link["slow"]
        );
    }
    if let Some(caps) = report.get("capabilities") {
        let _ = writeln!(md, "- Part reads: {}", caps["part_reads"]);
    }
    if let Some(files) = report.get("files") {
        let _ = writeln!(
            md,
            "\n## Files\n\n{} files, {} bytes, {} RAW, {} JPEGs paired with a RAW, in {} folders.\n\n| Extension | Count | Bytes |\n| --- | ---: | ---: |",
            files["count"],
            files["bytes"],
            files["raw"],
            files["jpeg_paired_with_raw"],
            files["folders"]
        );
        for row in files["by_extension"].as_array().into_iter().flatten() {
            let _ = writeln!(
                md,
                "| {} | {} | {} |",
                row["extension"].as_str().unwrap_or("?"),
                row["count"],
                row["bytes"]
            );
        }
    }
    if let Some(reads) = report.get("part_reads").and_then(Value::as_array) {
        let _ = writeln!(
            md,
            "\n## Part reads\n\n| File | At | Requested | Bytes | ms | MB/s | Equals disk |\n| --- | --- | ---: | ---: | ---: | ---: | --- |"
        );
        for row in reads {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} | {} | {} |",
                row["file"].as_str().unwrap_or("?"),
                row["at"].as_str().unwrap_or("?"),
                row["requested"],
                row.get("bytes")
                    .map_or_else(|| row["error"].to_string(), Value::to_string),
                row["ms"],
                row.get("mb_per_s").map_or("-".into(), Value::to_string),
                row.get("equals_disk").map_or("-".into(), Value::to_string),
            );
        }
    }
    if let Some(compare) = report.get("compare") {
        let _ = writeln!(md, "\n## Compared with the card\n\n{compare}");
    }
    if let Some(thumbnails) = report.get("thumbnails") {
        let _ = writeln!(
            md,
            "\n## Thumbnails\n\n| Extension | Bytes | ms |\n| --- | ---: | ---: |"
        );
        for row in thumbnails["read"].as_array().into_iter().flatten() {
            let _ = writeln!(
                md,
                "| {} | {} | {} |",
                row["extension"].as_str().unwrap_or("?"),
                row["bytes"],
                row["ms"]
            );
        }
        let _ = writeln!(md, "\nFailed: {}", thumbnails["failed"]);
    }
    if let Some(transfers) = report.get("transfers") {
        let _ = writeln!(
            md,
            "\n## Whole-file transfers\n\n{}, {} bytes, {} rounds.\n\n| Way | Median MB/s | Each MB/s | Refused |\n| --- | ---: | --- | --- |",
            transfers["file"].as_str().unwrap_or("?"),
            transfers["file_bytes"],
            transfers["rounds"]
        );
        for row in transfers["ways"].as_array().into_iter().flatten() {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} |",
                row["way"].as_str().unwrap_or("?"),
                row["median_mb_per_s"],
                row["mb_per_s"],
                row["error"].as_str().unwrap_or("-")
            );
        }
        let _ = writeln!(md, "\nThe copy, step by step: {}", transfers["copy"]);
    }
    if let Some(rows) = report["main_thread_delay"].as_array() {
        let _ = writeln!(
            md,
            "\n## Main-thread delay\n\nHow long a block sent to the main queue waited, sampled beside the probe's requests.\n\n| Phase | Samples | p50 ms | p99 ms | Max ms |\n| --- | ---: | ---: | ---: | ---: |"
        );
        for row in rows {
            let _ = writeln!(
                md,
                "| {} | {} | {} | {} | {} |",
                row["phase"].as_str().unwrap_or("?"),
                row["samples"],
                row["p50_ms"],
                row["p99_ms"],
                row["max_ms"]
            );
        }
    }
    if !failures.is_empty() {
        let _ = writeln!(md, "\n## Failures\n");
        for failure in failures {
            let _ = writeln!(md, "- {failure}");
        }
    }
    md
}

/// `cargo xtask device-probe --output NEW_DIR [--compare DIR] [--timeout SECONDS] [--transfers]`.
pub fn run(out: &Path, compare: Option<&Path>, timeout: Duration, transfers: bool) -> Result {
    ensure(!out.exists(), format!("{} already exists", out.display()))?;
    if let Some(compare) = compare {
        ensure(
            compare.is_dir(),
            format!("--compare {} is not a folder", compare.display()),
        )?;
    }
    let Outcome {
        mut report,
        failures,
    } = {
        let scratch = transfers.then(|| out.join("scratch"));
        serve_main_thread(|| probe(timeout, compare, scratch.as_deref()))
    };
    report["failures"] = json!(failures);
    fs::create_dir_all(out)?;
    write_json(&out.join("report.json"), &report)?;
    fs::write(out.join("report.md"), markdown(&report, &failures))?;
    println!("device-probe: {} ({})", report["status"], out.display());
    ensure(
        failures.is_empty(),
        format!("device-probe: {}", failures.join("; ")),
    )
}
