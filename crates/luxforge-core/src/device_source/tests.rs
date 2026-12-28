//! Connected devices through the catalog owner, as clients call it, driven by the scripted device
//! port (`luxforge_devices::scripted`): a device's listing against the same files indexed from
//! disk, its view, events and pairs, its hidden items, a disconnect mid-listing, reconnecting,
//! picks, a lock, a device without part reads, the flag off and the format markers.
use super::DevicePortStarter;
use crate::{
    HostConfig, ModuleRegistry,
    api::{ApiRequest, ApiResponse, ClientId, OwnerHandle},
    catalog_types::{DeviceKey, DeviceLocator, FilePlace},
    export::metadata::header::tests::camera_jpeg,
    flags::{LaunchFlags, SOURCES_DEVICES},
    index::database,
};
use luxforge_devices::{
    DeviceId,
    scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest},
};
use luxforge_test_macros::slow;
use luxforge_testbase::{Gate, wait_for};
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod growing;
mod sync;

const FOLDER: &str = "DCIM/100TEST";

/// One file of the scripted camera and of its copy on disk: its name, bytes and modification
/// time in seconds.
struct Shot {
    name: &'static str,
    bytes: Vec<u8>,
    modified_s: u64,
}

/// [`camera_jpeg`] taken at `time` ("HH:MM:SS" on 2026-09-27, or a whole "YYYY:MM:DD HH:MM:SS").
fn jpeg_at(time: &str) -> Vec<u8> {
    let at = if time.len() == 8 {
        format!("2026:09:27 {time}")
    } else {
        time.to_owned()
    };
    let mut bytes = camera_jpeg();
    for original in [b"2026:09:27 18:04:05", b"2026:09:27 18:04:06"] {
        let start = bytes
            .windows(original.len())
            .position(|window| window == original)
            .expect("the camera JPEG's capture time");
        bytes[start..start + original.len()].copy_from_slice(at.as_bytes());
    }
    bytes
}

