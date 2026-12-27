//! Developing picks on a connected camera or phone through the catalog owner, as clients call it
//! (`docs/design/connected-cameras.md`, "Developing picks"), driven by the scripted device port
//! (`luxforge_devices::scripted`): `pick.plan` placing them into events as the same files on disk,
//! with a `device` entry; `pick.develop` copying them byte for byte into dated folders by ranged
//! reads alone; `confirm_removable` refused for them; a disconnect mid-copy failing that pick and
//! the rest on the device, and a later Develop completing them; picks on a device not connected
//! offline; a RAW+JPEG pair copied together; `use_copies` precedence; `library.undo` keeping the
//! copies, which a Develop again reuses; a cancel mid-copy leaving no temporary file; and the
//! device's files "In the catalog" once copied. Every file is written in a scratch directory.
use super::super::{OwnerMessage, catalog::CatalogMessage};
use super::{Hold, LibraryMessage};
use crate::{
    HostConfig, ModuleRegistry,
    api::{ApiRequest, ApiResponse, ClientId, OwnerHandle},
    catalog_types::{DeviceKey, DeviceLocator},
    device_source::DevicePortStarter,
    flags::{LaunchFlags, SOURCES_DEVICES},
    library::{
        develop::develop_picks_tests::{Shot, photo},
        locate::Phase,
    },
};
use luxforge_devices::{
    DeviceId, MAX_READ,
    scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest},
};
use luxforge_test_macros::slow;
use luxforge_testbase::{Gate, wait_for};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The folder the scripted camera keeps its files in.
const FOLDER: &str = "DCIM/100TEST";
/// The scripted camera's name.
const CAMERA: &str = "X100VI";

/// One file of the scripted camera: its name, bytes and modification time in seconds.
#[derive(Clone)]
struct File {
    name: &'static str,
    bytes: Vec<u8>,
    modified_s: u64,
}

fn time(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

/// The bytes of a JPEG a camera wrote with `shot`'s EXIF, made in `scratch`.
fn jpeg(scratch: &Path, name: &str, shot: &Shot) -> Vec<u8> {
    let path = photo(&scratch.join(name), shot);
    fs::read(path).unwrap()
}

/// `bytes`, a JPEG, grown to `len` bytes after its scan, still ending with its EOI marker: a file
/// whose header reads as it did, long enough to need several device ranges and copy chunks.
fn padded(bytes: &mut Vec<u8>, len: usize) {
    bytes.resize(len - 2, 0);
    bytes.extend([0xff, 0xd9]);
}

/// Two frames on 12 Sep 2026 in Konstanz, one on 13 Sep and one with no capture time.
fn shots(scratch: &Path) -> Vec<File> {
    vec![
        File {
            name: "DSC_0001.JPG",
            bytes: jpeg(scratch, "DSC_0001.JPG", &Shot::at("2026:09:12 10:00:00")),
            modified_s: 1_789_200_001,
        },
        File {
            name: "DSC_0002.JPG",
            bytes: jpeg(scratch, "DSC_0002.JPG", &Shot::at("2026:09:12 10:05:00")),
            modified_s: 1_789_200_301,
        },
        File {
            name: "DSC_0003.JPG",
            bytes: jpeg(scratch, "DSC_0003.JPG", &Shot::at("2026:09:13 09:00:00")),
            modified_s: 1_789_282_801,
        },
        File {
            name: "DSC_0004.JPG",
            bytes: jpeg(scratch, "DSC_0004.JPG", &Shot::undated("3001299")),
            modified_s: 1_789_290_000,
        },
    ]
}

/// The scripted camera holding `files` under [`FOLDER`].
fn camera(files: &[File]) -> ScriptedDevice {
    ScriptedDevice::camera(CAMERA).files(files.iter().map(|file| {
        ScriptedFile::new(&format!("{FOLDER}/{}", file.name), file.bytes.clone())
            .dates(time(file.modified_s - 60), time(file.modified_s))
    }))
}

/// The same files on disk in `folder`, dated as the camera dates them.
fn on_disk(folder: &Path, files: &[File]) -> Vec<PathBuf> {
    fs::create_dir_all(folder).unwrap();
    files
        .iter()
        .map(|file| {
            let path = folder.join(file.name);
            fs::write(&path, &file.bytes).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(time(file.modified_s))
                .unwrap();
            path.canonicalize().unwrap()
        })
        .collect()
}

/// The device file `name`'s place, as a pick names it.
fn place(id: DeviceId, name: &str) -> String {
    DeviceLocator::new(DeviceKey(id), &format!("{FOLDER}/{name}"))
        .unwrap()
        .to_stored()
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Every file under `dir`, by path, with the SHA-256 of its bytes; none when it does not exist.
fn listing(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(listing(&path));
        } else {
            found.push((path.clone(), sha(&fs::read(&path).unwrap())));
        }
    }
    found.sort();
    found
}

