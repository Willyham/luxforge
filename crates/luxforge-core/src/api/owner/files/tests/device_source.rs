//! A connected camera as an index source (`docs/design/connected-cameras.md`), through the
//! catalog owner over the scripted device port: its listing against the same files on disk, a
//! device that leaves mid-listing and comes back, a device locator kept away from the file
//! system, and the `sources.devices` flag.
use super::{call, envelope, finished, ok, put, refresh, refused};
use crate::{
    HostConfig, ModuleRegistry,
    api::{ClientId, OwnerHandle},
    catalog_types::{
        DeviceLocator, FileId, FileLocation, FileRecord, HeaderState, VolumeId, device_volume,
    },
    export::metadata::header::tests::camera_jpeg,
    flags::SOURCES_DEVICES,
    index::database,
};
use luxforge_devices::{
    Device, DeviceEvent, DeviceId, DeviceInfo, DevicePort, ScriptedDevice, ScriptedDevices,
    ScriptedFile, ScriptedRequest,
};
use luxforge_testbase::{Gate, wait_for};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::SyncSender,
    },
    thread::JoinHandle,
    time::{Duration, SystemTime},
};

/// A catalog in a scratch directory whose host has `port` for its connected devices.
pub(super) struct Fixture {
    pub(super) dir: PathBuf,
    catalog: PathBuf,
    owner: Option<(OwnerHandle, JoinHandle<()>)>,
    pub(super) client: ClientId,
}

impl Fixture {
    pub(super) fn new(name: &str, port: Arc<dyn DevicePort>) -> Self {
        let dir = luxforge_testbase::paths::temp_dir(&format!("device-source-{name}"))
            .canonicalize()
            .unwrap();
        let catalog = dir.join("catalog.sqlite");
        let (owner, join) = OwnerHandle::start_with_host(
            &catalog,
            Arc::new(ModuleRegistry::builtin()),
            HostConfig {
                preferences_dir: Some(dir.join("config")),
                devices: Some(port),
                ..HostConfig::unconfigured()
            },
        )
        .unwrap();
        let client = owner.register();
        Self {
            dir,
            catalog,
            owner: Some((owner, join)),
            client,
        }
    }

    pub(super) fn owner(&self) -> &OwnerHandle {
        &self.owner.as_ref().unwrap().0
    }

    pub(super) fn ok(&self, method: &str, params: Value) -> Value {
        ok(self.owner(), self.client, method, params)
    }

    /// Turn connected devices on.
    pub(super) fn turn_on(&self) {
        self.ok("flags.set", json!({"flag": SOURCES_DEVICES, "value": true}));
    }

