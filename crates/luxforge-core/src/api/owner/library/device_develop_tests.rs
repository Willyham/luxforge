//! Developing picks from a connected camera through the catalog owner, over the scripted device
//! port (`docs/design/connected-cameras.md`, "Developing picks"): each pick fetched by its
//! device's thread, copied into its capture day's folder of the originals folder and verified,
//! its photograph's original the copy; the device asked for nothing but those reads; a device
//! that leaves mid-copy failing that pick alone, with nothing partial left, and a later Develop
//! completing it; `confirm_removable` never standing for a device's pick; a copy in an indexed
//! folder taken first; a RAW file's JPEG copied with it; and the device's files shown as in the
//! catalog. The camera's files are written in the scratch directory and held in memory.
use super::*;
use crate::{
    catalog_types::{DeviceLocator, device_volume},
    flags::SOURCES_DEVICES,
};
use luxforge_devices::{DeviceId, ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest};
use luxforge_testbase::wait_for;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime},
};

/// The folder of the camera its frames are in.
const FOLDER: &str = "DCIM/100_FUJI";

/// An owner that copies into `originals` in its scratch directory and has `devices` for its
/// connected devices, with the `sources.devices` flag on.
fn harness(name: &str, devices: &ScriptedDevices) -> Harness {
    let port = devices.port();
    let harness = Harness::with_host(&format!("device-{name}"), move |dir| HostConfig {
        preferences_dir: Some(dir.join("config")),
        originals_default: Some(dir.join("originals")),
        free_space: Arc::new(|_| Ok(u64::MAX)),
        devices: Some(port),
        ..HostConfig::unconfigured()
    });
    harness.ok("flags.set", json!({"flag": SOURCES_DEVICES, "value": true}));
    harness
}

/// When the camera says the frame `seconds` before the newest was written.
fn written(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 - seconds)
}

/// The bytes of a photograph taken as `shot`, as a camera writes them.
fn frame(harness: &Harness, name: &str, shot: &Shot) -> Vec<u8> {
    fs::read(photo(&harness.dir.join("frames").join(name), shot)).unwrap()
}

/// A camera named X100VI holding `files` in [`FOLDER`], each written a minute after the one
/// before.
fn camera(files: &[(&str, &[u8])]) -> ScriptedDevice {
    let mut device = ScriptedDevice::camera("X100VI");
    for (at, (name, bytes)) in files.iter().enumerate() {
        let age = 60 * (files.len() - at) as u64;
        device = device.file(
            ScriptedFile::new(&format!("{FOLDER}/{name}"), bytes.to_vec()).modified(written(age)),
        );
    }
    device
}

/// The device's volume once it is connected, listed and its headers read: `device.list` says
/// ready, with `files` files.
fn listed(harness: &Harness, id: &DeviceId, files: usize) -> String {
    let volume = device_volume(id.as_str()).to_string();
    wait_for("the device to be listed", || {
        let list = harness.ok("device.list", json!({}));
        list["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry["device"]["id"] == volume.as_str()
                    && entry["state"] == "ready"
                    && entry["files"] == json!(files)
            })
            .then_some(())
    });
    volume
}

