//! The `connected-camera` smoke scenario: a camera connected by cable, from Select's Cameras and
//! cards to Develop, in the real editor at 1440 × 900 (`docs/design/connected-cameras.md`).
//!
//! No hardware is involved. The run generates real JPEGs (`generate-catalog --images 120`) and
//! writes a device fixture (`generated/devices.json`) naming a camera, X100VI, whose
//! `DCIM/100_FUJI` holds the first [`FILES`] JPEGs of the generated card's first folder and
//! [`HIDDEN`] videos Luxforge does not read. The editor is launched with `--evidence-devices` on
//! that fixture: the core's own scripted device port stands in for the platform's and
//! `sources.devices` is on, for this evidence launch alone; evidence steps connect and disconnect
//! the camera. Over a pristine copy of the run's empty catalog, with the same scripted camera
//! behind its own owner, the run asks the core for the answers the frames are checked against
//! (`connected-camera-expected.json`): `device.list` once the camera is listed, the camera's view
//! after `index.refresh` and its rows, and `pick.plan` of its first two files picked with
//! `generated/originals` as the originals folder.
//!
//! The frames, in [`plan`] order: the launch, Select over the empty catalog with no device; the
//! originals folder chosen through Settings › General's own control; the camera connected, its row
//! under Cameras and cards with its count and the connection notice offering it and saying that its
//! USB 2 cable is slow; the notice's
//! Browse, the camera's view, with its days and moments and the items it does not show; its first
//! frame clicked, Info placing it by the camera's name and folder; the loupe; the 100% focus
//! check; back to the grid and the first frame picked; the second frame clicked and picked;
//! Develop N's confirmation, saying the camera's sentence with no Leave choice; Develop, whose
//! copies in the run's originals folder are byte for byte the scripted files and which the
//! catalog names; `G` back to Select; the selection cleared and Copy all to folder…, its folder `generated/Backup` given by
//! the step in place of the native dialog, and its notice, every file and video there in the
//! camera's layout and the catalog unchanged; and the camera disconnected, its row gone, the view still
//! the camera's, its status line saying the camera is disconnected; then a second scripted camera,
//! X-T5, whose card is still being read: connected, its row and notice say how many photographs it
//! has so far and that its cable is slow, Browse views those, and Copy
//! all to folder… says the same while it waits for the rest. Every settled Select frame
//! records the owner's own `device.list` and the calls the scripted camera served: only listings,
//! ranged reads and thumbnails.
use crate::{
    develop_picks_smoke::{ask, listing, mutation, settle, sha, with_host},
    generate_catalog,
    scenario::{Checked, Checks, Frame, Launch, Plan, Run, Step, plan::only},
    smoke::Scenario,
    *,
};
use luxforge_core::{
    ClientId, EditorService, OwnerHandle,
    device_source::DevicePortStarter,
    flags::{LaunchFlags, SOURCES_DEVICES},
};
use luxforge_devices::{
    DeviceId,
    scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile},
};
use luxforge_evidence::{self as script, DevelopStep, DeviceStep, NoticeButton, SelectStep};
use std::sync::{Arc, Mutex};

pub const SCENARIO: &str = "connected-camera";
/// What `reproduce.md` says the run does before it launches.
pub const NOTE: &str = "The run first generates real JPEGs with `cargo xtask generate-catalog \
    --images 120 --seed 1`, writes `generated/devices.json` naming a scripted camera, X100VI, \
    holding 24 of them in `DCIM/100_FUJI` and two videos, and makes an empty \
    `generated/catalog.sqlite`; it asks the core for the answers the frames are checked against \
    over a pristine copy with the same scripted camera behind its own owner \
    (`connected-camera-expected.json`), and launches the editor over that catalog with \
    `--catalog` and `--evidence-devices generated/devices.json`, which serves the scripted \
    camera in place of the platform's devices and turns `sources.devices` on for that launch; \
    after the run it reads the catalog the editor left and the originals folder \
    and `generated/Backup`, where the run copies everything (`connected-camera-after.json`).";