    /// `device.list`'s entry for the device `id`, once `ready` holds of it.
    pub(super) fn device(&self, id: &str, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
        wait_for(what, || {
            let list = self.ok("device.list", json!({}));
            list["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["device"]["id"] == id && ready(entry))
                .cloned()
        })
    }

    /// The device `id` once nothing lists it: connected, unlocked and listed.
    pub(super) fn listed(&self, id: &str) -> Value {
        self.device(id, "the device to be listed", |entry| {
            entry["state"] == "ready"
        })
    }

    /// Every row of the index, in name order.
    pub(super) fn records(&self) -> Vec<(FileId, FileRecord)> {
        let connection = database::connect_at(&crate::index::index_dir(&self.catalog)).unwrap();
        let ids: Vec<i64> = connection
            .prepare("SELECT id FROM files ORDER BY name, path")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        ids.into_iter()
            .map(|id| {
                (
                    FileId(id),
                    database::file(&connection, FileId(id)).unwrap().unwrap(),
                )
            })
            .collect()
    }

    /// Whether the index marks the device's root offline.
    fn offline(&self, id: &str) -> Option<bool> {
        let connection = database::connect_at(&crate::index::index_dir(&self.catalog)).unwrap();
        database::device_root(&connection, &VolumeId::parse(id).unwrap())
            .unwrap()
            .map(|root| root.offline)
    }

    /// What a view of `source` shows: its summary, and each row's name, kind, capture, pair and
    /// moment.
    fn view(&self, source: Value) -> (Value, Vec<Value>) {
        let summary = self.ok("browse.view", json!({"source": source}));
        let rows = self.ok("browse.rows", json!({"from": 0, "count": 100}));
        let rows = rows["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                json!({
                    "file_name": row["file_name"],
                    "kind": row["kind"],
                    "capture": row["capture"],
                    "camera": row["camera"],
                    "pair": row["pair"]["file_name"],
                    "moment": row["moment"],
                    "availability": row["availability"],
                })
            })
            .collect();
        (
            json!({
                "count": summary["count"],
                "paired": summary["paired"],
                "copies": summary["copies"],
                "unavailable": summary["unavailable"],
                "groups": summary["groups"],
            }),
            rows,
        )
    }

    /// The events, without what names where their files are.
    fn events(&self) -> Vec<Value> {
        self.ok("event.list", json!({}))["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| {
                json!({
                    "name": event["name"],
                    "first_day": event["first_day"],
                    "last_day": event["last_day"],
                    "cameras": event["cameras"],
                    "count": event["count"],
                    "undated": event["undated"],
                })
            })
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some((owner, join)) = self.owner.take() {
            owner.stop();
            join.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What a camera holds: two shots as RAW+JPEG pairs' halves and lone frames in two folders, each
/// with its bytes and how long ago it was written, newest first; and what Luxforge does not list.
fn shots() -> Vec<(&'static str, Vec<u8>, u64)> {
    let camera = camera_jpeg();
    let plain = std::fs::read(luxforge_testbase::paths::jpeg()).unwrap();
    vec![
        ("DCIM/101NIKON/DSC_0003.JPG", camera.clone(), 10),
        ("DCIM/100NIKON/DSC_0002.JPG", camera.clone(), 20),
        ("DCIM/100NIKON/DSC_0001.NEF", b"not a raw file".to_vec(), 30),
        ("DCIM/100NIKON/DSC_0001.JPG", camera, 40),
        ("DCIM/100NIKON/plain.jpg", plain, 50),
    ]
}

/// What the camera also holds, which the index does not list.
const UNLISTED: [&str; 3] = [
    "DCIM/100NIKON/clip.MOV",
    "DCIM/100NIKON/.hidden.jpg",
    ".Trashes/DSC_0009.JPG",
];

pub(super) fn ago(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 - seconds)
}

/// A scripted camera holding [`shots`] and [`UNLISTED`].
fn camera(name: &str) -> ScriptedDevice {
    let mut device = ScriptedDevice::camera(name);
    for (path, bytes, age) in shots() {
        device = device.file(ScriptedFile::new(path, bytes).modified(ago(age)));
    }
    for path in UNLISTED {
        device = device.file(ScriptedFile::new(path, camera_jpeg()).modified(ago(60)));
    }
    device
}

/// The identity `device.list` gives the scripted device `id`.
pub(super) fn volume(id: &DeviceId) -> String {
    device_volume(id.as_str()).to_string()
}

/// The paths whose bytes `requests` read, in the order each was first read.
fn read_paths(requests: &[(DeviceId, ScriptedRequest)]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for (_, request) in requests {
        if let ScriptedRequest::Read { path, .. } = request
            && !paths.contains(path)
        {
            paths.push(path.clone());
        }
    }
    paths
}

/// What a row holds that does not say where its file is: its name, kind, length and header.
fn facts(record: &FileRecord) -> (String, crate::SourceTag, u64, HeaderState) {
    (
        record.name.clone(),
        record.kind,
        record.signature.len,
        record.header.clone(),
    )
}

