//! `device-probe`: a read-only look at a connected camera or phone through `luxforge-devices`,
//! the port Select reads devices through (`docs/design/connected-cameras.md`). It waits for a
//! device, lists it, reads ranges of its largest files and a few thumbnails, and writes what it
//! found and how long each step took to `report.json`. The only requests it makes are the
//! port's: a listing, ranged reads and thumbnails. It writes nothing to the device.
//!
//! The report names no file and carries no device name, serial number or identifier: a file is
//! its extension and length, and each range read is its offset, length and SHA-256. That is
//! enough for `--compare`, which reads the same ranges from the same card in a reader and fails
//! unless every one is byte-identical.
//!
//! Without a device, with only a locked one, or where the platform has no backend, it writes a
//! report that says so and fails: a probe that read nothing is never a pass.
use crate::*;
use luxforge_devices::{Device, DeviceFile, DeviceInfo, DeviceKind, DevicePort, MAX_READ};
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    sync::mpsc::sync_channel,
    time::{Duration, Instant},
};

/// How long the probe waits for the platform to report a device before it says none is
/// connected.
pub const DISCOVERY: Duration = Duration::from_secs(20);
/// How many files' thumbnails are read.
const THUMBNAILS: usize = 8;
/// How many of the largest files, one per kind, have ranges read.
const READ_FILES: usize = 2;

