//! `device.sync` through the owner: its answer, job and event, the catalog and index it leaves
//! alone, and its refusals.
use super::*;

/// The files a sync writes, and nothing the catalog or the index holds changes: no index row or
/// revision, no library change, no pick, though the camera's photographs are listed already.
#[test]
#[slow]
fn device_sync_copies_without_touching_the_catalog_or_the_index() {
    let (shots, hidden) = shots();
    let rig = Rig::new("sync", true);
    let id = rig.port().connect(camera("X100VI", &shots, &hidden));
    rig.listed(id);
    let device_folder = DeviceLocator::new(DeviceKey(id), FOLDER)
        .unwrap()
        .to_stored();
    let state = || {
        (
            rig.rows(&device_folder),
            database::revision(&rig.index()).unwrap(),
            rig.ok("library.journal", json!({})),
            rig.ok("pick.list", json!({})),
            rig.ok("catalog.info", json!({})),
        )
    };
    let before = state();
    let folder = rig.dir.join("Backup/Fuji");
    let started = rig.ok(
        "device.sync",
        json!({"device_id": DeviceKey(id), "folder": folder}),
    );
    assert_eq!(started["deduplicated"], false, "{started}");
    let job = rig.finished(&started["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    assert_eq!(job["kind"], "device-sync");
    let files = shots.len() + hidden.len();
    let bytes: usize = shots
        .iter()
        .map(|shot| shot.bytes.len())
        .chain(hidden.iter().map(|(_, bytes)| bytes.len()))
        .sum();
    assert_eq!(
        job["result"],
        json!({
            "device_id": DeviceKey(id), "folder": folder, "files": files, "copied": files,
            "skipped": 0, "not_copied": 0, "conflict_count": 0, "conflicts": [],
            "failed_count": 0, "failed": [], "bytes": bytes,
        })
    );
    for (name, bytes) in &hidden {
        assert_eq!(
            std::fs::read(folder.join(FOLDER).join(name)).unwrap(),
            *bytes
        );
    }
    assert_eq!(state(), before);
    let events = rig.ok("events.since", json!({"after": 0}));
    let ended: Vec<&Value> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["job_id"] == started["job_id"])
        .collect();
    assert_eq!(ended.len(), 1, "{events}");
    assert_eq!(ended[0]["method"], "device.sync");
    assert!(ended[0].get("index_revision").is_none(), "{ended:?}");
}

/// One sync a device: the same folder answers the job running, another is refused; and a sync is
/// refused for a relative folder, one that cannot be made, and a device absent or locked.
#[test]
#[slow]
fn device_sync_refuses_what_it_cannot_copy() {
    let (shots, _) = shots();
    let rig = Rig::new("sync-refused", true);
    let port = rig.port();
    let gate = Arc::new(Gate::new());
    gate.shut();
    let held = gate.clone();
    let video = format!("{FOLDER}/MOV_0001.MOV");
    let id = port.connect(
        camera("X100VI", &shots, &[("MOV_0001.MOV", vec![1; 100])])
            .hold_at(&video, 0, move || held.pass()),
    );
    let locked = port.connect(ScriptedDevice::phone("iPhone").locked());
    rig.device_when(locked, |device| device["state"] == "locked");
    rig.listed(id);
    let sync = |id: DeviceId, folder: &Path| json!({"device_id": DeviceKey(id), "folder": folder});
    let folder = rig.dir.join("Backup");
    let blocked = rig.dir.join("a file");
    std::fs::write(&blocked, b"here").unwrap();

    let refused = |params| rig.refused("device.sync", params).0;
    assert_eq!(refused(sync(id, Path::new("Backup"))), "validation");
    assert_eq!(refused(sync(id, &blocked.join("Backup"))), "read-error");
    assert_eq!(
        refused(json!({"device_id": "0".repeat(32), "folder": folder})),
        "source-unavailable"
    );
    let (code, message) = rig.refused("device.sync", sync(locked, &folder));
    assert_eq!(code, "source-unavailable");
    assert!(message.contains("iPhone is locked"), "{message}");

    let started = rig.ok("device.sync", sync(id, &folder));
    gate.wait_reached(1, "the video's copy");
    let again = rig.ok("device.sync", sync(id, &folder));
    assert_eq!(
        (&again["job_id"], &again["deduplicated"]),
        (&started["job_id"], &json!(true))
    );
    assert_eq!(refused(sync(id, &rig.dir.join("Other"))), "conflict");
    // Everything being copied is not the answer to a request for one file.
    rig.ok(
        "browse.view",
        json!({"source": {"kind": "device", "device_id": DeviceKey(id)}}),
    );
    let row = &rig.ok("browse.rows", json!({"from": 0, "count": 1}))["rows"][0];
    let mut one = sync(id, &folder);
    one["targets"] = json!({"kind": "files", "file_ids": [row["file_id"]]});
    assert_eq!(refused(one), "conflict");
    rig.ok("job.cancel", json!({"job_id": started["job_id"]}));
    gate.open();
    assert_eq!(rig.finished(&started["job_id"])["status"], "cancelled");

    let off = Rig::new("sync-flag-off", false);
    let (code, message) = off.refused("device.sync", sync(id, &folder));
    assert_eq!(code, "not-ready");
    assert!(message.contains("sources.devices"), "{message}");
}

/// With `targets` a sync copies those files alone: listed files exactly; a selection's rows with
/// their pairs' JPEGs; a view's files as its filter shows them, a RAW-only one without its JPEGs.
/// Nothing, no view, and files that are not the device's are refused.
#[test]
fn device_sync_copies_what_its_targets_name() {
    let (shots, hidden) = shots();
    let rig = Rig::new("sync-targets", true);
    let id = rig.port().connect(camera("X100VI", &shots, &hidden));
    rig.listed(id);
    let device = DeviceKey(id);
    let sync = |folder: &Path, targets: Value| json!({"device_id": device, "folder": folder, "targets": targets});
    let copied = |name: &str, targets: Value| {
        let folder = rig.dir.join(name);
        let started = rig.ok("device.sync", sync(&folder, targets));
        let job = rig.finished(&started["job_id"]);
        assert_eq!(job["status"], "ready", "{job}");
        assert_eq!(job["result"]["files"], job["result"]["copied"], "{job}");
        let mut names: Vec<String> = std::fs::read_dir(folder.join(FOLDER))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let refused =
        |targets: Value| rig.refused("device.sync", sync(&rig.dir.join("Refused"), targets));

    assert_eq!(refused(json!({"kind": "view"})).0, "validation");
    let view = |filter: Value| {
        rig.ok(
            "browse.view",
            json!({"source": {"kind": "device", "device_id": device}, "filter": filter}),
        );
        rig.ok("browse.rows", json!({"from": 0, "count": 100}))["rows"]
            .as_array()
            .unwrap()
            .clone()
    };
    let rows = view(json!({}));
    let raw = rows
        .iter()
        .find(|row| row["file_name"] == "DSC_0001.NEF")
        .expect("the RAW file's row");
    assert_eq!(raw["pair"]["file_name"], "DSC_0001.JPG");
    assert_eq!(
        copied(
            "files",
            json!({"kind": "files", "file_ids": [raw["file_id"]]})
        ),
        ["DSC_0001.NEF"]
    );
    let (code, message) = refused(json!({"kind": "selection"}));
    assert_eq!(code, "validation");
    assert!(message.contains("name nothing"), "{message}");
    let select = |position: &Value| {
        rig.ok(
            "browse.select",
            json!({"range": {"start": position, "len": 1}}),
        );
    };
    select(&raw["position"]);
    assert_eq!(
        copied("selection", json!({"kind": "selection"})),
        ["DSC_0001.JPG", "DSC_0001.NEF"]
    );
    // Whatever else narrows the view, its RAW file brings its JPEG.
    view(json!({"text": ".nef"}));
    assert_eq!(
        copied("text", json!({"kind": "view"})),
        ["DSC_0001.JPG", "DSC_0001.NEF"]
    );
    let raws = view(json!({"kinds": ["raw"]}));
    assert_eq!(copied("raw", json!({"kind": "view"})), ["DSC_0001.NEF"]);
    select(&raws[0]["position"]);
    assert_eq!(
        copied("raw-selection", json!({"kind": "selection"})),
        ["DSC_0001.NEF"]
    );
    let jpegs: Vec<&str> = shots
        .iter()
        .map(|shot| shot.name)
        .filter(|name| name.ends_with(".JPG"))
        .collect();
    view(json!({"kinds": ["jpeg"]}));
    assert_eq!(copied("jpeg", json!({"kind": "view"})), jpegs);

    // The files of a folder on disk are no files of the camera.
    let disk = on_disk(&rig.dir.join("disk"), &shots);
    let listed = rig.ok(
        "index.refresh",
        json!({"source": {"kind": "folder", "path": disk}}),
    );
    assert_eq!(rig.finished(&listed["job_id"])["status"], "ready");
    rig.ok(
        "browse.view",
        json!({"source": {"kind": "folder", "path": disk}, "filter": {"kinds": ["raw"]}}),
    );
    let (code, message) = refused(json!({"kind": "view"}));
    assert_eq!(code, "validation");
    assert!(
        message.contains("DSC_0001.NEF is not a file of X100VI"),
        "{message}"
    );
    assert!(!rig.dir.join("Refused").exists());
}
