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
    rig.ok("job.cancel", json!({"job_id": started["job_id"]}));
    gate.open();
    assert_eq!(rig.finished(&started["job_id"])["status"], "cancelled");

    let off = Rig::new("sync-flag-off", false);
    let (code, message) = off.refused("device.sync", sync(id, &folder));
    assert_eq!(code, "not-ready");
    assert!(message.contains("sources.devices"), "{message}");
}