fn milliseconds(since: Instant) -> f64 {
    (since.elapsed().as_secs_f64() * 1e6).round() / 1e3
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// A file's kind: its extension in upper case, which names nothing about the photograph.
fn kind(file: &DeviceFile) -> String {
    match file.name().rsplit_once('.') {
        Some((_, extension)) if !extension.is_empty() => extension.to_ascii_uppercase(),
        _ => "(none)".into(),
    }
}

/// The devices the platform reports within `wait`, with how long the first took to appear.
fn discover(port: &dyn DevicePort, wait: Duration) -> (Vec<DeviceInfo>, f64) {
    let started = Instant::now();
    let (sender, events) = sync_channel(16);
    port.subscribe(sender);
    loop {
        let devices = port.devices();
        let rest = wait.saturating_sub(started.elapsed());
        if !devices.is_empty() || rest.is_zero() {
            return (devices, milliseconds(started));
        }
        // Each event is a hint to look again; so is the wait running out.
        let _ = events.recv_timeout(rest);
    }
}

/// The ranges read of a file: the start, middle and end at 64 KiB, and the start again at 1 MiB
/// and at the port's largest read, each kept within the file.
fn ranges(length: u64) -> Vec<(u64, usize)> {
    let small = 64 * 1024;
    let mut ranges = vec![
        (0, small),
        (length / 2, small),
        (length.saturating_sub(small as u64), small),
        (0, 1024 * 1024),
        (length.saturating_sub(1024 * 1024), 1024 * 1024),
        (0, MAX_READ),
    ];
    for (offset, size) in &mut ranges {
        *size = usize::try_from(length - *offset).map_or(*size, |rest| rest.min(*size));
    }
    ranges.retain(|(_, size)| *size > 0);
    ranges.dedup();
    ranges
}

fn read_ranges(device: &Device, files: &[&DeviceFile]) -> Vec<Value> {
    let mut reads = Vec::new();
    for file in files {
        for (offset, length) in ranges(file.length) {
            let started = Instant::now();
            let answer = device.read(&file.path, offset, length).wait();
            let elapsed = milliseconds(started);
            let mut read = json!({
                "file": {"kind": kind(file), "length": file.length},
                "offset": offset,
                "length": length,
                "ms": elapsed,
            });
            match answer {
                Ok(bytes) => {
                    read["returned"] = json!(bytes.len());
                    read["sha256"] = json!(sha256(&bytes));
                }
                Err(error) => read["error"] = json!(error.to_string()),
            }
            reads.push(read);
        }
    }
    reads
}

/// Probe the first unlocked device `port` reports within `wait`, and answer the report and
/// whether the probe read what it came for.
pub fn probe(port: &dyn DevicePort, wait: Duration) -> (Value, bool) {
    let mut report = json!({
        "format": 1,
        "probe": "device-probe",
        "platform": {"os": std::env::consts::OS, "arch": std::env::consts::ARCH},
        "supported": port.supported(),
    });
    if !port.supported() {
        report["status"] = json!("unsupported");
        return (report, false);
    }
    let (devices, discovery) = discover(port, wait);
    report["discovery_ms"] = json!(discovery);
    report["devices"] = json!(devices.len());
    report["locked_devices"] = json!(devices.iter().filter(|device| device.locked).count());
    let Some(info) = devices.iter().find(|device| !device.locked) else {
        report["status"] = json!(if devices.is_empty() {
            "no-device"
        } else {
            "locked"
        });
        return (report, false);
    };
    report["device"] = json!({
        "kind": match info.kind {
            DeviceKind::Camera => "camera",
            DeviceKind::Phone => "phone",
        },
    });
    let device = port.open(&info.id);
    let started = Instant::now();
    let listing = match device.list().wait() {
        Ok(listing) => listing,
        Err(error) => {
            report["status"] = json!("listing-failed");
            report["error"] = json!(error.to_string());
            return (report, false);
        }
    };
    report["listing_ms"] = json!(milliseconds(started));
    report["capabilities"] = json!({"part_reads": listing.part_reads});

    let mut kinds: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for file in &listing.files {
        let entry = kinds.entry(kind(file)).or_default();
        entry.0 += 1;
        entry.1 += file.length;
    }
    report["files"] = json!({
        "count": listing.files.len(),
        "bytes": listing.files.iter().map(|file| file.length).sum::<u64>(),
        "raw": listing.files.iter().filter(|file| file.raw).count(),
        "paired_with_raw": listing.files.iter().filter(|file| file.paired_raw.is_some()).count(),
        "with_dates": listing.files.iter().filter(|file| file.modified.is_some()).count(),
        "with_pixel_size": listing.files.iter().filter(|file| file.pixel_size.is_some()).count(),
        "with_orientation": listing.files.iter().filter(|file| file.orientation.is_some()).count(),
        "by_kind": kinds
            .iter()
            .map(|(kind, (count, bytes))| (kind.clone(), json!({"count": count, "bytes": bytes})))
            .collect::<serde_json::Map<_, _>>(),
    });

    // The largest file of each of the kinds that hold the most bytes: a RAW and a JPEG, on a
    // camera that writes both.
    let mut largest: BTreeMap<String, &DeviceFile> = BTreeMap::new();
    for file in &listing.files {
        let held = largest.entry(kind(file)).or_insert(file);
        if file.length > held.length {
            *held = file;
        }
    }
    let mut read_files: Vec<&DeviceFile> = largest.into_values().collect();
    read_files.sort_by_key(|file| std::cmp::Reverse(kinds[&kind(file)].1));
    read_files.truncate(READ_FILES);
    let reads = if listing.part_reads {
        read_ranges(&device, &read_files)
    } else {
        Vec::new()
    };
    let read_failed = reads.iter().any(|read| read.get("error").is_some());
    report["part_reads"] = json!(reads);

    let mut thumbnails = Vec::new();
    for file in listing.files.iter().take(THUMBNAILS) {
        let started = Instant::now();
        let answer = device.thumbnail(&file.path).wait();
        let mut thumbnail = json!({"kind": kind(file), "ms": milliseconds(started)});
        match answer {
            Ok(bytes) => thumbnail["bytes"] = json!(bytes.len()),
            Err(error) => thumbnail["error"] = json!(error.to_string()),
        }
        thumbnails.push(thumbnail);
    }
    report["thumbnails"] = json!(thumbnails);

    let read = !listing.files.is_empty() && !read_failed;
    report["status"] = json!(if listing.files.is_empty() {
        "empty-device"
    } else if read_failed {
        "read-failed"
    } else {
        "probed"
    });
    (report, read)
}

fn new_output(out: &Path) -> Result {
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    // create_dir, not create_dir_all: an existing evidence directory is never reused.
    fs::create_dir(out)?;
    Ok(())
}

/// Probe this host's connected device and write `report.json` in the new directory `out`.
pub fn run(out: &Path) -> Result {
    new_output(out)?;
    let (report, read) = luxforge_devices::with_main_loop(|| {
        probe(luxforge_devices::platform().as_ref(), DISCOVERY)
    });
    write_json(&out.join("report.json"), &report)?;
    let status = report["status"].as_str().unwrap_or("failed");
    println!("device-probe: {status}; report in {}", out.display());
    ensure(
        read,
        match status {
            "unsupported" => "connected devices are not supported on this platform".to_owned(),
            "no-device" => "no camera or phone is connected".to_owned(),
            "locked" => "the connected device is locked: unlock it and trust this computer".into(),
            other => format!("the probe did not complete: {other}"),
        },
    )
}

/// Every file under `folder`, with its length.
fn card_files(folder: &Path, found: &mut Vec<(PathBuf, u64)>) -> Result {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            card_files(&entry.path(), found)?;
        } else if kind.is_file() {
            found.push((entry.path(), entry.metadata()?.len()));
        }
    }
    Ok(())
}