/// The paths of the device's file `name` the device was asked to read, by offset and length.
fn reads(port: &ScriptedDevices, id: DeviceId, name: &str) -> Vec<(u64, u64)> {
    let path = format!("{FOLDER}/{name}");
    port.requests(id)
        .into_iter()
        .filter_map(|request| match request {
            ScriptedRequest::Read {
                path: read,
                offset,
                length,
            } if read == path => Some((offset, length)),
            _ => None,
        })
        .collect()
}

/// That the device received nothing but listings and ranged reads within the port's bound.
fn only_lists_and_reads(port: &ScriptedDevices, id: DeviceId) {
    for request in port.requests(id) {
        match request {
            ScriptedRequest::List => {}
            ScriptedRequest::Read { length, .. } => assert!(length <= MAX_READ, "{length}"),
            other => panic!("the device was sent {other:?}"),
        }
    }
}

/// The report row of the pick named `name`.
fn row<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["developed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"].as_str().unwrap().ends_with(name))
        .unwrap_or_else(|| panic!("{name} was not developed: {report}"))
}

/// The failure row of the pick named `name`.
fn failed<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["failed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"].as_str().unwrap().ends_with(name))
        .unwrap_or_else(|| panic!("{name} did not fail: {report}"))
}

/// An owner over a catalog in a scratch directory, with `sources.devices` on, the scripted port its
/// host hands it, and, when `configured`, preferences and a Pictures folder in the directory, so
/// the originals folder is `dir/Pictures/Luxforge`.
struct Rig {
    dir: PathBuf,
    owner: Option<(OwnerHandle, JoinHandle<()>)>,
    client: ClientId,
    port: Arc<Mutex<Option<Arc<ScriptedDevices>>>>,
}

impl Rig {
    fn new(name: &str, configured: bool) -> Self {
        let dir = luxforge_testbase::paths::temp_dir(&format!("device-develop-{name}"))
            .canonicalize()
            .unwrap();
        let port: Arc<Mutex<Option<Arc<ScriptedDevices>>>> = Arc::default();
        let starter = {
            let port = port.clone();
            DevicePortStarter::new(move |events| {
                let scripted = Arc::new(ScriptedDevices::new(events));
                *port.lock().unwrap() = Some(scripted.clone());
                scripted
            })
        };
        let host = HostConfig {
            launch_flags: LaunchFlags::resolve(None, &[(SOURCES_DEVICES, json!(true), "test")]),
            devices: Some(starter),
            preferences_dir: configured.then(|| dir.join("config")),
            pictures_dir: configured.then(|| dir.join("Pictures")),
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
        }
    }

    fn owner(&self) -> &OwnerHandle {
        &self.owner.as_ref().unwrap().0
    }