/// The device's absence once the owner has heard of it.
fn gone(harness: &Harness, volume: &str) {
    wait_for("the device to be gone", || {
        let list = harness.ok("device.list", json!({}));
        list["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["device"]["id"] != volume)
            .then_some(())
    });
}

/// The file `name` of the camera as a pick and a report name it: its locator's stored form.
fn on_device(volume: &str, name: &str) -> PathBuf {
    let device = VolumeId::parse(volume).unwrap();
    let locator = DeviceLocator::new(device, &format!("{FOLDER}/{name}")).unwrap();
    PathBuf::from(locator.stored())
}

fn paths(picks: &[PathBuf]) -> Value {
    json!({"kind": "paths", "paths": picks})
}

fn pick(harness: &Harness, picks: &[PathBuf], request_id: &str) {
    let refs: Vec<&PathBuf> = picks.iter().collect();
    harness.pick(&refs, request_id);
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Every file under `root`, hidden ones too, by its path relative to it with `/` between its
/// parts, with its bytes' hash and modification time.
fn tree(root: &Path) -> BTreeMap<String, (String, SystemTime)> {
    fn walk(dir: &Path, root: &Path, found: &mut BTreeMap<String, (String, SystemTime)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, found);
            } else {
                let (hash, _, modified, _) = untouched(&path);
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                found.insert(name.replace('\\', "/"), (hash, modified));
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

fn names(tree: &BTreeMap<String, (String, SystemTime)>) -> Vec<&str> {
    tree.keys().map(String::as_str).collect()
}

/// The entry of a report's `developed` or `failed` list for the file `name`.
fn entry<'a>(list: &'a Value, name: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"].as_str().unwrap().ends_with(name))
        .unwrap_or_else(|| panic!("{name} is not in {list}"))
}

/// The bytes of each file the device was asked for, when every request was a read of a range:
/// what a Develop may ask of a device.
fn read_only(requests: &[(DeviceId, ScriptedRequest)]) -> BTreeMap<String, u64> {
    let mut read = BTreeMap::new();
    for (_, request) in requests {
        match request {
            ScriptedRequest::Read { path, length, .. } => {
                *read.entry(path.clone()).or_default() += *length as u64;
            }
            other => panic!("the device was asked for more than a read: {other:?}"),
        }
    }
    read
}

/// A camera's picks are planned as a device's, with their bytes and the folders they would be
/// copied to, and refused until `copy_to_originals` covers them. Developed, each copy is its
/// source's bytes with its modification time in its capture day's folder, and its photograph's
/// original; the photograph names no device. The device was asked only to read each picked file,
/// once, and its files are then shown as in the catalog.
#[test]
fn device_develop_copies_verified_picks_and_asks_the_device_only_to_read_them() {
    let devices = ScriptedDevices::new();
    let harness = harness("copy", &devices);
    let a = frame(&harness, "a.jpg", &Shot::at("2026:09:12 10:00:00"));
    let b = frame(&harness, "b.jpg", &Shot::at("2026:09:13 09:00:00"));
    let unpicked = frame(&harness, "c.jpg", &Shot::at("2026:09:13 09:30:00"));
    let id = devices.connect(camera(&[
        ("a.jpg", &a),
        ("b.jpg", &b),
        ("c.jpg", &unpicked),
    ]));
    let volume = listed(&harness, &id, 3);
    let picks = [on_device(&volume, "a.jpg"), on_device(&volume, "b.jpg")];
    pick(&harness, &picks, "pick");
    let originals = harness.dir.join("originals");
    let bytes = (a.len() + b.len()) as u64;

    devices.clear_requests();
    let plan = harness.ok("pick.plan", json!({"targets": paths(&picks)}));
    assert_eq!(plan["count"], 2, "{plan}");
    assert_eq!(plan["offline"], 0, "{plan}");
    let events = plan["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "two days of one event: {plan}");
    assert_eq!(
        events[0]["removable"],
        json!([{
            "volume_id": volume, "label": "X100VI", "kind": "device",
            "count": 2, "with_copy": 0, "bytes": bytes, "with_copy_bytes": 0,
            "copy_to": [
                originals.join("2026").join("2026-09-12"),
                originals.join("2026").join("2026-09-13"),
            ],
        }]),
        "{plan}"
    );

    // Nothing covers them: refused, with what is uncovered.
    let refused = harness
        .develop("refused", json!({"targets": paths(&picks)}))
        .error
        .expect("a device's picks are refused");
    assert_eq!(refused.code, "conflict");
    assert!(
        refused.message.contains("copy_to_originals"),
        "{}",
        refused.message
    );
    let data = refused.data.expect("the refusal says what is uncovered");
    assert_eq!(
        data,
        json!({
            "volume_id": volume, "label": "X100VI", "kind": "device",
            "count": 2, "with_copy": 0, "bytes": bytes, "with_copy_bytes": 0,
        })
    );
    assert!(
        !originals.exists(),
        "nothing is made before a Develop copies"
    );
    assert_eq!(devices.requests(), [], "a plan asks the device for nothing");

    let job = harness.developed(
        "copy",
        json!({"targets": paths(&picks), "copy_to_originals": true}),
    );
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");

    // The device was asked for each picked file's bytes once, and for nothing else.
    let read = read_only(&devices.requests());
    assert_eq!(
        read,
        BTreeMap::from([
            (format!("{FOLDER}/a.jpg"), a.len() as u64),
            (format!("{FOLDER}/b.jpg"), b.len() as u64),
        ])
    );

    // Each copy is its source by SHA-256, with the device's time, and nothing else was written.
    let copied = tree(&originals);
    assert_eq!(
        names(&copied),
        ["2026/2026-09-12/a.jpg", "2026/2026-09-13/b.jpg"]
    );
    for (name, source, copy, age) in [
        ("a.jpg", &a, "2026/2026-09-12/a.jpg", 180),
        ("b.jpg", &b, "2026/2026-09-13/b.jpg", 120),
    ] {
        assert_eq!(copied[copy], (sha(source), written(age)), "{name}");
        let developed = entry(&report["developed"], name);
        assert_eq!(developed["path"], json!(on_device(&volume, name)));
        assert_eq!(developed["outcome"], "created");
        assert_eq!(developed["copied_to"], json!(originals.join(copy)));
        assert!(developed.get("used").is_none());
        // The photograph is made of the copy and names nothing of the device.
        let asset = &harness.state(&developed["asset_id"])["asset"];
        assert_eq!(asset["locator"], json!(originals.join(copy)));
        assert_eq!(asset["fingerprint"], json!(sha(source)));
    }
    let named: Vec<(String, String, String)> = harness.query(
        "SELECT locator, canonical_locator, source_folder FROM assets",
        Vec::new(),
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    );
    assert_eq!(named.len(), 2);
    for (locator, canonical, folder) in &named {
        for text in [locator, canonical, folder] {
            assert!(Path::new(text).starts_with(&originals), "{text}");
        }
    }
    assert!(harness.picks().is_empty());

    // The camera's files are shown as in the catalog, each as its copy's photograph, matched in
    // the index.
    devices.clear_requests();
    let view = harness.ok(
        "browse.view",
        json!({"source": {"kind": "device", "device_id": volume}}),
    );
    assert_eq!(view["count"], 3, "{view}");
    assert_eq!(view["in_catalog"], 2, "{view}");
    let rows = harness.ok("browse.rows", json!({"from": 0, "count": 3}));
    for row in rows["rows"].as_array().unwrap() {
        let name = row["file_name"].as_str().unwrap();
        if name == "c.jpg" {
            assert!(row["developed_as"].is_null(), "{row}");
        } else {
            let developed = entry(&report["developed"], name);
            assert_eq!(row["developed_as"], developed["asset_id"], "{row}");
        }
    }
    // The mark asked the device for nothing: the view's own previews are all it was asked for.
    let asked = devices.requests();
    assert!(
        asked.iter().all(|(_, request)| matches!(
            request,
            ScriptedRequest::Thumbnail { .. } | ScriptedRequest::Read { .. }
        )),
        "{asked:?}"
    );

    // Undone, the device's files are picked again and the copies stay; developed again, the
    // copies are found by name and bytes and nothing is written.
    let undone = harness.ok("library.undo", json!({"mutation": envelope("undo")}));
    assert_eq!(undone["outcome"], "applied", "{undone}");
    assert_eq!(harness.photographs(), 0);
    let mut picked = harness.picks();
    picked.sort();
    assert_eq!(picked, picks);
    assert_eq!(tree(&originals), copied, "the copies are kept");
    let job = harness.developed(
        "copy-again",
        json!({"targets": paths(&picks), "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    assert_eq!(report["developed"].as_array().unwrap().len(), 2);
    assert_eq!(tree(&originals), copied, "nothing was copied again");
}

/// A camera that leaves at a byte of the second file leaves the first developed and the second
/// picked, failed `source-unavailable`, with no partial file anywhere under the originals folder.
/// While it is away its pick is the plan's offline one; connected again, a Develop completes it.
#[test]
fn device_develop_a_device_leaving_mid_copy_fails_that_pick_and_a_later_develop_completes_it() {
    let devices = ScriptedDevices::new();
    let harness = harness("leaves", &devices);
    let a = frame(&harness, "a.jpg", &Shot::at("2026:09:12 10:00:00"));
    let b = frame(&harness, "b.jpg", &Shot::at("2026:09:12 10:10:00"));
    let files: [(&str, &[u8]); 2] = [("a.jpg", &a), ("b.jpg", &b)];
    let id = devices.connect(camera(&files));
    let volume = listed(&harness, &id, 2);
    let picks = [on_device(&volume, "a.jpg"), on_device(&volume, "b.jpg")];
    pick(&harness, &picks, "pick");
    let originals = harness.dir.join("originals");
    let day = "2026/2026-09-12";

    devices.disconnect_at(&id, &format!("{FOLDER}/b.jpg"), b.len() as u64 / 2);
    let job = harness.developed(
        "leaves",
        json!({"targets": paths(&picks), "copy_to_originals": true}),
    );
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["developed"].as_array().unwrap().len(), 1, "{report}");
    let first = entry(&report["developed"], "a.jpg");
    assert_eq!(
        first["copied_to"],
        json!(originals.join(day).join("a.jpg")),
        "{report}"
    );
    assert_eq!(report["failed"].as_array().unwrap().len(), 1, "{report}");
    let failed = entry(&report["failed"], "b.jpg");
    assert_eq!(failed["path"], json!(picks[1]));
    assert_eq!(failed["code"], "source-unavailable", "{failed}");
    // The first is in the catalog, the second still picked, and nothing partial is anywhere.
    assert_eq!(harness.photographs(), 1);
    assert_eq!(harness.picks(), [picks[1].clone()]);
    let copied = tree(&originals);
    assert_eq!(names(&copied), ["2026/2026-09-12/a.jpg"]);
    assert_eq!(copied["2026/2026-09-12/a.jpg"].0, sha(&a));

    // Away, its pick is offline: planned, counted, on no connected device, and not developed.
    gone(&harness, &volume);
    let plan = harness.ok("pick.plan", json!({"targets": paths(&picks[1..])}));
    assert_eq!(plan["count"], 1, "{plan}");
    assert_eq!(plan["offline"], 1, "{plan}");
    assert!(plan["events"][0].get("removable").is_none(), "{plan}");
    let job = harness.developed(
        "away",
        json!({"targets": paths(&picks[1..]), "copy_to_originals": true}),
    );
    let away = &job["result"]["failed"][0];
    assert_eq!(away["code"], "source-unavailable", "{job}");
    assert!(
        away["message"].as_str().unwrap().contains("X100VI"),
        "{away}"
    );
    assert_eq!(harness.picks(), [picks[1].clone()]);
    assert_eq!(tree(&originals), copied);

    // Connected again, the same pick is developed.
    devices.connect(camera(&files));
    listed(&harness, &id, 2);
    let job = harness.developed(
        "back",
        json!({"targets": paths(&picks[1..]), "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let second = entry(&report["developed"], "b.jpg");
    assert_eq!(
        second["copied_to"],
        json!(originals.join(day).join("b.jpg"))
    );
    let copied = tree(&originals);
    assert_eq!(
        names(&copied),
        ["2026/2026-09-12/a.jpg", "2026/2026-09-12/b.jpg"]
    );
    assert_eq!(copied["2026/2026-09-12/b.jpg"].0, sha(&b));
    assert_eq!(harness.photographs(), 2);
    assert!(harness.picks().is_empty());
}

/// `confirm_removable` never stands for a device's pick: alone it is refused, changing nothing
/// and asking the device for nothing; with `copy_to_originals` a card's pick stays on the card
/// and the device's is copied.
#[test]
fn device_develop_confirm_removable_alone_is_refused_and_never_leaves_a_pick_on_the_device() {
    let devices = ScriptedDevices::new();
    let harness = harness("confirm", &devices);
    let a = frame(&harness, "a.jpg", &Shot::at("2026:09:12 10:00:00"));
    let id = devices.connect(camera(&[("a.jpg", &a)]));
    let volume = listed(&harness, &id, 1);
    let on_camera = on_device(&volume, "a.jpg");
    pick(&harness, std::slice::from_ref(&on_camera), "pick-device");
    let dcim = harness.dir.join("card").join("DCIM").join("100NZ8_1");
    let on_card = photo(&dcim.join("z.jpg"), &Shot::at("2026:09:12 10:20:00"));
    let card = card(&harness.dir.join("card"));
    harness.index(vec![record(&on_card, &card.id)]);
    harness.arrange(move |tx| upsert_volume(tx, &card));
    harness.pick(&[&on_card], "pick-card");
    let picks = [on_camera.clone(), on_card.clone()];
    let originals = harness.dir.join("originals");

    devices.clear_requests();
    let refused = harness
        .develop(
            "confirmed",
            json!({"targets": paths(&picks), "confirm_removable": true}),
        )
        .error
        .expect("confirm_removable does not cover a device's pick");
    assert_eq!(refused.code, "conflict");
    assert!(
        refused.message.contains("confirm_removable does not apply"),
        "{}",
        refused.message
    );
    let data = refused.data.expect("the refusal says what is uncovered");
    assert_eq!(data["kind"], "device", "{data}");
    assert_eq!(data["volume_id"], volume.as_str());
    assert_eq!(data["count"], 1, "the card's pick is covered: {data}");
    assert_eq!(data["bytes"], json!(a.len()));
    assert_eq!(harness.photographs(), 0);
    let mut picked = harness.picks();
    picked.sort();
    let mut expected = picks.to_vec();
    expected.sort();
    assert_eq!(picked, expected);
    assert!(!originals.exists());
    assert_eq!(devices.requests(), []);

    // With both, the card's pick is developed where it is and the device's is copied.
    let job = harness.developed(
        "both",
        json!({
            "targets": paths(&picks), "confirm_removable": true, "copy_to_originals": true,
        }),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let copy = originals.join("2026").join("2026-09-12").join("a.jpg");
    let from_camera = entry(&report["developed"], "a.jpg");
    assert_eq!(from_camera["copied_to"], json!(copy));
    let from_card = entry(&report["developed"], "z.jpg");
    assert!(from_card.get("copied_to").is_none(), "{report}");
    assert_eq!(
        harness.state(&from_card["asset_id"])["asset"]["locator"],
        json!(on_card)
    );
    assert_eq!(names(&tree(&originals)), ["2026/2026-09-12/a.jpg"]);
    read_only(&devices.requests());
}

/// With `use_copies` alone a device's pick whose copy in an indexed folder holds its bytes is
/// developed from that copy: nothing is copied, and no originals folder is made. One whose copy
/// holds other bytes fails `conflict` and stays picked, until `copy_to_originals` copies it.
#[test]
fn device_develop_takes_a_verified_copy_in_an_indexed_folder_first() {
    let devices = ScriptedDevices::new();
    let harness = harness("covered", &devices);
    let a = frame(&harness, "a.jpg", &Shot::at("2026:09:12 10:00:00"));
    let b = frame(&harness, "b.jpg", &Shot::at("2026:09:12 10:10:00"));
    let id = devices.connect(camera(&[("a.jpg", &a), ("b.jpg", &b)]));
    let volume = listed(&harness, &id, 2);
    let picks = [on_device(&volume, "a.jpg"), on_device(&volume, "b.jpg")];
    pick(&harness, &picks, "pick");
    // A folder on a fixed disk the catalog indexes: a's bytes, and other bytes of b's length.
    let dump = harness.dir.join("dump");
    fs::create_dir_all(&dump).unwrap();
    fs::write(dump.join("a.jpg"), &a).unwrap();
    let mut other = b.clone();
    *other.last_mut().unwrap() ^= 0xff;
    fs::write(dump.join("b.jpg"), &other).unwrap();
    let a_copy = dump.join("a.jpg").canonicalize().unwrap();
    let b_copy = dump.join("b.jpg").canonicalize().unwrap();
    harness.index_paths(&[&a_copy, &b_copy]);
    let fixed = volume_of(&dump, 0).unwrap();
    let indexed = IndexedFolder {
        path: dump.clone(),
        volume_id: fixed.id.clone(),
        added_ms: 1,
        actor: ACTOR.into(),
    };
    harness.arrange(move |tx| {
        upsert_volume(tx, &fixed)?;
        insert_indexed_folder(tx, &indexed)
    });
    let before = tree(&dump);
    let originals = harness.dir.join("originals");

    let plan = harness.ok("pick.plan", json!({"targets": paths(&picks)}));
    let group = &plan["events"][0]["removable"][0];
    assert_eq!(group["kind"], "device", "{plan}");
    assert_eq!(group["count"], 2);
    assert_eq!(group["with_copy"], 2);
    assert_eq!(group["with_copy_bytes"], json!(a.len() + b.len()));

    devices.clear_requests();
    let job = harness.developed(
        "covered",
        json!({"targets": paths(&picks), "use_copies": true}),
    );
    let report = &job["result"];
    let used = entry(&report["developed"], "a.jpg");
    assert_eq!(used["used"], json!(a_copy), "{report}");
    assert!(used.get("copied_to").is_none());
    assert_eq!(
        harness.state(&used["asset_id"])["asset"]["locator"],
        json!(a_copy)
    );
    let failed = entry(&report["failed"], "b.jpg");
    assert_eq!(failed["code"], "conflict", "{failed}");
    assert_eq!(harness.picks(), [picks[1].clone()]);
    assert!(!originals.exists(), "nothing was copied");
    assert_eq!(tree(&dump), before, "the indexed folder was only read");
    read_only(&devices.requests());

    let job = harness.developed(
        "copied",
        json!({"targets": paths(&picks[1..]), "use_copies": true, "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let copy = originals.join("2026").join("2026-09-12").join("b.jpg");
    assert_eq!(
        entry(&report["developed"], "b.jpg")["copied_to"],
        json!(copy)
    );
    let copied = tree(&originals);
    assert_eq!(names(&copied), ["2026/2026-09-12/b.jpg"]);
    assert_eq!(copied["2026/2026-09-12/b.jpg"].0, sha(&b));
    assert_eq!(tree(&dump), before);
}

/// A device's RAW file's JPEG beside it is fetched and copied with it, and the plan counts its
/// bytes. The RAW file here is one its decoder refuses, so its pick fails and stays picked with
/// both verified copies in place.
#[test]
fn device_develop_copies_a_raw_files_jpeg_with_it() {
    let devices = ScriptedDevices::new();
    let harness = harness("pair", &devices);
    let raw = fs::read(broken_raw(&harness.dir.join("frames").join("DSCF0001.RAF"))).unwrap();
    let jpeg = frame(&harness, "DSCF0001.JPG", &Shot::at("2026:09:12 10:00:00"));
    let id = devices.connect(camera(&[("DSCF0001.RAF", &raw), ("DSCF0001.JPG", &jpeg)]));
    let volume = listed(&harness, &id, 2);
    let picks = [on_device(&volume, "DSCF0001.RAF")];
    pick(&harness, &picks, "pick");

    let plan = harness.ok("pick.plan", json!({"targets": paths(&picks)}));
    assert_eq!(
        plan["events"][0]["removable"][0]["bytes"],
        json!(raw.len() + jpeg.len()),
        "{plan}"
    );
    devices.clear_requests();
    let job = harness.developed(
        "pair",
        json!({"targets": paths(&picks), "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"][0]["path"], json!(picks[0]), "{report}");
    let copied = tree(&harness.dir.join("originals"));
    assert_eq!(
        names(&copied),
        ["Undated/DSCF0001.JPG", "Undated/DSCF0001.RAF"]
    );
    assert_eq!(copied["Undated/DSCF0001.RAF"], (sha(&raw), written(120)));
    assert_eq!(copied["Undated/DSCF0001.JPG"], (sha(&jpeg), written(60)));
    assert_eq!(harness.picks(), picks);
    assert_eq!(
        read_only(&devices.requests()),
        BTreeMap::from([
            (format!("{FOLDER}/DSCF0001.JPG"), jpeg.len() as u64),
            (format!("{FOLDER}/DSCF0001.RAF"), raw.len() as u64),
        ])
    );
}

/// A camera without part reads hands each picked file over whole, and that is all it is asked:
/// the copy is its source's bytes in its capture day's folder, which the bytes' header names
/// though the index never read it.
#[test]
fn device_develop_a_device_without_part_reads_hands_each_pick_over_whole() {
    let devices = ScriptedDevices::new();
    let harness = harness("whole", &devices);
    let a = frame(&harness, "a.jpg", &Shot::at("2026:09:12 10:00:00"));
    let id = devices.connect(camera(&[("a.jpg", &a)]).without_part_reads());
    let volume = listed(&harness, &id, 1);
    let picks = [on_device(&volume, "a.jpg")];
    pick(&harness, &picks, "pick");

    devices.clear_requests();
    let job = harness.developed(
        "whole",
        json!({"targets": paths(&picks), "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let requests: Vec<ScriptedRequest> = devices
        .requests()
        .into_iter()
        .map(|(_, request)| request)
        .collect();
    assert_eq!(
        requests,
        [ScriptedRequest::Download {
            path: format!("{FOLDER}/a.jpg")
        }]
    );
    let copied = tree(&harness.dir.join("originals"));
    assert_eq!(names(&copied), ["2026/2026-09-12/a.jpg"]);
    assert_eq!(copied["2026/2026-09-12/a.jpg"], (sha(&a), written(60)));
    assert!(harness.picks().is_empty());
}

/// A Develop cancelled while the device is reading a pick's bytes ends cancelled, with no
/// photograph, its pick kept and nothing left under the originals folder.
#[test]
fn device_develop_cancelled_mid_fetch_leaves_nothing_and_keeps_the_pick() {
    let devices = ScriptedDevices::new();
    let harness = harness("cancel", &devices);
    let a = frame(&harness, "a.jpg", &Shot::at("2026:09:12 10:00:00"));
    let id = devices.connect(camera(&[("a.jpg", &a)]));
    let volume = listed(&harness, &id, 1);
    let picks = [on_device(&volume, "a.jpg")];
    pick(&harness, &picks, "pick");
    let originals = harness.dir.join("originals");

    // The device is held as the fetch's read reaches it: the partial file is there by then.
    let gate = Arc::new(Gate::new());
    gate.shut();
    let held = gate.clone();
    devices.before_each(move |_, request| {
        if matches!(request, ScriptedRequest::Read { .. }) {
            held.pass();
        }
    });
    let started = harness
        .develop(
            "cancelled",
            json!({"targets": paths(&picks), "copy_to_originals": true}),
        )
        .result
        .unwrap();
    let job = &started["job_id"];
    gate.wait_reached(1, "the fetch's read");
    assert_eq!(
        tree(&originals).len(),
        1,
        "the partial file is being written"
    );
    harness.ok("job.cancel", json!({"job_id": job}));
    gate.open();
    let settled = harness.settle(job);
    assert_eq!(settled["status"], "cancelled", "{settled}");
    assert!(tree(&originals).is_empty(), "{:?}", tree(&originals));
    assert_eq!(harness.photographs(), 0);
    assert_eq!(harness.picks(), picks);
}