fn range_of(path: &Path, offset: u64, length: usize) -> Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; length];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Compare the ranges a probe's report recorded with the same ranges of the files under
/// `card`, the device's card in a reader. A recorded file is one on the card with its extension
/// and length; the range matches when any such file has the recorded SHA-256 there.
pub fn compare(report: &Value, card: &Path) -> Result<(Value, bool)> {
    let reads = report["part_reads"]
        .as_array()
        .filter(|reads| !reads.is_empty())
        .ok_or("the report records no part reads to compare")?;
    let mut files = Vec::new();
    card_files(card, &mut files)?;
    let mut compared = Vec::new();
    for read in reads {
        let (Some(kind), Some(file_length), Some(offset), Some(length), Some(recorded)) = (
            read["file"]["kind"].as_str(),
            read["file"]["length"].as_u64(),
            read["offset"].as_u64(),
            read["returned"]
                .as_u64()
                .and_then(|length| usize::try_from(length).ok()),
            read["sha256"].as_str(),
        ) else {
            return Err("the report holds a part read without its file, range or SHA-256".into());
        };
        let candidates: Vec<&PathBuf> = files
            .iter()
            .filter(|(path, length)| {
                *length == file_length
                    && path.extension().is_some_and(|extension| {
                        extension.to_string_lossy().eq_ignore_ascii_case(kind)
                    })
            })
            .map(|(path, _)| path)
            .collect();
        let mut equal = false;
        for candidate in &candidates {
            if sha256(&range_of(candidate, offset, length)?) == recorded {
                equal = true;
                break;
            }
        }
        compared.push(json!({
            "file": read["file"],
            "offset": offset,
            "length": length,
            "candidates": candidates.len(),
            "equal": equal,
        }));
    }
    let equal = compared.iter().all(|range| range["equal"] == true);
    Ok((
        json!({
            "format": 1,
            "probe": "device-probe --compare",
            "ranges": compared.len(),
            "equal": equal,
            "compared": compared,
        }),
        equal,
    ))
}