pub const GENERATED: &str = "generated";
pub const EXPECTED: &str = "connected-camera-expected.json";
pub const AFTER: &str = "connected-camera-after.json";
const FIXTURE: &str = "devices.json";
const SEED: u64 = 1;
const IMAGES: u32 = 120;
/// The camera, the folder of the generated card its files come from and the folder on it.
const CAMERA: &str = "X100VI";
const CARD_FOLDER: &str = "100NZ8_1";
const FOLDER: &str = "DCIM/100_FUJI";
/// A camera that has reported only its first files, its card still being read, and how many.
const GROWING: &str = "X-T5";
const SO_FAR: usize = 5;
/// What each camera's notice says of its cable, after its name: both are USB 3 cameras linked at
/// USB 2 speed.
const SLOW_LINK: &str = "is connected at USB 2 speed. A USB 3 cable plugged directly into this Mac \
    may copy several times faster.";
/// How many photographs the camera holds, and how many items Luxforge does not read.
const FILES: usize = 24;
const HIDDEN: usize = 2;
/// How many of the camera's first frames the run picks.
const PICKS: usize = 2;
/// The originals folder the run chooses, inside its own `generated` folder: never the person's.
const ORIGINALS: &str = "originals";
/// The folder everything on the camera is copied to, inside its own `generated` folder.
const COPIES: &str = "Backup";

/// The scripted camera's files: each file's place on the camera and where its bytes come from,
/// or none for a video of `length` zero bytes.
fn camera_files(generated: &Path) -> Result<Vec<(String, Option<PathBuf>)>> {
    let source = generated
        .join("source")
        .join("images")
        .join("card")
        .join("DCIM")
        .join(CARD_FOLDER)
        .canonicalize()?;
    let mut jpegs: Vec<PathBuf> = fs::read_dir(&source)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"))
        })
        .collect();
    jpegs.sort();
    ensure(
        jpegs.len() >= FILES,
        format!("The generated card holds {} JPEGs", jpegs.len()),
    )?;
    let mut files: Vec<(String, Option<PathBuf>)> = jpegs[..FILES]
        .iter()
        .enumerate()
        .map(|(at, path)| {
            (
                format!("{FOLDER}/DSCF{:04}.JPG", at + 1),
                Some(path.clone()),
            )
        })
        .collect();
    files.extend((0..HIDDEN).map(|at| (format!("{FOLDER}/DSCF{:04}.MOV", FILES + at + 1), None)));
    Ok(files)
}

/// The fixture the editor's `--evidence-devices` reads.
fn fixture(files: &[(String, Option<PathBuf>)]) -> Value {
    let files: Vec<Value> = files
        .iter()
        .map(|(path, source)| match source {
            Some(source) => json!({"path": path, "source": source}),
            None => json!({"path": path, "bytes": 4096}),
        })
        .collect();
    let link = json!({"mbit_per_s": 480, "usb_version": 0x0210, "host_superspeed": true});
    json!({"devices": [
        {"name": CAMERA, "kind": "camera", "link": link, "files": files},
        {"name": GROWING, "kind": "camera", "link": link, "reporting": SO_FAR, "files": files},
    ]})
}

/// The same camera as the fixture scripts it, for the run's own owner.
fn scripted(files: &[(String, Option<PathBuf>)]) -> Result<ScriptedDevice> {
    let mut camera = ScriptedDevice::camera(CAMERA);
    for (path, source) in files {
        let bytes = match source {
            Some(source) => fs::read(source)?,
            None => vec![0; 4096],
        };
        camera = camera.file(ScriptedFile::new(path, bytes));
    }
    Ok(camera)
}

/// The camera's identity, as the scripted port derives it from its name.
fn camera_id() -> String {
    luxforge_core::catalog_types::DeviceKey(DeviceId::derive("scripted", CAMERA)).to_hex()
}