/// A connected camera is listed as it connects, as one `index-refresh` job: the file list first,
/// then each header through ranged reads, newest first. Its rows, events, moments and RAW+JPEG
/// pairs are those of the same files indexed from a folder on disk.
#[test]
fn device_source_lists_the_rows_and_headers_the_same_files_on_disk_have() {
    // The same files in a folder, in a catalog of their own: files of the same name, length and
    // capture in one index are each other's copies.
    let disk = Fixture::new("disk", ScriptedDevices::unsupported());
    let card = disk.dir.join("card");
    for (path, bytes, _) in shots() {
        put(&card.join(path), &bytes);
    }
    for path in UNLISTED {
        put(&card.join(path), &camera_jpeg());
    }
    refresh(
        disk.owner(),
        disk.client,
        json!({"kind": "folder", "path": card}),
    );
    let on_disk = disk.records();
    assert_eq!(on_disk.len(), shots().len());

    let devices = ScriptedDevices::new();
    let fixture = Fixture::new("listed", devices.port());
    fixture.turn_on();
    assert_eq!(
        fixture.ok("device.list", json!({})),
        json!({"supported": true, "devices": []})
    );
    let id = devices.connect(camera("Z 6"));
    let device_id = volume(&id);
    let entry = fixture.listed(&device_id);
    assert_eq!(
        entry,
        json!({
            "device": {"id": device_id, "name": "Z 6", "kind": "camera"},
            "state": "ready",
            "part_reads": true,
            "files": shots().len(),
            "cameras": entry["cameras"],
            "hidden": {"count": UNLISTED.len()},
        })
    );
    assert_eq!(entry["cameras"].as_array().unwrap().len(), 1, "{entry}");

    // The list, then the headers: newest first, and nothing of a file the index does not list.
    let requests = devices.requests();
    assert_eq!(requests[0].1, ScriptedRequest::List);
    assert_eq!(
        requests
            .iter()
            .filter(|(_, request)| *request == ScriptedRequest::List)
            .count(),
        1
    );
    // Every listed file's header, once each; their order is the lane's own test
    // (`device_source_headers_are_asked_for_newest_first`), since two workers reach the device.
    let mut read = read_paths(&requests);
    read.sort();
    let mut listed: Vec<String> = shots().iter().map(|(path, ..)| (*path).into()).collect();
    listed.sort();
    assert_eq!(read, listed);
    assert!(
        requests.iter().all(|(_, request)| matches!(
            request,
            ScriptedRequest::List | ScriptedRequest::Read { .. }
        )),
        "{requests:?}"
    );

    // Every supported file's row, with the header the file on disk has.
    let on_device = fixture.records();
    assert_eq!(
        on_device
            .iter()
            .map(|(_, record)| facts(record))
            .collect::<Vec<_>>(),
        on_disk
            .iter()
            .map(|(_, record)| facts(record))
            .collect::<Vec<_>>()
    );
    for (_, record) in &on_device {
        let locator = record.path.device().expect("a device locator");
        assert_eq!(locator.device().as_str(), device_id);
        assert_eq!(record.volume_id.as_str(), device_id);
        assert_eq!(record.signature.identity, None);
        assert!(!Path::new(&*record.path.text()).is_absolute());
    }
    assert!(
        on_device
            .iter()
            .any(|(_, record)| matches!(record.header, HeaderState::Ok(_))),
        "the camera's JPEGs have headers"
    );

    // The view, its moments and pairs, and the events.
    let (summary, rows) = fixture.view(json!({"kind": "device", "device_id": device_id}));
    let (disk_summary, disk_rows) =
        disk.view(json!({"kind": "folder", "path": card, "subfolders": true}));
    assert_eq!(summary, disk_summary);
    assert_eq!(rows, disk_rows);
    assert_eq!(summary["paired"], 1, "{summary}");
    assert_eq!(summary["unavailable"], 0, "{summary}");
    // A folder being browsed is no event's root, so the disk's events are those of the folder
    // once it is indexed.
    disk.ok(
        "index.add-folder",
        json!({"path": card, "mutation": envelope("add")}),
    );
    let disk_events = wait_for("the folder's events", || {
        let events = disk.events();
        (!events.is_empty()).then_some(events)
    });
    assert_eq!(fixture.events(), disk_events);

    // Asked for, the listing is the same job's kind, and finds nothing new.
    let report = refresh(
        fixture.owner(),
        fixture.client,
        json!({"kind": "device", "device_id": device_id}),
    );
    assert_eq!(report["device"], device_id.as_str(), "{report}");
    assert_eq!(
        (&report["files"], &report["added"], &report["changed"]),
        (&json!(shots().len()), &json!(0), &json!(0)),
        "{report}"
    );
}