/// Compare an earlier `report.json` with the card under `card`, and write `comparison.json` in
/// the new directory `out`.
pub fn run_compare(report: &Path, card: &Path, out: &Path) -> Result {
    let (comparison, equal) = compare(&read_json(report)?, card)?;
    new_output(out)?;
    write_json(&out.join("comparison.json"), &comparison)?;
    println!(
        "device-probe: {} ranges compared; comparison in {}",
        comparison["ranges"],
        out.display()
    );
    ensure(
        equal,
        "a range read from the device differs from the card's, or its file was not found",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_devices::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest};

    const RAF: &str = "DCIM/100_FUJI/DSCF0001.RAF";
    const JPG: &str = "DCIM/100_FUJI/DSCF0001.JPG";

    fn bytes(length: usize, seed: u8) -> Vec<u8> {
        (0..length)
            .map(|index| (index % 249) as u8 ^ seed)
            .collect()
    }

    fn camera() -> ScriptedDevice {
        ScriptedDevice::camera("Anna's X100VI")
            .id("serial-0123456789")
            .file(ScriptedFile::new(RAF, bytes(300_000, 1)).raw())
            .file(
                ScriptedFile::new(JPG, bytes(90_000, 2))
                    .paired_raw(RAF)
                    .thumbnail(vec![9; 700]),
            )
            .file(ScriptedFile::new(
                "DCIM/100_FUJI/DSCF0002.JPG",
                bytes(50_000, 3),
            ))
    }

    #[test]
    fn a_probe_reports_the_device_without_naming_it_or_its_files() {
        let devices = ScriptedDevices::new();
        devices.connect(camera());
        let (report, read) = probe(devices.port().as_ref(), Duration::ZERO);
        assert!(read, "{report:#}");
        assert_eq!(report["status"], "probed");
        assert_eq!(report["device"], json!({"kind": "camera"}));
        assert_eq!(report["capabilities"], json!({"part_reads": true}));
        assert_eq!(report["files"]["count"], 3);
        assert_eq!(report["files"]["bytes"], 440_000);
        assert_eq!(report["files"]["raw"], 1);
        assert_eq!(report["files"]["paired_with_raw"], 1);
        assert_eq!(
            report["files"]["by_kind"],
            json!({
                "JPG": {"count": 2, "bytes": 140_000},
                "RAF": {"count": 1, "bytes": 300_000},
            })
        );
        // The largest RAF and the largest JPEG, each read at its start, middle and end.
        let reads = report["part_reads"].as_array().unwrap();
        assert_eq!(reads.len(), 8, "{reads:#?}");
        assert_eq!(reads[0]["file"], json!({"kind": "RAF", "length": 300_000}));
        assert_eq!(reads[0]["sha256"], sha256(&bytes(300_000, 1)[..65_536]));
        assert_eq!(reads[2]["offset"], 300_000 - 65_536);
        assert!(reads.iter().all(|read| read.get("error").is_none()));
        let thumbnails = report["thumbnails"].as_array().unwrap();
        assert_eq!(thumbnails.len(), 3);
        assert_eq!(thumbnails[1]["bytes"], 700);
        assert!(
            thumbnails[0]["error"].is_string(),
            "the RAF has no thumbnail"
        );

        let text = report.to_string();
        for private in [
            "DSCF",
            "100_FUJI",
            "DCIM",
            "Anna",
            "X100VI",
            "serial",
            "0123456789",
        ] {
            assert!(
                !text.contains(private),
                "the report holds {private}: {text}"
            );
        }
        // Only a listing, reads and thumbnails reached the device.
        assert!(
            devices
                .requests()
                .iter()
                .all(|(_, request)| !matches!(request, ScriptedRequest::Download { .. }))
        );
    }

    #[test]
    fn a_probe_with_nothing_to_read_fails_and_says_why() {
        let devices = ScriptedDevices::new();
        let (report, read) = probe(devices.port().as_ref(), Duration::ZERO);
        assert!(!read);
        assert_eq!(report["status"], "no-device");

        devices.connect(camera().locked());
        let (report, read) = probe(devices.port().as_ref(), Duration::ZERO);
        assert!(!read);
        assert_eq!(report["status"], "locked");
        assert_eq!(report["locked_devices"], 1);

        let (report, read) = probe(ScriptedDevices::unsupported().as_ref(), Duration::ZERO);
        assert!(!read);
        assert_eq!(report["status"], "unsupported");
        assert_eq!(report["supported"], false);
    }

    #[test]
    fn a_probe_of_a_device_without_part_reads_records_the_capability() {
        let devices = ScriptedDevices::new();
        devices.connect(camera().without_part_reads());
        let (report, read) = probe(devices.port().as_ref(), Duration::ZERO);
        assert!(read);
        assert_eq!(report["capabilities"], json!({"part_reads": false}));
        assert_eq!(report["part_reads"], json!([]));
    }

    #[test]
    fn a_comparison_passes_only_when_the_card_holds_the_same_bytes() {
        let devices = ScriptedDevices::new();
        devices.connect(camera());
        let (report, _) = probe(devices.port().as_ref(), Duration::ZERO);
        let card = tempfile::tempdir().unwrap();
        let folder = card.path().join("DCIM/100_FUJI");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("DSCF0001.RAF"), bytes(300_000, 1)).unwrap();
        fs::write(folder.join("DSCF0001.JPG"), bytes(90_000, 2)).unwrap();
        // Another file of the same kind and length does not confuse the match.
        fs::write(folder.join("DSCF0003.JPG"), bytes(90_000, 5)).unwrap();
        let (comparison, equal) = compare(&report, card.path()).unwrap();
        assert!(equal, "{comparison:#}");
        assert_eq!(comparison["ranges"], 8);

        fs::write(folder.join("DSCF0001.RAF"), bytes(300_000, 4)).unwrap();
        let (comparison, equal) = compare(&report, card.path()).unwrap();
        assert!(!equal);
        assert_eq!(comparison["compared"][0]["equal"], false);
        assert_eq!(comparison["compared"][7]["equal"], true);

        fs::remove_file(folder.join("DSCF0001.RAF")).unwrap();
        let (comparison, equal) = compare(&report, card.path()).unwrap();
        assert!(!equal);
        assert_eq!(comparison["compared"][0]["candidates"], 0);
        assert!(compare(&json!({"part_reads": []}), card.path()).is_err());
    }
}
