//! A device whose card the platform is still reading, through the owner: browsable from its first
//! files, listed on as it reports more, reconciled only once it has reported them all.
use super::*;

impl Rig {
    fn source(id: DeviceId) -> Value {
        json!({"source": {"kind": "device", "device_id": DeviceKey(id)}})
    }

    /// Wait until `device.list` counts `files` for `id`, its listing still growing.
    fn so_far(&self, id: DeviceId, files: usize) -> Value {
        self.device_when(id, |device| {
            device["files"] == json!(files) && device["listing_complete"] == false
        })
    }

    /// The names in the device's folder, and how many of their headers are still to be read.
    fn held(&self, id: DeviceId) -> (usize, usize) {
        let folder = DeviceLocator::new(DeviceKey(id), FOLDER).unwrap();
        let rows = self.rows(&folder.to_stored());
        let pending = rows
            .iter()
            .filter(|row| row[4] == Sql::Text("pending".into()))
            .count();
        (rows.len(), pending)
    }
}

/// Refused with words that say to wait until it has reported a file, a device browses from its
/// first files with their headers, grows, and ends as a device listed at once: the same rows, and
/// each header read once.
#[test]
#[slow]
fn device_source_a_growing_listing_browses_from_its_first_files() {
    let (shots, hidden) = shots();
    let whole = Rig::new("growing-whole", true);
    let port = whole.port();
    let id = port.connect(camera("X100VI", &shots, &hidden));
    whole.listed(id);
    let expected = whole.view(json!({"kind": "device", "device_id": DeviceKey(id)}));

    let rig = Rig::new("growing", true);
    let port = rig.port();
    let id = port.connect(camera("X100VI", &shots, &hidden).reporting(0));
    let device = rig.device_when(id, |device| device["state"] == "listing");
    assert_eq!(
        (&device["readable"], &device["listing_complete"]),
        (&json!(false), &json!(false)),
        "{device}"
    );
    let (code, message) = rig.refused("index.refresh", Rig::source(id));
    assert_eq!(code, "source-unavailable");
    assert!(
        message.contains(
            "X100VI is still being read by the Mac; its photographs appear as they are found"
        ),
        "{message}"
    );

    port.report(id, 3);
    let device = rig.so_far(id, 3);
    assert_eq!(
        (&device["state"], &device["readable"]),
        (&json!("listing"), &json!(true)),
        "{device}"
    );
    rig.ok("index.refresh", Rig::source(id));
    wait_for("the first files' headers", || {
        (rig.held(id) == (3, 0)).then_some(())
    });
    port.report(id, 2);
    rig.so_far(id, 5);
    wait_for("the next files' headers", || {
        (rig.held(id) == (5, 0)).then_some(())
    });
    let mut read = reads(&port, id);
    read.sort();
    let once: Vec<String> = shots[..5]
        .iter()
        .map(|shot| format!("{FOLDER}/{}", shot.name))
        .collect();
    assert_eq!(read, once, "each header is read once");
    let (view, rows) = rig.view(json!({"kind": "device", "device_id": DeviceKey(id)}));
    assert_eq!(view["count"], 4, "a pair and three photographs: {view}");
    assert!(
        (rows.iter()).all(|row| row["availability"] == expected.1[0]["availability"]),
        "{rows:?}"
    );
    let root = database::device_root(&rig.index(), DeviceKey(id))
        .unwrap()
        .unwrap();
    assert_eq!((root.listed_ms, root.file_count), (None, None));

    port.complete(id);
    let device = rig.listed(id);
    assert_eq!(
        (
            &device["files"],
            &device["hidden"]["count"],
            &device["listing_complete"]
        ),
        (&json!(shots.len()), &json!(hidden.len()), &json!(true)),
        "{device}"
    );
    let root = database::device_root(&rig.index(), DeviceKey(id))
        .unwrap()
        .unwrap();
    assert_eq!(root.file_count, Some(shots.len() as u32));
    assert_eq!(
        rig.view(json!({"kind": "device", "device_id": DeviceKey(id)})),
        expected
    );
}