/// A camera that leaves mid-listing ends the job with what it committed and is offline, from the
/// port's notification. Connected again, it is reconciled by signature: no header of an unchanged
/// file is read again, and its rows and picks are the ones it had.
#[test]
fn device_source_reconnecting_reads_no_unchanged_header_and_keeps_picks() {
    let devices = ScriptedDevices::new();
    let fixture = Fixture::new("reconnect", devices.port());
    fixture.turn_on();
    assert_eq!(fixture.ok("device.list", json!({}))["devices"], json!([]));

    // Hold the device at its file list, so the listing is running when the test joins it.
    let gate = Arc::new(Gate::new());
    gate.shut();
    {
        let gate = gate.clone();
        devices.before_each(move |_, request| {
            if *request == ScriptedRequest::List {
                gate.pass();
            }
        });
    }
    let id = devices.connect(camera("Z 6"));
    let device_id = volume(&id);
    let source = json!({"kind": "device", "device_id": device_id});
    fixture.device(&device_id, "the device's listing to start", |entry| {
        entry["state"] == "listing"
    });
    let joined = fixture.ok("index.refresh", json!({"source": source}));
    assert_eq!(joined["deduplicated"], true, "{joined}");
    // The oldest file's header is the last read: the device leaves at its first byte.
    let last = shots().last().unwrap().0;
    devices.disconnect_at(&id, last, 0);
    gate.open();

    let job = finished(fixture.owner(), fixture.client, &joined["job_id"]);
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["error"]["code"], "source-unavailable", "{job}");
    wait_for("the device to go offline", || {
        (fixture.offline(&device_id) == Some(true)).then_some(())
    });
    assert_eq!(fixture.ok("device.list", json!({}))["devices"], json!([]));
    // What it committed stays: every row, and each header read before the device left. The file
    // the device left at was never read, nor was one a worker was still reading then; neither is
    // marked unreadable for it.
    let committed = fixture.records();
    assert_eq!(committed.len(), shots().len());
    let mut unread: Vec<String> = committed
        .iter()
        .filter(|(_, record)| matches!(record.header, HeaderState::Pending))
        .map(|(_, record)| record.path.device().unwrap().object().to_owned())
        .collect();
    unread.sort();
    assert!(unread.iter().any(|path| path == last), "{unread:?}");
    assert!(unread.len() < committed.len(), "{unread:?}");
    let (summary, _) = fixture.view(source.clone());
    assert_eq!(summary["count"], summary["unavailable"], "{summary}");

    // Connected again: only the headers that were never read are read. The view open on the
    // device asks for its cells' previews too, which read the device in their own right, so
    // the listing's own report says what it read.
    devices.clear_requests();
    gate.shut();
    devices.connect(camera("Z 6"));
    fixture.device(&device_id, "the device's listing to start again", |entry| {
        entry["state"] == "listing"
    });
    let joined = fixture.ok("index.refresh", json!({"source": source}));
    assert_eq!(joined["deduplicated"], true, "{joined}");
    gate.open();
    let job = finished(fixture.owner(), fixture.client, &joined["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    assert_eq!(job["result"]["headers_read"], unread.len(), "{job}");
    fixture.listed(&device_id);
    assert_eq!(fixture.offline(&device_id), Some(false));
    let read = read_paths(&devices.requests());
    assert!(unread.iter().all(|path| read.contains(path)), "{read:?}");
    let complete = fixture.records();
    assert_eq!(
        complete.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        committed.iter().map(|(id, _)| *id).collect::<Vec<_>>()
    );
    assert!(
        complete
            .iter()
            .all(|(_, record)| !matches!(record.header, HeaderState::Pending))
    );

    // A pick on the device, kept in the catalog by its locator.
    let (picked, record) = complete
        .iter()
        .find(|(_, record)| record.name == "DSC_0002.JPG")
        .unwrap();
    let set = fixture.ok(
        "pick.set",
        json!({
            "targets": {"kind": "files", "file_ids": [picked.0]},
            "picked": true,
            "mutation": envelope("pick"),
        }),
    );
    assert_eq!(set["outcome"], "applied", "{set}");
    let picks = fixture.ok("pick.list", json!({"source": source}));
    assert_eq!(picks["picks"].as_array().unwrap().len(), 1, "{picks}");

    // Taken out and connected once more, unchanged: no header is read, and the pick is its row's.
    devices.disconnect(&id);
    wait_for("the device to go offline again", || {
        (fixture.offline(&device_id) == Some(true)).then_some(())
    });
    // The lane marks the index before it tells the owner, whose list is what is waited on next.
    wait_for("the owner to hear that the device left", || {
        (fixture.ok("device.list", json!({}))["devices"] == json!([])).then_some(())
    });
    devices.clear_requests();
    devices.connect(camera("Z 6"));
    fixture.listed(&device_id);
    let requests = devices.requests();
    assert!(
        requests
            .iter()
            .any(|(_, request)| *request == ScriptedRequest::List),
        "{requests:?}"
    );
    assert_eq!(read_paths(&requests), Vec::<String>::new());
    assert_eq!(fixture.records(), complete);
    let after = fixture.ok("pick.list", json!({}));
    assert_eq!(after["picks"], picks["picks"]);
    assert_eq!(after["picks"][0]["file_id"], picked.0, "{after}");
    assert_eq!(
        after["picks"][0]["path"],
        record.path.text().as_ref(),
        "{after}"
    );
    assert_eq!(after["picks"][0]["volume_id"], device_id.as_str());
    let (summary, _) = fixture.view(source);
    assert_eq!(
        (&summary["unavailable"], &summary["count"]),
        (&json!(0), &json!(shots().len() - 1)),
        "{summary}"
    );
}

/// A device locator is not a path, and nothing hands one to the file system: what opens files
/// refuses a device file before it opens anything, a pick on one is stored in the catalog's
/// existing columns in a form that is no absolute path, and the catalog's format is what it was.
#[test]
fn device_source_locator_never_reaches_a_filesystem_open() {
    assert_eq!(crate::CATALOG_FORMAT, 2, "the catalog format is unchanged");

    let devices = ScriptedDevices::new();
    let fixture = Fixture::new("locator", devices.port());
    fixture.turn_on();
    let id = devices.connect(camera("Z 6"));
    let device_id = volume(&id);
    fixture.listed(&device_id);
    let records = fixture.records();
    let (file, record) = records
        .iter()
        .find(|(_, record)| record.name == "DSC_0002.JPG")
        .unwrap();

    // The stored form names its device and is relative; a file at that very place on disk, under
    // the working directory, is not what it names.
    let stored = record.path.text().into_owned();
    assert!(stored.starts_with("device:"), "{stored}");
    assert!(!Path::new(&stored).is_absolute());
    assert_eq!(FileLocation::stored(&stored), record.path);
    assert_eq!(FileLocation::named(Path::new(&stored)), record.path);
    assert_eq!(DeviceLocator::parse(&stored).as_ref(), record.path.device());
    assert_eq!(record.path.disk(), None);
    assert_eq!(
        record.path.on_disk().unwrap_err().kind,
        crate::ErrorKind::SourceUnavailable
    );

    // The preview lane reads a device file through its device, never as a path: no file is at
    // a locator's stored form, so a preview made is one the device's bytes made. The camera's
    // own JPEGs here are headers without a picture, so the plain one is read.
    let (plain, plain_record) = records
        .iter()
        .find(|(_, record)| record.name == "plain.jpg")
        .unwrap();
    devices.clear_requests();
    let preview = fixture.ok(
        "preview.read",
        json!({"item": {"kind": "file", "file_id": plain.0}, "tier": "loupe"}),
    );
    let job = finished(fixture.owner(), fixture.client, &preview["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    let region = fixture.ok(
        "preview.region",
        json!({
            "item": {"kind": "file", "file_id": plain.0},
            "rect": {"x": 0, "y": 0, "width": 16, "height": 16},
        }),
    );
    let job = finished(fixture.owner(), fixture.client, &region["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    let object = plain_record.path.device().unwrap().object();
    let requests = devices.requests();
    assert!(!requests.is_empty());
    assert!(
        requests.iter().all(|(_, request)| matches!(
            request,
            ScriptedRequest::Read { path, .. } if path == object
        )),
        "{requests:?}"
    );
    devices.clear_requests();

    // A pick on it lives in the catalog's own columns, by its locator.
    fixture.ok(
        "pick.set",
        json!({
            "targets": {"kind": "files", "file_ids": [file.0]},
            "picked": true,
            "mutation": envelope("pick"),
        }),
    );
    let volumes = fixture.ok("volume.list", json!({}));
    assert!(
        volumes["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|listed| listed["volume"]["id"] != device_id.as_str()),
        "{volumes}"
    );
    // A plan of it is made from the index alone, as a device's pick.
    let plan = fixture.ok(
        "pick.plan",
        json!({"targets": {"kind": "files", "file_ids": [file.0]}}),
    );
    assert_eq!(
        plan["events"][0]["removable"][0]["kind"], "device",
        "{plan}"
    );
    // Neither the pick nor its plan asked the device for anything.
    assert_eq!(devices.requests(), []);

    // The catalog, once its owner has let it go.
    let mut fixture = fixture;
    let (owner, join) = fixture.owner.take().unwrap();
    owner.stop();
    join.join().unwrap();
    let catalog = rusqlite::Connection::open(&fixture.catalog).unwrap();
    let (path, volume_id): (String, String) = catalog
        .query_row("SELECT path, volume_id FROM picks", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(path, stored);
    assert_eq!(volume_id, device_id);
    let mount: String = catalog
        .query_row(
            "SELECT mount_point FROM volumes WHERE id = ?1",
            [&device_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mount, "", "a device's volume has no mount point");
    let format: i64 = catalog
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(format, crate::CATALOG_FORMAT);
}

/// A port that counts what is asked of it.
struct Counting {
    port: Arc<dyn DevicePort>,
    asked: AtomicUsize,
    opened: AtomicUsize,
}

impl DevicePort for Counting {
    fn supported(&self) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.port.supported()
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.port.devices()
    }

    fn subscribe(&self, events: SyncSender<DeviceEvent>) {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.port.subscribe(events);
    }

    fn open(&self, device: &DeviceId) -> Device {
        self.opened.fetch_add(1, Ordering::SeqCst);
        self.port.open(device)
    }
}

/// With `sources.devices` off, a connected camera is not listed and nothing reaches the port:
/// no subscription, and no device's queue is opened, which is what starts a device's thread.
/// Turned on, the same camera is listed.
#[test]
fn device_source_flag_off_lists_no_device_and_starts_no_device_thread() {
    let devices = ScriptedDevices::new();
    let port = Arc::new(Counting {
        port: devices.port(),
        asked: AtomicUsize::new(0),
        opened: AtomicUsize::new(0),
    });
    let id = devices.connect(camera("Z 6"));
    let device_id = volume(&id);
    let fixture = Fixture::new("flag", port.clone());
    let source = json!({"kind": "device", "device_id": device_id});

    assert_eq!(
        fixture.ok("device.list", json!({})),
        json!({"supported": false, "devices": []})
    );
    let response = call(
        fixture.owner(),
        fixture.client,
        "index.refresh",
        json!({"source": source}),
    );
    let error = response.error.expect("refused while the flag is off");
    assert_eq!(error.code, "not-ready", "{error:?}");
    assert_eq!(error.data.unwrap()["flag"], SOURCES_DEVICES);
    // Calls answered after those two: the owner has done whatever they would have started.
    fixture.ok("volume.list", json!({}));
    assert_eq!(fixture.ok("device.list", json!({}))["devices"], json!([]));
    assert_eq!(port.asked.load(Ordering::SeqCst), 0);
    assert_eq!(port.opened.load(Ordering::SeqCst), 0);
    assert_eq!(devices.requests(), []);

    fixture.turn_on();
    let entry = fixture.listed(&device_id);
    assert_eq!(entry["files"], shots().len(), "{entry}");
    assert!(port.asked.load(Ordering::SeqCst) > 0);
    assert_eq!(port.opened.load(Ordering::SeqCst), 1);
}

/// A change to the connected devices is an event of its own, so a client following the events
/// reads `device.list` again for a device no listing and no index change announces: a locked
/// phone connected, and taken away before it was ever listed.
#[test]
fn device_source_changes_to_the_connected_devices_are_events() {
    let devices = ScriptedDevices::new();
    let fixture = Fixture::new("events", devices.port());
    fixture.turn_on();
    assert_eq!(fixture.ok("device.list", json!({}))["devices"], json!([]));
    let announced = |after: u64| -> u64 {
        wait_for("an event for the connected devices", || {
            let events = fixture.ok("events.since", json!({"after": after}));
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|event| event["method"] == crate::catalog_types::DEVICES_EVENT)
                .map(|event| event["sequence"].as_u64().unwrap())
        })
    };

    let id = devices.connect(ScriptedDevice::phone("iPhone").locked());
    let connected = announced(0);
    let entry = fixture.device(&volume(&id), "the locked phone", |entry| {
        entry["state"] == "locked"
    });
    assert_eq!(entry["device"]["kind"], "phone", "{entry}");

    devices.disconnect(&id);
    announced(connected);
    assert_eq!(fixture.ok("device.list", json!({}))["devices"], json!([]));
    // A locked phone was never asked for anything.
    assert_eq!(devices.requests(), []);
}