/// Wait until `device.list` answers the camera listed and counted.
fn listed(owner: &OwnerHandle, client: ClientId) -> Result<Value> {
    let started = std::time::Instant::now();
    loop {
        let devices = ask(owner, client, "device.list", json!({}))?;
        let ready = devices["devices"].as_array().is_some_and(|devices| {
            devices.iter().any(|device| {
                device["device"]["id"] == camera_id()
                    && device["state"] == "ready"
                    && device["files"].is_u64()
            })
        });
        if ready {
            return Ok(devices);
        }
        ensure(
            started.elapsed() < std::time::Duration::from_secs(120),
            format!("The camera was not listed: {devices}"),
        )?;
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Make the photographs, the fixture and the empty catalog, and ask the core for its answers over
/// a pristine copy with the same scripted camera.
fn make(generated: &Path) -> Result<Value> {
    generate_catalog::run(
        &generated.join("source"),
        &generate_catalog::Options {
            seed: SEED,
            files: None,
            assets: None,
            images: Some(IMAGES),
        },
    )?;
    let files = camera_files(generated)?;
    write_json(&generated.join(FIXTURE), &fixture(&files))?;
    let catalog = generated.join(generate_catalog::CATALOG);
    drop(EditorService::open(&catalog).map_err(|error| format!("a new catalog: {error}"))?);
    let scratch = std::env::temp_dir().join(format!(
        "luxforge-connected-camera-expected-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch)?;
    fs::copy(&catalog, scratch.join(generate_catalog::CATALOG))?;
    let originals = generated.canonicalize()?.join(ORIGINALS);
    let slot: Arc<Mutex<Option<Arc<ScriptedDevices>>>> = Arc::default();
    let starter = {
        let slot = slot.clone();
        DevicePortStarter::new(move |events| {
            let port = Arc::new(ScriptedDevices::new(events));
            *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(port.clone());
            port
        })
    };
    let host = luxforge_core::HostConfig {
        launch_flags: LaunchFlags::resolve(None, &[(SOURCES_DEVICES, json!(true), "run")]),
        devices: Some(starter),
        preferences_dir: Some(scratch.join("config")),
        ..luxforge_core::HostConfig::unconfigured()
    };
    let camera = scripted(&files)?;
    let answers = with_host(
        &scratch.join(generate_catalog::CATALOG),
        host,
        |owner, client| {
            // Asking about the devices starts the port.
            ask(owner, client, "device.list", json!({}))?;
            let port = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .ok_or("The owner started no device port")?;
            port.connect(camera);
            let devices = listed(owner, client)?;
            let source = json!({"kind": "device", "device_id": camera_id()});
            let started = ask(owner, client, "index.refresh", json!({"source": source}))?;
            let read = settle(owner, client, &started["job_id"])?;
            ensure(
                read["status"] == "ready",
                format!("the core could not read the camera: {read}"),
            )?;
            let view = ask(owner, client, "browse.view", json!({"source": source}))?;
            let count = view["count"]
                .as_u64()
                .ok_or("The camera's view has no count")?;
            let rows = ask(
                owner,
                client,
                "browse.rows",
                json!({"from": 0, "count": count}),
            )?;
            let rows: Vec<Value> = rows["rows"]
                .as_array()
                .ok_or("The camera's view answered no rows")?
                .iter()
                .map(|row| json!({"position": row["position"], "file_name": row["file_name"], "path": row["path"]}))
                .collect();
            ask(
                owner,
                client,
                "preferences.set",
                json!({"originals_folder": originals}),
            )?;
            let picks: Vec<Value> = rows[..PICKS]
                .iter()
                .map(|row| row["path"].clone())
                .collect();
            ask(
                owner,
                client,
                "pick.set",
                json!({"targets": {"kind": "paths", "paths": picks}, "picked": true,
                    "mutation": mutation("picks")}),
            )?;
            ask(owner, client, "browse.view", view["query"].clone())?;
            let plan = ask(owner, client, "pick.plan", json!({}))?;
            Ok(json!({
                "devices": devices,
                "count": count,
                "groups": {
                    "days": view["groups"]["days"].as_array().map_or(0, Vec::len),
                    "moments": view["groups"]["moments"].as_array().map_or(0, Vec::len),
                },
                "rows": rows,
                "picks": picks,
                "plan": plan,
            }))
        },
    );
    let _ = fs::remove_dir_all(&scratch);
    let mut answers = answers?;
    // Each scripted photograph's bytes, by its place on the camera.
    let mut sums = serde_json::Map::new();
    for (path, source) in &files {
        if let Some(source) = source {
            sums.insert(path.clone(), json!(sha(source)?));
        }
    }
    answers["device_id"] = json!(camera_id());
    answers["originals"] = json!(originals);
    answers["copies"] = json!(generated.canonicalize()?.join(COPIES));
    answers["sums"] = Value::Object(sums);
    Ok(answers)
}

/// What the catalog the editor left says: where each photograph points, and every file in the
/// originals folder and in the folder everything was copied to.
fn after(generated: &Path, expected: &Value) -> Result<Value> {
    let catalog = generated.join(generate_catalog::CATALOG);
    with_host(
        &catalog,
        luxforge_core::HostConfig::unconfigured(),
        |owner, client| {
            let view = ask(
                owner,
                client,
                "browse.view",
                json!({"source": {"kind": "all-photographs"}}),
            )?;
            let count = view["count"].as_u64().unwrap_or(0);
            let mut photographs = Vec::new();
            if count > 0 {
                let rows = ask(
                    owner,
                    client,
                    "browse.rows",
                    json!({"from": 0, "count": count}),
                )?;
                for row in rows["rows"].as_array().into_iter().flatten() {
                    let state = ask(
                        owner,
                        client,
                        "asset.state",
                        json!({"asset_id": row["asset_id"]}),
                    )?;
                    photographs.push(json!({
                        "asset_id": row["asset_id"],
                        "locator": state["asset"]["locator"],
                    }));
                }
            }
            let originals = expected["originals"]
                .as_str()
                .ok_or("no originals folder")?;
            let copies = expected["copies"].as_str().ok_or("no copies folder")?;
            Ok(json!({
                "photographs": photographs,
                "originals": listing(Path::new(originals))?,
                "copies": listing(Path::new(copies))?,
            }))
        },
    )
}

/// Every frame, in order, from the core's answers.
pub fn plan(expected: &Value) -> Result<Plan> {
    let originals = expected["originals"]
        .as_str()
        .ok_or("The expected answers name no originals folder")?;
    let copies = expected["copies"]
        .as_str()
        .ok_or("The expected answers name no folder for the copies")?;
    let select = |name: &str, step: SelectStep| Step::new(name, script::Step::Select(step));
    let develop = |name: &str, step: DevelopStep| Step::new(name, script::Step::Develop(step));
    let device = |name: &str, step: DeviceStep| Step::new(name, script::Step::Device(step));
    let click = |name: &str, position| {
        select(
            name,
            SelectStep::Click {
                position,
                shift: false,
                command: false,
            },
        )
    };
    let key = |name: &str, key: &str| Step::new(name, script::Step::key(key));
    Ok(Plan::new(vec![
        Step::opened("opened"),
        Step::new(
            "originals",
            script::Step::preference([("originals_folder", json!(originals))]),
        ),
        device("connected", DeviceStep::Connect(CAMERA.into())),
        select("browsed", SelectStep::Notice(NoticeButton::Browse)),
        click("first", 0),
        key("loupe", "e"),
        key("focus", "z"),
        key("grid", "g"),
        key("pick-1", "p").status_starts("Picked "),
        click("second", 1),
        key("pick-2", "p").status_starts("Picked "),
        develop("confirm", DevelopStep::Picks),
        develop("developed", DevelopStep::Confirm),
        key("select", "g"),
        // The clicked frame is still selected, and Copy would offer only that.
        key("unselected", "Command+D"),
        device("copied", DeviceStep::CopyAll(copies.into())),
        device("disconnected", DeviceStep::Disconnect(CAMERA.into())),
        device("growing", DeviceStep::Connect(GROWING.into())),
        select("growing-browsed", SelectStep::Notice(NoticeButton::Browse)),
        device("growing-copying", DeviceStep::CopyAll(copies.into())),
    ]))
}

/// Make the photographs, fixture and catalog and the core's answers (a replay reads the recorded
/// ones), launch the editor with the scripted camera, read the catalog it left and check the
/// frames.
pub fn run(mut run: Run, scenario: &'static Scenario, sources: Vec<PathBuf>) -> Result {
    let generated = run.out().join(GENERATED);
    let expected_file = run.out().join(EXPECTED);
    let after_file = run.out().join(AFTER);
    if let Some(note) = scenario.note {
        run.note(note);
    }
    run.check(|run| {
        let made = if run.replaying() {
            false
        } else {
            fs::create_dir_all(&generated)?;
            write_json(&expected_file, &make(&generated)?)?;
            true
        };
        let expected = read_json(&expected_file)?;
        let plan = plan(&expected)?;
        let mut launch = Launch::app()
            .catalog(&generated.join(generate_catalog::CATALOG))
            .evidence_devices(&generated.join(FIXTURE))
            .script("script.json", plan.script());
        if let Some(window) = scenario.window {
            launch = launch.window(window);
        }
        run.hash(&sources)?;
        let evidence = run.launch(launch)?.dir;
        if made {
            write_json(&after_file, &after(&generated, &expected)?)?;
        }
        let checked = plan.check(&evidence)?;
        (scenario.verify)(run, std::slice::from_ref(&checked))?;
        run.sources_unchanged()?;
        Ok(())
    })
}

fn select(frame: &Frame) -> &Value {
    &frame.state()["select"]
}

fn develop(frame: &Frame) -> &Value {
    &frame.state()["develop"]
}

/// The camera's row under Cameras and cards, as the frame draws it.
fn camera_row(frame: &Frame) -> Option<&Value> {
    row_of(frame, CAMERA)
}

fn row_of<'a>(frame: &'a Frame, name: &str) -> Option<&'a Value> {
    select(frame)["source_rows"]["cards"]
        .as_array()?
        .iter()
        .find(|row| row["name"] == name)
}

/// The scripted camera served only listings, ranged reads and thumbnails, as the step that
/// settled last recorded them.
fn only_lists_reads_and_thumbnails(frame: &Frame, name: &str) -> Result<Value> {
    let requests = &frame["step"]["device_requests"][CAMERA];
    let requests = requests.as_array().ok_or_else(|| {
        format!(
            "{name}: the step recorded no device requests: {}",
            frame["step"]
        )
    })?;
    ensure(
        requests.iter().all(|request| {
            matches!(
                request["kind"].as_str(),
                Some("list" | "read" | "thumbnail")
            )
        }) && requests.iter().any(|request| request["kind"] == "list"),
        format!("{name}: the camera was sent {requests:?}"),
    )?;
    Ok(json!({
        "list": requests.iter().filter(|request| request["kind"] == "list").count(),
        "read": requests.iter().filter(|request| request["kind"] == "read").count(),
        "thumbnail": requests.iter().filter(|request| request["kind"] == "thumbnail").count(),
    }))
}

pub fn verify(run: &mut Run, launches: &[Checked]) -> Result {
    let launch = only(launches)?;
    let expected = read_json(&run.out().join(EXPECTED))?;
    let after = read_json(
        &run.recorded(&run.out().join(AFTER))
            .unwrap_or_else(|| run.out().join(AFTER)),
    )?;
    let mut checks = Checks::new();
    let count = expected["count"].as_u64().ok_or("no count")?;
    let id = expected["device_id"].as_str().ok_or("no device id")?;
    ensure(
        count == FILES as u64,
        format!("The core lists {count} of the camera's {FILES} photographs"),
    )?;

    // Select over the empty catalog asks for devices and finds none.
    let opened = launch.at("opened")?;
    ensure(
        select(opened)["shown"] == "select"
            && select(opened)["devices"]["asked"] == true
            && camera_row(opened).is_none(),
        format!("opened: {}", select(opened)["devices"]),
    )?;

    // Connected: the row by the camera's own name with its count, the notice offering it, as the
    // owner's own `device.list` answers.
    let connected = launch.at("connected")?;
    let row = camera_row(connected).ok_or_else(|| {
        format!(
            "connected: no camera row in {}",
            select(connected)["source_rows"]
        )
    })?;
    let owner_devices = &connected["step"]["owner_devices"];
    ensure(
        row["count"] == json!(count.to_string())
            && select(connected)["devices"]["listed"] == *owner_devices
            && owner_devices["devices"][0]["files"] == count
            && owner_devices["devices"][0]["hidden"]["count"] == HIDDEN,
        format!("connected: the row is {row}, the owner listed {owner_devices}"),
    )?;
    let notice = &select(connected)["card_notice"];
    ensure(
        notice["title"] == format!("{CAMERA} connected")
            && notice["body"]
                == format!(
                    "{count} photographs. Nothing is copied or changed. {CAMERA} {SLOW_LINK}"
                )
            && notice["browse"] == true,
        format!("connected: the notice is {notice}"),
    )?;
    checks.note(
        connected,
        "connected: the camera's row and the connection notice",
        json!({"row": row, "notice": notice}),
    );

    // Browse: the camera's view, as the core viewed it.
    let browsed = launch.at("browsed")?;
    let state = select(browsed);
    let hidden =
        format!("{HIDDEN} other items not shown (video and formats Luxforge does not read)");
    ensure(
        state["source"] == json!({"kind": "device", "device_id": id})
            && state["count"] == count
            && state["groups"]["days"] == expected["groups"]["days"]
            && state["groups"]["moments"] == expected["groups"]["moments"]
            && state["title"]["name"] == CAMERA
            && state["title"]["summary"]
                .as_str()
                .is_some_and(|summary| summary.contains(&hidden))
            && state["card_notice"].is_null()
            && state["title"]["copy_all"] == json!({"offer": id, "targets": null})
            && camera_row(browsed).is_some_and(|row| row["selected"] == true),
        format!("browsed: Select shows {state}"),
    )?;

    // Info places the first frame by the camera's name and folder.
    let first = launch.at("first")?;
    let info = &select(first)["info"];
    ensure(
        info["kind"] == "one"
            && info["name"] == expected["rows"][0]["file_name"]
            && info["folder"] == format!("{CAMERA} \u{203a} {FOLDER}"),
        format!("first: Info is {info}"),
    )?;
    let loupe = &select(launch.at("loupe")?)["loupe"];
    ensure(loupe["open"] == true, format!("loupe: {loupe}"))?;
    let focus = &select(launch.at("focus")?)["loupe"];
    ensure(
        focus["open"] == true && focus["focus"] == true,
        format!("focus: {focus}"),
    )?;
    for name in ["pick-1", "pick-2"] {
        let library = &select(launch.at(name)?)["library"];
        ensure(
            library["method"] == "pick.set"
                && library["params"]["picked"] == true
                && library["error"].is_null(),
            format!("{name}: the pick sent {library}"),
        )?;
    }

    // Develop N: the core's plan, the camera's sentence, no Leave, the camera unchanged.
    let confirm = &develop(launch.at("confirm")?)["confirm"];
    let model = &confirm["model"];
    ensure(
        confirm["plan"] == expected["plan"]
            && model["leave"].is_null()
            && model["footnote"] == "Nothing on the camera changes."
            && model["notes"].as_array().is_some_and(|notes| {
                notes.len() == 1
                    && notes[0].as_str().is_some_and(|note| {
                        note.starts_with(&format!(
                            "{PICKS} photographs will be copied from {CAMERA} to "
                        ))
                    })
            })
            && confirm["params"]["copy_to_originals"] == true
            && confirm["params"].get("confirm_removable").is_none(),
        format!("confirm: the confirmation is {confirm}"),
    )?;

    // Develop: copies in the run's originals folder, byte for byte the camera's; the catalog
    // names them.
    let developed = launch.at("developed")?;
    let last = &develop(developed)["last"];
    let record = &last["record"];
    let report = &record["result"];
    let list = report["developed"].as_array().ok_or("no developed list")?;
    ensure(
        record["status"] == "ready" && list.len() == PICKS && report["failed"] == json!([]),
        format!("developed: the job ended {record}"),
    )?;
    let originals = expected["originals"].as_str().unwrap_or_default();
    for pick in list {
        let place = pick["path"].as_str().unwrap_or_default();
        let on_camera = place
            .split_once('/')
            .map(|(_, path)| path)
            .unwrap_or_default();
        let copy = pick["copied_to"].as_str().unwrap_or_default();
        let photograph = after["photographs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|photo| photo["asset_id"] == pick["asset_id"]);
        ensure(
            place.starts_with(&format!("device:{id}/"))
                && Path::new(copy).starts_with(originals)
                && after["originals"][copy]["sha"] == expected["sums"][on_camera]
                && !expected["sums"][on_camera].is_null()
                && photograph.is_some_and(|photo| photo["locator"] == json!(copy)),
            format!(
                "developed: {pick} was not copied byte for byte into the originals folder, which \
                 holds {}; the catalog holds {photograph:?}",
                after["originals"]
            ),
        )?;
    }
    checks.note(
        developed,
        "developed: the camera's picks copied into the run's originals folder",
        json!({"developed": list}),
    );

    // Copy all to folder…: every file, the videos too, in the camera's own folders, byte for byte;
    // the catalog still holds only the picks.
    let copied = launch.at("copied")?;
    let notice = &select(copied)["copied"];
    let copies = expected["copies"].as_str().unwrap_or_default();
    let held = after["copies"].as_object().ok_or("no copies listed")?;
    let sums = expected["sums"].as_object().ok_or("no sums")?;
    ensure(
        notice["title"] == format!("{} files copied to {COPIES}", FILES + HIDDEN)
            && notice["error"] == false
            && select(copied)["title"]["copy_all"] == json!({"offer": id, "targets": null})
            && held.len() == FILES + HIDDEN
            && sums.iter().all(|(path, sum)| {
                held.get(&format!("{copies}/{path}"))
                    .is_some_and(|file| file["sha"] == *sum)
            })
            && after["photographs"].as_array().map(Vec::len) == Some(PICKS),
        format!("copied: the notice is {notice}; the folder holds {held:?}"),
    )?;
    checks.note(
        copied,
        "copied: everything on the camera in the chosen folder, and the notice saying so",
        json!({"notice": notice, "files": held.len()}),
    );

    // Disconnected: the row leaves, the view stays, the status line says so; the camera served
    // only listings, reads and thumbnails.
    let disconnected = launch.at("disconnected")?;
    let state = select(disconnected);
    ensure(
        camera_row(disconnected).is_none()
            && state["source"] == json!({"kind": "device", "device_id": id})
            && state["status_line"]
                .as_str()
                .is_some_and(|line| line.starts_with(&format!("{CAMERA} disconnected \u{b7} "))),
        format!(
            "disconnected: the row is {:?}, the source {}, the status line {}",
            camera_row(disconnected),
            state["source"],
            state["status_line"]
        ),
    )?;
    let served = only_lists_reads_and_thumbnails(disconnected, "disconnected")?;
    checks.note(
        disconnected,
        "disconnected: the row left and the view stayed; the camera served only listings, reads and thumbnails",
        json!({"status_line": state["status_line"], "served": served}),
    );

    // A camera whose card is still being read: how many photographs it has so far, and Browse at
    // once.
    let growing = launch.at("growing")?;
    let row = row_of(growing, GROWING).ok_or("growing: no camera row")?;
    let notice = &select(growing)["card_notice"];
    ensure(
        row["secondary"] == format!("{SO_FAR} photographs so far\u{2026}")
            && notice["body"]
                == format!(
                    "{SO_FAR} photographs so far\u{2026} Nothing is copied or changed. {GROWING} {SLOW_LINK}"
                )
            && notice["browse"] == true,
        format!("growing: the row is {row}, the notice {notice}"),
    )?;
    let viewed = launch.at("growing-browsed")?;
    ensure(
        select(viewed)["count"] == SO_FAR
            && select(viewed)["title"]["name"] == GROWING
            && select(viewed)["title"]["summary"]
                .as_str()
                .is_some_and(|summary| summary.contains("more are being found")),
        format!(
            "growing-browsed: {} in {}",
            select(viewed)["count"],
            select(viewed)["title"]
        ),
    )?;
    checks.note(
        viewed,
        "growing-browsed: the photographs of a camera whose card is still being read",
        json!({"row": row, "title": select(viewed)["title"]}),
    );
    // Copied while it is still being read, the copy waits and the status bar says why it will be slow.
    let copying = launch.at("growing-copying")?;
    let title = &select(copying)["title"];
    ensure(
        select(copying)["status_line"] == format!("{GROWING} {SLOW_LINK}")
            && title["copy_all"]["running"] == format!("Copying to {COPIES}"),
        format!(
            "growing-copying: the title is {title}, the status line {}",
            select(copying)["status_line"]
        ),
    )?;
    checks.note(
        copying,
        "growing-copying: a copy from a camera on a USB 2 cable",
        json!({"title": title}),
    );
    checks.write(
        &launch.evidence,
        SCENARIO,
        json!({"expected": {"count": count, "plan": expected["plan"], "originals": originals}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connected_camera_plan_is_well_formed() {
        let expected = json!({
            "originals": "/tmp/run/generated/originals",
            "copies": "/tmp/run/generated/Backup",
        });
        let plan = plan(&expected).unwrap();
        plan.validate().unwrap();
        assert_eq!(plan.len(), 20);
        assert!(plan.scripted());
    }
}