/// A known device connected again keeps every row, header and pick while it has reported only some
/// of its files; what it no longer holds is dropped once it has reported them all, and no header is
/// read again.
#[test]
#[slow]
fn device_source_a_partial_listing_of_a_known_device_removes_nothing() {
    let (mut shots, hidden) = shots();
    let rig = Rig::new("growing-known", true);
    let port = rig.port();
    let id = port.connect(camera("X100VI", &shots, &hidden));
    rig.listed(id);
    let before = rig.held(id);
    assert_eq!(before, (shots.len(), 0));
    let picked = place(id, "DSC_0010.JPG");
    rig.ok(
        "pick.set",
        json!({"targets": {"kind": "paths", "paths": [picked]}, "picked": true,
               "mutation": {"request_id": "pick-1", "actor": "agent"}}),
    );
    let listed = database::device_root(&rig.index(), DeviceKey(id))
        .unwrap()
        .unwrap();
    port.disconnect(id);
    rig.gone(id);

    shots.pop();
    port.connect(camera("X100VI", &shots, &hidden).reporting(2));
    rig.so_far(id, 2);
    let started = rig.ok("index.refresh", Rig::source(id));
    // Other work is let in: the job ends with what is known so far, and says so.
    let other = rig.dir.join("folder");
    std::fs::create_dir_all(&other).unwrap();
    let folder = rig.ok(
        "index.refresh",
        json!({"source": {"kind": "folder", "path": other}}),
    );
    let job = rig.finished(&started["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    assert_eq!(
        (
            &job["result"]["listing_complete"],
            &job["result"]["removed"]
        ),
        (&json!(false), &json!(0)),
        "{job}"
    );
    assert_eq!(rig.finished(&folder["job_id"])["status"], "ready");
    assert_eq!(rig.held(id), before);
    let root = database::device_root(&rig.index(), DeviceKey(id))
        .unwrap()
        .unwrap();
    assert_eq!(
        (root.listed_ms, root.file_count),
        (listed.listed_ms, listed.file_count)
    );
    let picks = rig.ok("pick.list", json!({}));
    assert_eq!(picks["picks"][0]["path"], json!(picked), "{picks}");

    port.complete(id);
    let device = rig.listed(id);
    assert_eq!(device["files"], json!(shots.len()), "{device}");
    assert_eq!(rig.held(id), (shots.len(), 0));
    assert_eq!(reads(&port, id), Vec::<String>::new(), "no header again");
}

/// A camera that has reported its first file, whose header read is held at `gate`, so the job
/// listing it cannot end before the test cancels it.
fn held_growing(shots: &[Shot], hidden: &[(&str, Vec<u8>)], gate: &Arc<Gate>) -> ScriptedDevice {
    gate.shut();
    let gate = gate.clone();
    camera("X100VI", shots, hidden).reporting(1).hold_at(
        &format!("{FOLDER}/{}", shots[0].name),
        0,
        move || gate.pass(),
    )
}

/// A cancelled listing stays cancelled as the device reports more, until it is asked for again.
#[test]
#[slow]
fn device_source_a_cancelled_growing_listing_is_not_started_again() {
    let (shots, hidden) = shots();
    let rig = Rig::new("growing-cancel", true);
    let port = rig.port();
    let gate = Arc::new(Gate::new());
    let id = port.connect(held_growing(&shots, &hidden, &gate));
    gate.wait_reached(1, "the first file's header read");
    let started = rig.ok("index.refresh", Rig::source(id));
    assert_eq!(started["deduplicated"], true, "{started}");
    rig.ok("job.cancel", json!({"job_id": started["job_id"]}));
    gate.open();
    assert_eq!(rig.finished(&started["job_id"])["status"], "cancelled");
    port.complete(id);
    rig.device_when(id, |device| {
        device["listing_complete"] == true && device["state"] == "ready"
    });
    assert_eq!(rig.held(id).0, 1);
    let again = rig.ok("index.refresh", Rig::source(id));
    assert_eq!(again["deduplicated"], false, "{again}");
    assert_eq!(rig.finished(&again["job_id"])["status"], "ready");
    assert_eq!(rig.held(id).0, shots.len());
}

/// A listing that ends to let other work in just as it is cancelled ends cancelled, and the device
/// is not listed on.
#[test]
#[slow]
fn device_source_a_cancel_that_crosses_a_growing_listings_end_is_kept() {
    let (shots, hidden) = shots();
    let rig = Rig::new("growing-crossed", true);
    let port = rig.port();
    let gate = Arc::new(Gate::new());
    let id = port.connect(held_growing(&shots, &hidden, &gate));
    gate.wait_reached(1, "the first file's header read");
    let started = rig.ok("index.refresh", Rig::source(id));
    rig.ok("job.cancel", json!({"job_id": started["job_id"]}));
    let job_id = serde_json::from_value(started["job_id"].clone()).unwrap();
    rig.owner().end_growing_listing(job_id);
    let job = rig.finished(&started["job_id"]);
    assert_eq!(job["status"], "cancelled", "{job}");
    gate.open();
    port.complete(id);
    rig.device_when(id, |device| {
        device["listing_complete"] == true && device["state"] == "ready"
    });
    assert_eq!(rig.held(id).0, 1);
}