/// A burst of three, a RAW+JPEG pair, a later day, the fixture JPEG, and two items of kinds the
/// index does not list.
fn shots() -> (Vec<Shot>, Vec<(&'static str, Vec<u8>)>) {
    let fixture = std::fs::read(luxforge_testbase::paths::jpeg()).unwrap();
    let shots = vec![
        Shot {
            name: "DSC_0001.JPG",
            bytes: jpeg_at("18:04:05"),
            modified_s: 1_790_000_001,
        },
        Shot {
            name: "DSC_0001.NEF",
            bytes: b"not a raw file".to_vec(),
            modified_s: 1_790_000_001,
        },
        Shot {
            name: "DSC_0002.JPG",
            bytes: jpeg_at("18:04:06"),
            modified_s: 1_790_000_002,
        },
        Shot {
            name: "DSC_0003.JPG",
            bytes: jpeg_at("18:04:07"),
            modified_s: 1_790_000_003,
        },
        Shot {
            name: "DSC_0010.JPG",
            bytes: jpeg_at("2026:09:29 09:00:00"),
            modified_s: 1_790_200_000,
        },
        Shot {
            name: "IMG_0100.JPG",
            bytes: fixture,
            modified_s: 1_790_300_000,
        },
    ];
    let hidden = vec![
        ("MOV_0001.MOV", b"a video".to_vec()),
        ("DSC_0001.XMP", b"<x:xmpmeta/>".to_vec()),
    ];
    (shots, hidden)
}

fn time(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

/// The scripted camera holding `shots` and `hidden` under [`FOLDER`].
fn camera(name: &str, shots: &[Shot], hidden: &[(&str, Vec<u8>)]) -> ScriptedDevice {
    let mut device = ScriptedDevice::camera(name);
    for shot in shots {
        device = device.file(
            ScriptedFile::new(&format!("{FOLDER}/{}", shot.name), shot.bytes.clone())
                .dates(time(shot.modified_s - 60), time(shot.modified_s)),
        );
    }
    for (name, bytes) in hidden {
        device = device.file(ScriptedFile::new(
            &format!("{FOLDER}/{name}"),
            bytes.clone(),
        ));
    }
    device
}

/// The same files on disk under `root`, dated as the camera dates them.
fn on_disk(root: &Path, shots: &[Shot]) -> PathBuf {
    let folder = root.join(FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    for shot in shots {
        let path = folder.join(shot.name);
        std::fs::write(&path, &shot.bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time(shot.modified_s))
            .unwrap();
    }
    folder
}

/// A catalog in a scratch directory, its owner, and the scripted port its host hands it.
struct Rig {
    dir: PathBuf,
    owner: Option<(OwnerHandle, JoinHandle<()>)>,
    client: ClientId,
    port: Arc<Mutex<Option<Arc<ScriptedDevices>>>>,
    starts: Arc<AtomicUsize>,
}

impl Rig {
    /// An owner whose host gives a scripted device port, with `sources.devices` on or off.
    fn new(name: &str, devices: bool) -> Self {
        let dir = luxforge_testbase::paths::temp_dir(&format!("device-source-{name}"))
            .canonicalize()
            .unwrap();
        let port: Arc<Mutex<Option<Arc<ScriptedDevices>>>> = Arc::default();
        let starts = Arc::new(AtomicUsize::new(0));
        let starter = {
            let (port, starts) = (port.clone(), starts.clone());
            DevicePortStarter::new(move |events| {
                starts.fetch_add(1, Ordering::SeqCst);
                let scripted = Arc::new(ScriptedDevices::new(events));
                *port.lock().unwrap() = Some(scripted.clone());
                scripted
            })
        };
        let overrides = if devices {
            vec![(SOURCES_DEVICES, json!(true), "test")]
        } else {
            Vec::new()
        };
        let host = HostConfig {
            launch_flags: LaunchFlags::resolve(None, &overrides),
            devices: Some(starter),
            ..HostConfig::unconfigured()
        };
        let owner = OwnerHandle::start_with_host(
            &dir.join("catalog.sqlite"),
            Arc::new(ModuleRegistry::builtin()),
            host,
        )
        .unwrap();
        let client = owner.0.register();
        Self {
            dir,
            owner: Some(owner),
            client,
            port,
            starts,
        }
    }

    fn owner(&self) -> &OwnerHandle {
        &self.owner.as_ref().unwrap().0
    }

    fn call(&self, method: &str, params: Value) -> ApiResponse {
        self.owner()
            .call(
                self.client,
                ApiRequest {
                    id: method.into(),
                    method: method.into(),
                    params,
                    token: None,
                },
            )
            .expect("the owner answered")
    }

    fn ok(&self, method: &str, params: Value) -> Value {
        let response = self.call(method, params);
        assert!(response.error.is_none(), "{method}: {:?}", response.error);
        response.result.expect("a result")
    }

    fn refused(&self, method: &str, params: Value) -> (String, String) {
        let error = self
            .call(method, params)
            .error
            .unwrap_or_else(|| panic!("{method} was refused"));
        (error.code, error.message)
    }

    /// The scripted port, started by asking about the devices.
    fn port(&self) -> Arc<ScriptedDevices> {
        self.ok("device.list", json!({}));
        self.port.lock().unwrap().clone().expect("the port started")
    }

    /// The connected device `id` as `device.list` answers it, once `ready` says it is.
    fn device_when(&self, id: DeviceId, ready: impl Fn(&Value) -> bool) -> Value {
        let key = DeviceKey(id).to_string();
        wait_for("the device's state", || {
            let list = self.ok("device.list", json!({}));
            list["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|device| device["device"]["id"] == json!(key))
                .filter(|device| ready(device))
                .cloned()
        })
    }

    /// The device once its listing has ended: connected, ready and not listing.
    fn listed(&self, id: DeviceId) -> Value {
        self.device_when(id, |device| device["state"] == "ready")
    }

    /// Wait until `device.list` no longer lists `id`.
    fn gone(&self, id: DeviceId) {
        let key = DeviceKey(id).to_string();
        wait_for("the device to leave device.list", || {
            let list = self.ok("device.list", json!({}));
            (!list["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|device| device["device"]["id"] == json!(key)))
            .then_some(())
        });
    }

    fn finished(&self, job_id: &Value) -> Value {
        wait_for("the job to end", || {
            let job = self.ok("job.read", json!({"job_id": job_id}));
            (!matches!(job["status"].as_str(), Some("queued" | "running"))).then_some(job)
        })
    }

    fn index(&self) -> rusqlite::Connection {
        database::connect_at(&crate::index::index_dir(&self.dir.join("catalog.sqlite"))).unwrap()
    }

    /// The index's rows in `folder` (stored text), by name: name, length, modification time, kind
    /// and every header column.
    fn rows(&self, folder: &str) -> Vec<Vec<Sql>> {
        let index = self.index();
        let mut statement = index
            .prepare(
                "SELECT name, byte_len, modified_ns, kind, header_state, header_error, capture_ms,
                     local_text, local_day, offset_minutes, latitude, longitude, altitude_m, make,
                     model, body_serial, lens, exposure_time_s, f_number, iso, exposure_bias_ev,
                     focal_mm, focal_35mm_mm, width, height, orientation, thumb_offset, thumb_len,
                     thumb_format, thumb_width, thumb_height
                 FROM files WHERE folder = ?1 ORDER BY name",
            )
            .unwrap();
        statement
            .query_map([folder], |row| {
                (0..31).map(|at| row.get::<_, Sql>(at)).collect()
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The view of `source`: its answer without its revisions, and its rows as a person reads
    /// them, without their identities and places.
    fn view(&self, source: Value) -> (Value, Vec<Value>) {
        let mut view = self.ok("browse.view", json!({"source": source}));
        for key in ["revision", "library_sequence", "index_revision", "query"] {
            view.as_object_mut().unwrap().remove(key);
        }
        let count = view["count"].as_u64().unwrap();
        let rows = self.ok("browse.rows", json!({"from": 0, "count": count.max(1)}))["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                json!({
                    "file_name": row["file_name"], "kind": row["kind"], "capture": row["capture"],
                    "camera": row["camera"], "lens": row["lens"], "exposure": row["exposure"],
                    "moment": row["moment"], "pair": row["pair"]["file_name"],
                    "dimensions": row["dimensions"], "orientation": row["orientation"],
                    "picked": row["picked"], "availability": row["availability"],
                })
            })
            .collect();
        (view, rows)
    }

    /// The events as a person reads them, without their identities, roots and volumes.
    fn events(&self) -> Vec<Value> {
        self.ok("event.list", json!({}))["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| {
                json!({
                    "name": event["name"], "place": event["place"],
                    "first_day": event["first_day"], "last_day": event["last_day"],
                    "months": event["months"], "cameras": event["cameras"],
                    "count": event["count"], "picked": event["picked"],
                    "offline": event["offline"], "undated": event["undated"],
                })
            })
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some((owner, join)) = self.owner.take() {
            owner.stop();
            join.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn place(id: DeviceId, name: &str) -> String {
    DeviceLocator::new(DeviceKey(id), &format!("{FOLDER}/{name}"))
        .unwrap()
        .to_stored()
}

fn reads(port: &ScriptedDevices, id: DeviceId) -> Vec<String> {
    port.requests(id)
        .into_iter()
        .filter_map(|request| match request {
            ScriptedRequest::Read { path, .. } => Some(path),
            _ => None,
        })
        .collect()
}

/// A camera's listing writes a row per supported file, pending, before any header is read; then
/// its headers, read through ranged reads into the same reader, equal those of the same files
/// indexed from disk, and its view groups days, cameras, moments and RAW+JPEG pairs, and its
/// events, as the disk's do. Its items of other kinds are counted as hidden.
#[test]
#[slow]
fn device_source_a_device_lists_rows_then_headers_and_browses_as_its_files_on_disk() {
    let (shots, hidden) = shots();
    let disk = Rig::new("disk", false);
    let root = disk.dir.join("photos");
    let folder = on_disk(&root, &shots);
    let added = disk.ok(
        "index.add-folder",
        json!({"path": root, "mutation": {"request_id": "add-1", "actor": "agent"}}),
    );
    disk.finished(&added["job_id"]);

    let rig = Rig::new("listing", true);
    let port = rig.port();
    // Hold every header read, whichever comes first, so the rows are seen before any header.
    let gate = Arc::new(Gate::new());
    gate.shut();
    let held = shots
        .iter()
        .fold(camera("X100VI", &shots, &hidden), |device, shot| {
            let held = gate.clone();
            device.hold_at(&format!("{FOLDER}/{}", shot.name), 0, move || held.pass())
        });
    let id = port.connect(held);
    gate.wait_reached(1, "the first header read");
    let device_folder = DeviceLocator::new(DeviceKey(id), FOLDER)
        .unwrap()
        .to_stored();
    let pending = rig.rows(&device_folder);
    assert_eq!(pending.len(), shots.len(), "{pending:?}");
    assert!(
        pending
            .iter()
            .all(|row| row[4] == Sql::Text("pending".into())),
        "{pending:?}"
    );
    let listing = rig.device_when(id, |device| device["state"] == "listing");
    assert_eq!(listing["device"]["kind"], "camera");
    gate.open();

    let device = rig.listed(id);
    assert_eq!(
        (&device["files"], &device["hidden"], &device["part_reads"]),
        (
            &json!(shots.len()),
            &json!({"count": hidden.len()}),
            &json!(true)
        ),
        "{device}"
    );
    assert_eq!(device["cameras"], json!(["NIKON Z 6"]), "{device}");
    // The two header workers take the files newest first. A worker can be slow to ask the device
    // for the file it took while the other reads older ones, so what the device sees is two runs,
    // each newest first, mixed: never three files each newer than the one before.
    let mut order = Vec::new();
    for path in reads(&port, id) {
        if !order.contains(&path) {
            order.push(path);
        }
    }
    assert_eq!(order.len(), shots.len(), "{order:?}");
    let taken: Vec<u64> = order
        .iter()
        .map(|path| {
            shots
                .iter()
                .find(|shot| *path == format!("{FOLDER}/{}", shot.name))
                .unwrap()
                .modified_s
        })
        .collect();
    for (at, middle) in taken.iter().enumerate() {
        assert!(
            !taken[..at].iter().any(|before| before < middle)
                || !taken[at + 1..].iter().any(|after| after > middle),
            "{order:?}"
        );
    }
    // Every read is a ranged read within the port's bound.
    assert!(port.requests(id).iter().all(|request| match request {
        ScriptedRequest::Read { length, .. } => *length <= luxforge_devices::MAX_READ,
        _ => true,
    }));

    let from_disk = disk.rows(&folder.to_string_lossy());
    assert_eq!(rig.rows(&device_folder), from_disk);
    assert!(from_disk.iter().any(|row| row[4] == Sql::Text("ok".into())));

    let (disk_view, disk_rows) =
        disk.view(json!({"kind": "folder", "path": root, "subfolders": true}));
    let (device_view, device_rows) =
        rig.view(json!({"kind": "device", "device_id": DeviceKey(id)}));
    assert_eq!(device_view, disk_view);
    assert_eq!(device_rows, disk_rows);
    assert_eq!(disk_view["paired"], 1, "{disk_view}");
    assert!(
        !disk_view["groups"]["moments"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{disk_view}"
    );
    assert_eq!(rig.events(), disk.events());
}

/// A device that leaves while its headers are read ends the listing `source-unavailable` with
/// what it committed: every row stays, offline, browsable from the index, and the device leaves
/// `device.list` from the port's notification.
#[test]
#[slow]
fn device_source_a_disconnect_mid_listing_ends_the_job_with_what_it_committed() {
    let (shots, hidden) = shots();
    let rig = Rig::new("disconnect", true);
    let port = rig.port();
    let gate = Arc::new(Gate::new());
    gate.shut();
    let held = gate.clone();
    let cut = format!("{FOLDER}/DSC_0010.JPG");
    let id = port.connect(
        camera("X100VI", &shots, &hidden)
            .hold_at(&cut, 0, move || held.pass())
            .disconnect_at(&cut, 10),
    );
    gate.wait_reached(1, "the cut file's header read");
    // The listing running is the job a refresh of the device answers.
    let started = rig.ok(
        "index.refresh",
        json!({"source": {"kind": "device", "device_id": DeviceKey(id)}}),
    );
    assert_eq!(started["deduplicated"], true, "{started}");
    gate.open();
    let job = rig.finished(&started["job_id"]);
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["error"]["code"], "source-unavailable", "{job}");
    rig.gone(id);

    let device_folder = DeviceLocator::new(DeviceKey(id), FOLDER)
        .unwrap()
        .to_stored();
    assert_eq!(rig.rows(&device_folder).len(), shots.len());
    let offline = wait_for("the device's root offline", || {
        database::device_root(&rig.index(), DeviceKey(id))
            .unwrap()
            .filter(|root| root.offline)
    });
    assert_eq!(offline.file_count, None, "the listing never completed");
    let (view, rows) = rig.view(json!({"kind": "device", "device_id": DeviceKey(id)}));
    assert_eq!(view["count"], 5, "{view}");
    assert!(
        rows.iter().all(|row| row["availability"] == "offline"),
        "{rows:?}"
    );
}

/// Picks on a device's files are kept by their locator through the pick commands, counted by
/// `pick.plan`, refused by `pick.develop` naming the device, offline while it is away, and kept
/// when it reconnects, which reads no header of an unchanged file. The catalog's format is
/// unchanged and the index's is the current one.
#[test]
#[slow]
fn device_source_reconnecting_reads_no_header_of_an_unchanged_file_and_keeps_picks() {
    let (shots, hidden) = shots();
    let rig = Rig::new("reconnect", true);
    let port = rig.port();
    let id = port.connect(camera("X100VI", &shots, &hidden));
    rig.listed(id);
    let picked = [place(id, "DSC_0002.JPG"), place(id, "DSC_0010.JPG")];
    let answer = rig.ok(
        "pick.set",
        json!({"targets": {"kind": "paths", "paths": picked}, "picked": true,
               "mutation": {"request_id": "pick-1", "actor": "agent"}}),
    );
    assert_eq!(answer["outcome"], "applied", "{answer}");
    let all = json!({"targets": {"kind": "paths", "paths": picked}});
    let plan = rig.ok("pick.plan", all.clone());
    assert_eq!(
        (&plan["count"], &plan["offline"]),
        (&json!(2), &json!(0)),
        "{plan}"
    );
    let (code, message) = rig.refused(
        "pick.develop",
        json!({"targets": {"kind": "paths", "paths": picked}, "into": [],
               "mutation": {"request_id": "develop-1", "actor": "agent"}}),
    );
    assert_eq!(code, "conflict", "{message}");
    assert!(message.contains("X100VI"), "{message}");
    let info = rig.ok("catalog.info", json!({}));
    assert_eq!(
        (&info["format"], &info["index_format"]),
        (&json!(2), &json!(8)),
        "{info}"
    );
    assert_eq!(crate::CATALOG_FORMAT, 2);

    port.disconnect(id);
    rig.gone(id);
    let plan = rig.ok("pick.plan", all.clone());
    assert_eq!(
        (&plan["count"], &plan["offline"]),
        (&json!(2), &json!(2)),
        "{plan}"
    );
    let listed = rig.ok(
        "pick.list",
        json!({"source": {"kind": "device", "device_id": DeviceKey(id)}}),
    );
    let paths: Vec<&Value> = listed["picks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pick| &pick["path"])
        .collect();
    assert_eq!(
        paths,
        picked
            .iter()
            .map(|p| json!(p))
            .collect::<Vec<_>>()
            .iter()
            .collect::<Vec<_>>()
    );
    // The device's volume is no volume of the disk.
    let volumes = rig.ok("volume.list", json!({}));
    assert!(!volumes.to_string().contains("volume-device-"), "{volumes}");

    let again = port.connect(camera("X100VI", &shots, &hidden));
    assert_eq!(again, id, "the same camera has the same identity");
    rig.listed(id);
    assert_eq!(
        reads(&port, id),
        Vec::<String>::new(),
        "no header was read again"
    );
    let plan = rig.ok("pick.plan", all);
    assert_eq!(
        (&plan["count"], &plan["offline"]),
        (&json!(2), &json!(0)),
        "{plan}"
    );
    let (_, rows) = rig.view(json!({"kind": "device", "device_id": DeviceKey(id)}));
    assert_eq!(
        rows.iter().filter(|row| row["picked"] == true).count(),
        2,
        "{rows:?}"
    );
}

/// A locked phone is listed locked and is not read; a refresh of it is `source-unavailable`; once
/// unlocked it is listed and read.
#[test]
#[slow]
fn device_source_a_locked_device_is_not_read_until_it_is_unlocked() {
    let (shots, hidden) = shots();
    let rig = Rig::new("locked", true);
    let port = rig.port();
    let mut phone = ScriptedDevice::phone("Anna's iPhone").locked();
    for shot in &shots {
        phone = phone.file(ScriptedFile::new(
            &format!("{FOLDER}/{}", shot.name),
            shot.bytes.clone(),
        ));
    }
    let _ = hidden;
    let id = port.connect(phone);
    let device = rig.device_when(id, |device| device["state"] == "locked");
    assert_eq!(device["device"]["kind"], "phone");
    let (code, _) = rig.refused(
        "index.refresh",
        json!({"source": {"kind": "device", "device_id": DeviceKey(id)}}),
    );
    assert_eq!(code, "source-unavailable");
    assert_eq!(reads(&port, id), Vec::<String>::new());

    port.unlock(id);
    let device = rig.listed(id);
    assert_eq!(device["files"], json!(shots.len()), "{device}");
    assert!(!reads(&port, id).is_empty());

    port.lock(id);
    rig.device_when(id, |device| device["state"] == "locked");
    wait_for("the locked device's root offline", || {
        database::device_root(&rig.index(), DeviceKey(id))
            .unwrap()
            .filter(|root| root.offline)
    });
}

/// A device without part reads is listed, its headers left pending with the reason, and none of
/// its files read.
#[test]
#[slow]
fn device_source_a_device_without_part_reads_lists_its_files_and_leaves_headers_pending() {
    let (shots, hidden) = shots();
    let rig = Rig::new("no-part-reads", true);
    let port = rig.port();
    let id = port.connect(camera("Old camera", &shots, &hidden).without_part_reads());
    let device = rig.listed(id);
    assert_eq!(
        (&device["files"], &device["part_reads"]),
        (&json!(shots.len()), &json!(false)),
        "{device}"
    );
    let started = rig.ok(
        "index.refresh",
        json!({"source": {"kind": "device", "device_id": DeviceKey(id)}}),
    );
    let job = rig.finished(&started["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    assert_eq!(
        job["result"]["headers_pending"],
        json!(crate::index::lane::NO_PART_READS),
        "{job}"
    );
    assert_eq!(job["result"]["hidden"], json!(hidden.len()), "{job}");
    let device_folder = DeviceLocator::new(DeviceKey(id), FOLDER)
        .unwrap()
        .to_stored();
    assert!(
        rig.rows(&device_folder)
            .iter()
            .all(|row| row[4] == Sql::Text("pending".into()))
    );
    assert_eq!(reads(&port, id), Vec::<String>::new());
}

/// `device.list` answers the link a device negotiated, and whether it is slower than a better cable
/// would make it; a device whose platform does not say has none.
#[test]
#[slow]
fn device_source_a_device_answers_its_link_and_whether_it_is_slow() {
    let rig = Rig::new("link", true);
    let port = rig.port();
    for (name, link, answered) in [
        (
            "Slow",
            Some((480, 0x0210)),
            json!({"mbit_per_s": 480, "slow": true}),
        ),
        (
            "Fast",
            Some((10_000, 0x0320)),
            json!({"mbit_per_s": 10_000, "slow": false}),
        ),
        ("Unknown", None, Value::Null),
    ] {
        let mut device = camera(name, &[], &[]);
        if let Some((mbit_per_s, usb_version)) = link {
            device = device.link(luxforge_devices::DeviceLink {
                mbit_per_s,
                usb_version,
                host_superspeed: true,
            });
        }
        let id = port.connect(device);
        let device = rig.listed(id);
        assert_eq!(device["link"], answered, "{device}");
    }
}

/// With `sources.devices` off, `device.list` answers the platform's support and no device, and
/// nothing starts the host's port or a thread for it, however the disk is asked about.
#[test]
#[slow]
fn device_source_the_flag_off_lists_no_device_and_starts_no_port() {
    let rig = Rig::new("flag-off", false);
    let list = rig.ok("device.list", json!({}));
    assert_eq!(
        list,
        json!({"supported": super::PLATFORM_SUPPORTED, "devices": []})
    );
    rig.ok("volume.list", json!({}));
    rig.ok("card.list", json!({}));
    assert_eq!(rig.starts.load(Ordering::SeqCst), 0);
    assert!(
        rig.port.lock().unwrap().is_none(),
        "no port, so no device thread"
    );
}

/// Through the owner: a device's file is previewed on the device worker, its tier then served from
/// the cache without asking the device again, its 100% region answered; once the device leaves,
/// the cached tier is still served and a tier not yet made is `source-unavailable`.
#[test]
#[slow]
fn device_previews_preview_read_and_region_of_a_device_file_through_the_owner() {
    let (shots, hidden) = shots();
    let rig = Rig::new("device-previews", true);
    let port = rig.port();
    let id = port.connect(camera("X100VI", &shots, &hidden));
    rig.listed(id);
    let started = rig.ok(
        "index.refresh",
        json!({"source": {"kind": "device", "device_id": DeviceKey(id)}}),
    );
    rig.finished(&started["job_id"]);
    let file_id = |name: &str| -> i64 {
        rig.index()
            .query_row(
                "SELECT id FROM files WHERE path = ?1",
                [place(id, name)],
                |row| row.get(0),
            )
            .unwrap()
    };
    let item = json!({"kind": "file", "file_id": file_id("IMG_0100.JPG")});
    let read = json!({"item": item, "tier": "loupe", "priority": "visible"});
    let queued = rig.ok("preview.read", read.clone());
    assert_eq!(queued["state"], "queued", "{queued}");
    let job = rig.finished(&queued["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    let served = port.requests(id).len();
    let ready = rig.ok("preview.read", read.clone());
    assert_eq!(ready["state"], "ready", "{ready}");
    assert_eq!(
        port.requests(id).len(),
        served,
        "the cached tier asks nothing"
    );

    let region = rig.ok(
        "preview.region",
        json!({"item": item, "rect": {"x": 10, "y": 10, "width": 64, "height": 48}}),
    );
    let job = rig.finished(&region["job_id"]);
    assert_eq!(job["status"], "ready", "{job}");
    assert_eq!(job["result"]["origin"], "embedded", "{job}");

    port.disconnect(id);
    rig.gone(id);
    let cached = rig.ok("preview.read", read);
    assert_eq!(cached["state"], "ready", "{cached}");
    let other = json!({"item": {"kind": "file", "file_id": file_id("DSC_0003.JPG")},
        "tier": "loupe", "priority": "visible"});
    let queued = rig.ok("preview.read", other);
    let job = rig.finished(&queued["job_id"]);
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["error"]["code"], "source-unavailable", "{job}");
}

/// A device's locator never reaches a file system call: everything that reads a file on disk takes
/// its path through `on_disk`, which refuses a locator; its stored text is no path.
#[test]
fn device_source_a_locator_cannot_reach_a_filesystem_open() {
    let key = DeviceKey(DeviceId::derive("scripted", "X100VI"));
    let place = FilePlace::Device(DeviceLocator::new(key, "DCIM/100TEST/DSC_0001.JPG").unwrap());
    let refused = place.on_disk("reading previews").unwrap_err();
    assert_eq!(refused.kind, crate::ErrorKind::UnsupportedInput);
    assert!(place.clone().into_disk("a merge").is_err());
    let stored = place.to_stored();
    assert!(!Path::new(&stored).is_absolute(), "{stored}");
    assert_eq!(FilePlace::from_stored(&stored), place);
}