    fn call(&self, method: &str, params: Value) -> ApiResponse {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.owner()
            .call(
                self.client,
                ApiRequest {
                    id: format!("{method}-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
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

    /// The scripted port, started by asking about the devices.
    fn port(&self) -> Arc<ScriptedDevices> {
        self.ok("device.list", json!({}));
        self.port.lock().unwrap().clone().expect("the port started")
    }

    /// Connect `device` and wait until its listing, headers included, has ended.
    fn connect(&self, port: &ScriptedDevices, device: ScriptedDevice) -> DeviceId {
        let id = port.connect(device);
        let key = DeviceKey(id).to_string();
        wait_for("the device listed", || {
            let list = self.ok("device.list", json!({}));
            list["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|device| device["device"]["id"] == json!(key))
                .filter(|device| device["state"] == "ready")
                .map(|_| ())
        });
        id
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

    fn settle(&self, job: &Value) -> Value {
        wait_for("a job to settle", || {
            let read = self.ok("job.read", json!({"job_id": job}));
            (!matches!(read["status"].as_str(), Some("queued" | "running"))).then_some(read)
        })
    }

    fn mutation(request_id: &str) -> Value {
        json!({"request_id": request_id, "actor": "device-develop"})
    }

    fn pick(&self, places: &[String], request_id: &str) {
        let answer = self.ok(
            "pick.set",
            json!({"targets": {"kind": "paths", "paths": places}, "picked": true,
                   "mutation": Self::mutation(request_id)}),
        );
        assert_eq!(answer["outcome"], "applied", "{answer}");
    }

    fn picks(&self) -> Vec<String> {
        let mut picks: Vec<String> = self.ok("pick.list", json!({}))["picks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pick| pick["path"].as_str().unwrap().to_owned())
            .collect();
        picks.sort();
        picks
    }

    fn plan(&self, places: &[String]) -> Value {
        self.ok(
            "pick.plan",
            json!({"targets": {"kind": "paths", "paths": places}}),
        )
    }

    /// Start a Develop of `places` into the plan's folders with `options`.
    fn develop(&self, request_id: &str, places: &[String], options: Value) -> ApiResponse {
        let mut params = json!({"targets": {"kind": "paths", "paths": places}, "into": [],
                                "mutation": Self::mutation(request_id)});
        for (key, value) in options.as_object().unwrap() {
            params[key] = value.clone();
        }
        self.call("pick.develop", params)
    }

    /// Develop and wait for the job, answering the job as `job.read` reads it.
    fn developed(&self, request_id: &str, places: &[String], options: Value) -> Value {
        let response = self.develop(request_id, places, options);
        assert!(response.error.is_none(), "{:?}", response.error);
        self.settle(&response.result.unwrap()["job_id"])
    }

    fn originals(&self) -> PathBuf {
        self.dir.join("Pictures").join("Luxforge")
    }

    fn photographs(&self) -> u64 {
        self.ok("catalog.info", json!({}))["counts"]["photographs"]
            .as_u64()
            .unwrap()
    }

    fn post(&self, message: LibraryMessage) {
        self.owner()
            .sender
            .send(OwnerMessage::Catalog(CatalogMessage::Library(message)))
            .unwrap();
    }

    /// Hold every library job dispatched from now on at the `nth` time it reaches `phase`.
    fn hold_at(&self, phase: Phase, nth: usize) -> Arc<Gate> {
        let gate = Arc::new(Gate::new());
        gate.shut();
        let held = gate.clone();
        let reached = Mutex::new(0);
        let hold: Hold = Arc::new(move |at| {
            if at == phase {
                let mut count = reached.lock().unwrap();
                *count += 1;
                if *count == nth {
                    drop(count);
                    held.pass();
                }
            }
        });
        self.post(LibraryMessage::Hold(Some(hold)));
        gate
    }

    fn release_holds(&self) {
        self.post(LibraryMessage::Hold(None));
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some((owner, join)) = self.owner.take() {
            owner.stop();
            join.join().unwrap();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The events of a plan as a person reads them, without their identities and removable picks.
fn events(plan: &Value) -> Vec<Value> {
    plan["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| {
            let mut event = event.clone();
            let object = event.as_object_mut().unwrap();
            object.remove("event_id");
            object.remove("removable");
            event
        })
        .collect()
}

/// The removable entries of every event of a plan.
fn removable(plan: &Value) -> Vec<Value> {
    plan["events"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|event| event["removable"].as_array().cloned().unwrap_or_default())
        .collect()
}

/// `pick.plan` places a camera's picks into the events, days and undated counts the same files on
/// disk are planned into, with one `device` entry per event naming the camera, its picks' bytes and
/// the dated folders copying them fills; nothing on the device is read to plan them.
#[test]
#[slow]
fn device_develop_plans_device_picks_into_the_events_of_the_same_files_on_disk() {
    let rig = Rig::new("plan", true);
    let files = shots(&rig.dir.join("scratch"));
    let disk = on_disk(&rig.dir.join("photos").join("100TEST"), &files);
    let added = rig.ok(
        "index.add-folder",
        json!({"path": rig.dir.join("photos"), "mutation": Rig::mutation("add")}),
    );
    rig.settle(&added["job_id"]);
    let port = rig.port();
    let id = rig.connect(&port, camera(&files));
    let places: Vec<String> = files.iter().map(|file| place(id, file.name)).collect();
    rig.pick(&places, "pick-device");
    let read_before = port.requests(id).len();

    let device_plan = rig.plan(&places);
    let disk_plan = rig.plan(
        &disk
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
    );
    assert_eq!(events(&device_plan), events(&disk_plan), "{device_plan}");
    assert_eq!(
        (&device_plan["count"], &device_plan["offline"]),
        (&json!(4), &json!(0)),
        "{device_plan}"
    );
    assert!(
        device_plan["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["undated"] == 1),
        "{device_plan}"
    );
    assert!(removable(&disk_plan).is_empty(), "{disk_plan}");
    let entries = removable(&device_plan);
    let originals = rig.originals();
    for entry in &entries {
        assert_eq!(entry["kind"], "device", "{entry}");
        assert_eq!(entry["label"], CAMERA, "{entry}");
        assert_eq!(
            entry["volume_id"],
            json!(DeviceKey(id).volume_id()),
            "{entry}"
        );
        // The same files sit in an indexed folder, by name and length.
        assert_eq!(entry["with_copy"], entry["count"], "{entry}");
    }
    let count: u64 = entries.iter().map(|e| e["count"].as_u64().unwrap()).sum();
    assert_eq!(count, 4);
    let bytes: u64 = entries.iter().map(|e| e["bytes"].as_u64().unwrap()).sum();
    assert_eq!(
        bytes,
        files
            .iter()
            .map(|file| file.bytes.len() as u64)
            .sum::<u64>()
    );
    let mut folders: Vec<Value> = entries
        .iter()
        .flat_map(|e| e["copy_to"].as_array().cloned().unwrap())
        .collect();
    folders.sort_by_key(|folder| folder.as_str().unwrap().to_owned());
    folders.dedup();
    assert_eq!(
        folders,
        [
            json!(originals.join("2026").join("2026-09-12")),
            json!(originals.join("2026").join("2026-09-13")),
            json!(originals.join("Undated")),
        ]
    );
    assert_eq!(
        port.requests(id).len(),
        read_before,
        "planning reads nothing"
    );
}

/// `pick.develop` refuses a camera's picks unless they are copied: with nothing, or with
/// `confirm_removable` alone, it is `conflict` naming the camera and saying its photographs are
/// copied; `copy_to_originals` with no originals folder is `not-ready`.
#[test]
#[slow]
fn device_develop_refuses_confirm_removable_alone_for_device_picks() {
    let rig = Rig::new("refused", true);
    let files = shots(&rig.dir.join("scratch"));
    let port = rig.port();
    let id = rig.connect(&port, camera(&files[..1]));
    let places = vec![place(id, files[0].name)];
    rig.pick(&places, "pick-refused");
    for (request, options) in [
        ("plain", json!({})),
        ("confirmed", json!({"confirm_removable": true})),
    ] {
        let error = rig
            .develop(request, &places, options)
            .error
            .expect("device picks are refused");
        assert_eq!(error.code, "conflict", "{}", error.message);
        assert!(error.message.contains(CAMERA), "{}", error.message);
        assert!(
            error.message.contains("must be copied"),
            "{}",
            error.message
        );
        let data = error.data.unwrap();
        assert_eq!(
            (&data["kind"], &data["count"]),
            (&json!("device"), &json!(1))
        );
    }
    assert!(!rig.originals().exists(), "a refusal copies nothing");
    assert_eq!(rig.picks(), places);

    let bare = Rig::new("refused-bare", false);
    let port = bare.port();
    let id = bare.connect(&port, camera(&files[..1]));
    let places = vec![place(id, files[0].name)];
    bare.pick(&places, "pick-bare");
    let error = bare
        .develop("nowhere", &places, json!({"copy_to_originals": true}))
        .error
        .expect("no originals folder");
    assert_eq!(error.code, "not-ready", "{}", error.message);
}

/// With `copy_to_originals` a camera's picks are copied byte for byte into
/// `<originals>/<YYYY>/<YYYY-MM-DD>` and `<originals>/Undated` with the camera's modification times,
/// each photograph names its copy and `copied_to` answers it, the picks are cleared, the device
/// received nothing but listings and bounded ranged reads, its files show "In the catalog", and the
/// catalog's format is unchanged.
#[test]
#[slow]
fn device_develop_copies_device_picks_into_dated_folders_by_ranged_reads() {
    let rig = Rig::new("copy", true);
    let files = shots(&rig.dir.join("scratch"));
    let port = rig.port();
    let id = rig.connect(&port, camera(&files));
    let places: Vec<String> = files.iter().map(|file| place(id, file.name)).collect();
    rig.pick(&places, "pick-copy");

    let job = rig.developed("copy", &places, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let originals = rig.originals();
    let folders = [
        originals.join("2026").join("2026-09-12"),
        originals.join("2026").join("2026-09-12"),
        originals.join("2026").join("2026-09-13"),
        originals.join("Undated"),
    ];
    for (file, folder) in files.iter().zip(&folders) {
        let copy = folder.join(file.name);
        assert_eq!(
            sha(&fs::read(&copy).unwrap()),
            sha(&file.bytes),
            "{}",
            file.name
        );
        assert_eq!(
            copy.metadata().unwrap().modified().unwrap(),
            time(file.modified_s)
        );
        let developed = row(report, file.name);
        assert_eq!(developed["path"], json!(place(id, file.name)));
        assert_eq!(developed["copied_to"], json!(copy));
        assert_eq!(developed["outcome"], "created");
        let asset =
            rig.ok("asset.state", json!({"asset_id": developed["asset_id"]}))["asset"].clone();
        assert_eq!(
            asset["locator"],
            json!(copy),
            "the photograph names the copy"
        );
        assert_eq!(asset["fingerprint"], json!(sha(&file.bytes)));
    }
    assert_eq!(listing(&originals).len(), files.len(), "the copies alone");
    assert!(rig.picks().is_empty());
    only_lists_and_reads(&port, id);
    for file in &files {
        // Each file is read once, from its first byte, in one range: they are under 4 MiB.
        assert_eq!(
            reads(&port, id, file.name).last(),
            Some(&(0, file.bytes.len() as u64)),
            "{}",
            file.name
        );
    }

    let view = rig.ok(
        "browse.view",
        json!({"source": {"kind": "device", "device_id": DeviceKey(id)}}),
    );
    assert_eq!(
        (&view["count"], &view["in_catalog"]),
        (&json!(4), &json!(4)),
        "{view}"
    );
    let rows = rig.ok("browse.rows", json!({"from": 0, "count": 4}));
    for shown in rows["rows"].as_array().unwrap() {
        let name = shown["file_name"].as_str().unwrap();
        assert_eq!(
            shown["developed_as"],
            row(report, name)["asset_id"],
            "{name}"
        );
    }
    let info = rig.ok("catalog.info", json!({}));
    assert_eq!(info["format"], json!(2), "{info}");
    assert_eq!(crate::CATALOG_FORMAT, 2);
}

/// A camera unplugged while the second of three picks is read fails that pick
/// `source-unavailable`, keeps it picked and leaves no partial or temporary file; the first stays
/// developed, and the third fails the same way without the device being asked for it. Plugged in
/// again, a Develop of the remaining picks completes them.
#[test]
#[slow]
fn device_develop_a_disconnect_mid_copy_fails_that_pick_and_a_later_develop_completes_it() {
    let rig = Rig::new("disconnect", true);
    let mut files: Vec<File> = shots(&rig.dir.join("scratch"))
        .into_iter()
        .take(3)
        .collect();
    // Past one device range, cut in its second: beyond anything its header's read reaches.
    padded(&mut files[1].bytes, MAX_READ as usize + 100_000);
    let port = rig.port();
    let cut = format!("{FOLDER}/{}", files[1].name);
    let id = rig.connect(&port, camera(&files).disconnect_at(&cut, MAX_READ + 1000));
    let places: Vec<String> = files.iter().map(|file| place(id, file.name)).collect();
    rig.pick(&places, "pick-cut");
    let third_before = reads(&port, id, files[2].name).len();

    let job = rig.developed("cut", &places, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["developed"].as_array().unwrap().len(), 1, "{report}");
    let first = row(report, files[0].name);
    assert_eq!(first["outcome"], "created");
    for file in &files[1..] {
        let failure = failed(report, file.name);
        assert_eq!(failure["code"], "source-unavailable", "{failure}");
        assert!(
            failure["message"].as_str().unwrap().contains(CAMERA),
            "{failure}"
        );
    }
    assert_eq!(
        reads(&port, id, files[2].name).len(),
        third_before,
        "the third pick did not wait on the device"
    );
    // The first range of the cut file arrived; the device left in its second.
    let cut_reads = reads(&port, id, files[1].name);
    assert!(
        cut_reads.ends_with(&[
            (0, MAX_READ),
            (MAX_READ, files[1].bytes.len() as u64 - MAX_READ)
        ]),
        "{cut_reads:?}"
    );
    let originals = rig.originals();
    let copies: Vec<PathBuf> = listing(&originals)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(
        copies,
        [PathBuf::from(first["copied_to"].as_str().unwrap())],
        "no partial or temporary file"
    );
    assert_eq!(rig.photographs(), 1);
    let mut remaining = places[1..].to_vec();
    remaining.sort();
    assert_eq!(rig.picks(), remaining);
    rig.gone(id);

    let again = rig.connect(&port, camera(&files));
    assert_eq!(again, id, "the same camera");
    let job = rig.developed("again", &places[1..], json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    for file in &files[1..] {
        let copy = PathBuf::from(row(report, file.name)["copied_to"].as_str().unwrap());
        assert_eq!(sha(&fs::read(copy).unwrap()), sha(&file.bytes));
    }
    assert_eq!(listing(&originals).len(), 3);
    assert_eq!(rig.photographs(), 3);
    assert!(rig.picks().is_empty());
}

/// Picks on a camera that is not connected are the plan's offline picks, outside its copyable
/// counts, and a Develop fails them `source-unavailable`, leaving them picked.
#[test]
#[slow]
fn device_develop_picks_on_an_unconnected_device_are_offline_and_stay_picked() {
    let rig = Rig::new("offline", true);
    let files: Vec<File> = shots(&rig.dir.join("scratch"))
        .into_iter()
        .take(2)
        .collect();
    let port = rig.port();
    let id = rig.connect(&port, camera(&files));
    let places: Vec<String> = files.iter().map(|file| place(id, file.name)).collect();
    rig.pick(&places, "pick-offline");
    port.disconnect(id);
    rig.gone(id);

    let plan = rig.plan(&places);
    assert_eq!(
        (&plan["count"], &plan["offline"]),
        (&json!(2), &json!(2)),
        "{plan}"
    );
    assert!(removable(&plan).is_empty(), "{plan}");
    let job = rig.developed("offline", &places, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["developed"], json!([]), "{report}");
    for file in &files {
        let failure = failed(report, file.name);
        assert_eq!(failure["code"], "source-unavailable", "{failure}");
        assert!(
            failure["message"].as_str().unwrap().contains(CAMERA),
            "{failure}"
        );
    }
    let mut picked = places.clone();
    picked.sort();
    assert_eq!(rig.picks(), picked);
    assert!(listing(&rig.originals()).is_empty());
}

/// A RAW file on a camera picked with the camera's JPEG beside it is planned with both files'
/// bytes and copies both into its dated folder; the catalog develops the RAW file.
#[test]
#[slow]
fn device_develop_copies_a_raw_and_jpeg_pair_together() {
    use crate::merge::hdr::hdr_bracket::{Bracket, BracketSpec};
    luxforge_raw::admit_test_cameras();
    let rig = Rig::new("pair", true);
    let bracket = Bracket::new(&BracketSpec {
        frames: 2,
        noise: false,
        ..BracketSpec::default()
    });
    let files = vec![
        File {
            name: "LXF_0001.DNG",
            bytes: bracket.dng(0),
            modified_s: 1_782_072_930,
        },
        File {
            name: "LXF_0001.JPG",
            // The JPEG the camera wrote beside it, at the same second.
            bytes: jpeg(
                &rig.dir.join("scratch"),
                "LXF_0001.JPG",
                &Shot::at("2026:06:21 20:15:30"),
            ),
            modified_s: 1_782_072_930,
        },
    ];
    let port = rig.port();
    let id = rig.connect(&port, camera(&files));
    let raw = vec![place(id, files[0].name)];
    rig.pick(&raw, "pick-pair");
    let plan = rig.plan(&raw);
    let entries = removable(&plan);
    assert_eq!(entries.len(), 1, "{plan}");
    assert_eq!(
        entries[0]["bytes"],
        json!(files.iter().map(|f| f.bytes.len() as u64).sum::<u64>()),
        "{plan}"
    );

    let job = rig.developed("pair", &raw, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let developed = row(report, files[0].name);
    let copy = PathBuf::from(developed["copied_to"].as_str().unwrap());
    let folder = copy.parent().unwrap().to_path_buf();
    for file in &files {
        assert_eq!(
            sha(&fs::read(folder.join(file.name)).unwrap()),
            sha(&file.bytes),
            "{}",
            file.name
        );
    }
    assert_eq!(listing(&rig.originals()).len(), 2);
    let asset = rig.ok("asset.state", json!({"asset_id": developed["asset_id"]}))["asset"].clone();
    assert_eq!(asset["locator"], json!(copy), "the RAW file is developed");
    assert_eq!(rig.photographs(), 1);
    only_lists_and_reads(&port, id);
}

/// With `use_copies`, a camera's pick whose bytes are already in an indexed folder is read from
/// the camera to fingerprint it, then developed from that copy, writing nothing; the other pick is
/// copied.
#[test]
#[slow]
fn device_develop_use_copies_develops_from_an_indexed_copy_writing_nothing() {
    let rig = Rig::new("use-copies", true);
    let files: Vec<File> = shots(&rig.dir.join("scratch"))
        .into_iter()
        .take(2)
        .collect();
    let dumps = on_disk(&rig.dir.join("dumps"), &files[..1]);
    let added = rig.ok(
        "index.add-folder",
        json!({"path": rig.dir.join("dumps"), "mutation": Rig::mutation("add")}),
    );
    rig.settle(&added["job_id"]);
    let port = rig.port();
    let id = rig.connect(&port, camera(&files));
    let places: Vec<String> = files.iter().map(|file| place(id, file.name)).collect();
    rig.pick(&places, "pick-use");
    let plan = rig.plan(&places);
    let with_copy: u64 = removable(&plan)
        .iter()
        .map(|entry| entry["with_copy"].as_u64().unwrap())
        .sum();
    assert_eq!(with_copy, 1, "{plan}");

    let job = rig.developed(
        "use",
        &places,
        json!({"use_copies": true, "copy_to_originals": true}),
    );
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let used = row(report, files[0].name);
    assert_eq!(used["used"], json!(dumps[0]), "{report}");
    assert!(used.get("copied_to").is_none(), "{report}");
    let asset = rig.ok("asset.state", json!({"asset_id": used["asset_id"]}))["asset"].clone();
    assert_eq!(asset["locator"], json!(dumps[0]));
    assert!(
        !reads(&port, id, files[0].name).is_empty(),
        "the camera's file was read to fingerprint it"
    );
    let copied = row(report, files[1].name);
    assert!(copied["copied_to"].is_string(), "{report}");
    assert_eq!(listing(&rig.originals()).len(), 1, "only the other pick");
}

/// `library.undo` of a Develop from a camera sends its photographs back and picks the camera's
/// files again, keeping the copies; a Develop again reads the camera's file to fingerprint it and
/// reuses the copy rather than writing a second.
#[test]
#[slow]
fn device_develop_undo_restores_device_picks_and_a_develop_again_reuses_the_copies() {
    let rig = Rig::new("undo", true);
    let files: Vec<File> = shots(&rig.dir.join("scratch"))
        .into_iter()
        .take(1)
        .collect();
    let port = rig.port();
    let id = rig.connect(&port, camera(&files));
    let places = vec![place(id, files[0].name)];
    rig.pick(&places, "pick-undo");
    let job = rig.developed("first", &places, json!({"copy_to_originals": true}));
    let copy = PathBuf::from(
        row(&job["result"], files[0].name)["copied_to"]
            .as_str()
            .unwrap(),
    );
    let modified = copy.metadata().unwrap().modified().unwrap();
    let undone = rig.ok("library.undo", json!({"mutation": Rig::mutation("undo")}));
    assert_eq!(undone["outcome"], "applied", "{undone}");
    assert_eq!(rig.photographs(), 0);
    assert_eq!(rig.picks(), places, "the camera's file is picked again");
    assert!(copy.is_file(), "the copy is kept");

    let read_before = reads(&port, id, files[0].name).len();
    let job = rig.developed("again", &places, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(row(report, files[0].name)["copied_to"], json!(copy));
    assert_eq!(copy.metadata().unwrap().modified().unwrap(), modified);
    assert_eq!(listing(&rig.originals()).len(), 1, "no second file");
    assert_eq!(
        reads(&port, id, files[0].name).len(),
        read_before + 1,
        "read again, once, to fingerprint it"
    );
    assert_eq!(rig.photographs(), 1);
}

/// A Develop cancelled while a camera's pick is being written to the originals folder leaves no
/// temporary file and keeps the pick.
#[test]
#[slow]
fn device_develop_cancelled_mid_copy_leaves_no_temporary_file() {
    let rig = Rig::new("cancel", true);
    let mut files: Vec<File> = shots(&rig.dir.join("scratch"))
        .into_iter()
        .take(1)
        .collect();
    // Past two chunks, so the copy is held between them, and past one device range.
    padded(
        &mut files[0].bytes,
        MAX_READ as usize + 2 * crate::library::locate::CHUNK,
    );
    let port = rig.port();
    let id = rig.connect(&port, camera(&files));
    let places = vec![place(id, files[0].name)];
    rig.pick(&places, "pick-cancel");
    let gate = rig.hold_at(Phase::Copying, 2);
    let started = rig
        .develop("cancel", &places, json!({"copy_to_originals": true}))
        .result
        .unwrap();
    let job = &started["job_id"];
    gate.wait_reached(1, "the second chunk");
    let dated = rig.originals().join("2026").join("2026-09-12");
    let writing = listing(&dated);
    assert_eq!(writing.len(), 1, "the temporary file is being written");
    assert!(
        writing[0]
            .0
            .to_string_lossy()
            .ends_with(".luxforge-partial"),
        "{writing:?}"
    );
    rig.ok("job.cancel", json!({"job_id": job}));
    gate.open();
    let settled = rig.settle(job);
    rig.release_holds();
    assert_eq!(settled["status"], "cancelled", "{settled}");
    assert_eq!(listing(&rig.originals()), [], "no temporary file is left");
    assert_eq!(rig.photographs(), 0);
    assert_eq!(rig.picks(), places);
    // Read in two bounded ranges.
    let read = reads(&port, id, files[0].name);
    assert!(
        read.ends_with(&[
            (0, MAX_READ),
            (MAX_READ, files[0].bytes.len() as u64 - MAX_READ)
        ]),
        "{read:?}"
    );
}

/// How many times the device was asked to download its file `name` whole.
fn downloads(port: &ScriptedDevices, id: DeviceId, name: &str) -> usize {
    let path = format!("{FOLDER}/{name}");
    port.requests(id)
        .into_iter()
        .filter(|request| {
            matches!(request, ScriptedRequest::Download { path: fetched } if *fetched == path)
        })
        .count()
}

/// That the device received nothing but listings and whole-file downloads.
fn only_lists_and_downloads(port: &ScriptedDevices, id: DeviceId) {
    for request in port.requests(id) {
        match request {
            ScriptedRequest::List | ScriptedRequest::Download { .. } => {}
            other => panic!("the device was sent {other:?}"),
        }
    }
}

impl Rig {
    /// The device spool's folder in the catalog's index folder.
    fn spool(&self) -> PathBuf {
        crate::index_dir(&self.dir.join("catalog.sqlite"))
            .join("devices")
            .join("spool")
    }
}

/// A camera that answers no part reads is developed all the same, slower: each pick is fetched
/// whole into the device spool and copied from there, byte for byte, named and dated as the
/// camera's file, `copied_to` answering the copy; the device received nothing but listings and one
/// download a file.
#[test]
#[slow]
fn device_develop_a_device_without_part_reads_copies_whole_files_through_the_spool() {
    let rig = Rig::new("whole", true);
    let files = shots(&rig.dir.join("scratch"));
    let port = rig.port();
    let id = rig.connect(&port, camera(&files).without_part_reads());
    let places: Vec<String> = files.iter().map(|file| place(id, file.name)).collect();
    rig.pick(&places, "pick-whole");

    let job = rig.developed("whole", &places, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let originals = rig.originals();
    let folders = [
        originals.join("2026").join("2026-09-12"),
        originals.join("2026").join("2026-09-12"),
        originals.join("2026").join("2026-09-13"),
        originals.join("Undated"),
    ];
    for (file, folder) in files.iter().zip(&folders) {
        let copy = folder.join(file.name);
        assert_eq!(
            sha(&fs::read(&copy).unwrap()),
            sha(&file.bytes),
            "{}",
            file.name
        );
        assert_eq!(
            copy.metadata().unwrap().modified().unwrap(),
            time(file.modified_s),
            "{}",
            file.name
        );
        let developed = row(report, file.name);
        assert_eq!(developed["copied_to"], json!(copy));
        assert_eq!(developed["outcome"], "created");
        assert_eq!(downloads(&port, id, file.name), 1, "{}", file.name);
    }
    assert_eq!(listing(&originals).len(), files.len(), "the copies alone");
    assert!(rig.picks().is_empty());
    only_lists_and_downloads(&port, id);
}

/// A camera without part reads unplugged while a pick's file is fetched whole fails that pick and
/// the next `source-unavailable`, keeping them picked, and leaves no partial file in the originals
/// folder or the spool.
#[test]
#[slow]
fn device_develop_a_disconnect_during_a_whole_file_fetch_fails_the_pick_and_leaves_nothing() {
    let rig = Rig::new("whole-cut", true);
    let mut files: Vec<File> = shots(&rig.dir.join("scratch"))
        .into_iter()
        .take(3)
        .collect();
    // Several download chunks long, cut in the middle.
    padded(&mut files[1].bytes, 400_000);
    let port = rig.port();
    let cut = format!("{FOLDER}/{}", files[1].name);
    let id = rig.connect(
        &port,
        camera(&files)
            .without_part_reads()
            .disconnect_at(&cut, 200_000),
    );
    let places: Vec<String> = files.iter().map(|file| place(id, file.name)).collect();
    rig.pick(&places, "pick-whole-cut");

    let job = rig.developed("whole-cut", &places, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["developed"].as_array().unwrap().len(), 1, "{report}");
    let first = row(report, files[0].name);
    for file in &files[1..] {
        let failure = failed(report, file.name);
        assert_eq!(failure["code"], "source-unavailable", "{failure}");
        assert!(
            failure["message"].as_str().unwrap().contains(CAMERA),
            "{failure}"
        );
    }
    let copies: Vec<PathBuf> = listing(&rig.originals())
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(
        copies,
        [PathBuf::from(first["copied_to"].as_str().unwrap())],
        "no partial file in the originals folder"
    );
    let spooled = listing(&rig.spool());
    assert_eq!(
        spooled.len(),
        1,
        "only the first file is spooled: {spooled:?}"
    );
    assert_eq!(spooled[0].1, sha(&files[0].bytes));
    let mut remaining = places[1..].to_vec();
    remaining.sort();
    assert_eq!(rig.picks(), remaining);
}

/// A pick of a camera without part reads whose file the spool already holds is copied from it
/// without asking the device anything.
#[test]
#[slow]
fn device_develop_a_file_the_spool_holds_is_copied_without_a_device_request() {
    let rig = Rig::new("whole-held", true);
    let files: Vec<File> = shots(&rig.dir.join("scratch"))
        .into_iter()
        .take(1)
        .collect();
    let port = rig.port();
    let id = rig.connect(&port, camera(&files).without_part_reads());
    let places = vec![place(id, files[0].name)];
    rig.pick(&places, "pick-held");
    let job = rig.developed("held-first", &places, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let copy = PathBuf::from(
        row(&job["result"], files[0].name)["copied_to"]
            .as_str()
            .unwrap(),
    );
    let undone = rig.ok(
        "library.undo",
        json!({"mutation": Rig::mutation("undo-held")}),
    );
    assert_eq!(undone["outcome"], "applied", "{undone}");
    assert_eq!(rig.picks(), places);

    let asked = port.requests(id).len();
    let job = rig.developed("held-again", &places, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    assert_eq!(row(report, files[0].name)["copied_to"], json!(copy));
    assert_eq!(
        port.requests(id).len(),
        asked,
        "the spooled file is read without asking the device"
    );
    assert_eq!(sha(&fs::read(&copy).unwrap()), sha(&files[0].bytes));
    only_lists_and_downloads(&port, id);
}
