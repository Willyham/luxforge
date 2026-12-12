//! The `connected-camera` smoke scenario: a camera on a cable browsed, picked from and developed in
//! the real editor at 1440 × 900, with no camera and no disk image: the editor is launched with
//! `--evidence-devices` over a folder of real generated JPEGs, which stands a scripted camera
//! named X100VI in for the platform's connected devices ([connected
//! cameras](../../docs/design/connected-cameras.md)).
//!
//! The run generates real JPEGs (`generate-catalog --images 120`, seed 1), copies the generated
//! card's first files into `generated/devices/X100VI/DCIM/100_FUJI`, and makes an empty catalog.
//! The editor opens it in Select. Its frames, in [`plan`] order: the Settings sheet's Experiments
//! tab; Connected cameras and phones turned on there, as a person turns it on (`flags.set`); the
//! sheet closed, the sources panel still listing no device; the camera connected, its row under
//! Cameras and cards with its count and its notice; Browse on the notice, the camera's grid; the
//! first frame clicked; `E`, the loupe on it; `Z`, the 100% focus check; `P`, picking it; `Esc`
//! back to the grid; the second frame clicked and `P`; Develop 2's confirmation, which says the
//! picks will be copied and offers no Leave them; Develop, the copies made in the evidence
//! directory's own originals folder and Develop opened on them; `G` back to Select; a third frame
//! clicked and `P`; and the camera taken away, its row gone, its view still on screen with every
//! frame offline and the pick still picked.
//!
//! Each frame's correlated state is checked: the device row and notice, the grid's count against
//! the files the camera holds, the loupe's own picture against its file decoded independently,
//! the focus check's region of the same frame, the confirmation's sentence and the request it
//! sends, and after the camera left the empty section and the offline view. After the run the
//! runner's own client reads the catalog the editor left (`connected-camera-after.json`): each
//! photograph points at a copy under the run's originals folder holding the camera's bytes, one
//! pick is left, by the camera's locator, and the camera's view is answered from the index with
//! every row offline. Everything compared is written to `app/connected-camera-checks.json`.
use crate::{
    generate_catalog,
    scenario::{Checked, Checks, Frame, Launch, Plan, Run, Step, Tolerance, plan::only},
    smoke::Scenario,
    *,
};
use luxforge_core::{ApiRequest, ClientId, EditorService, OwnerHandle};
use luxforge_evidence::{self as script, DevelopStep, DeviceStep, NoticeChoice, SelectStep};

pub const SCENARIO: &str = "connected-camera";
/// What `reproduce.md` says the run does before it launches.
pub const NOTE: &str = "The run first generates real JPEGs with `cargo xtask generate-catalog \
    --images 120 --seed 1`, copies the generated card's first files into \
    `generated/devices/X100VI/DCIM/100_FUJI` and makes an empty `generated/catalog.sqlite` \
    (`connected-camera-expected.json` names the files); it launches the editor over that catalog \
    with `--catalog` and `--evidence-devices generated/devices`, which stands a scripted camera \
    named X100VI holding those files in for the platform's connected devices, so the run needs no \
    camera; after the run it reads the catalog the editor left (`connected-camera-after.json`).";
/// Where the run writes its photographs, the camera's folder and the catalog.
pub const GENERATED: &str = "generated";
pub const EXPECTED: &str = "connected-camera-expected.json";
pub const AFTER: &str = "connected-camera-after.json";
const SEED: u64 = 1;
const IMAGES: u32 = 120;
/// The camera's name: its folder under the devices folder.
const CAMERA: &str = "X100VI";
/// The camera's folder of files, and the generated card's folder they are copied from.
const CAMERA_FOLDER: &str = "DCIM/100_FUJI";
const CARD_FOLDER: &str = "100NZ8_1";
/// How many files the camera holds.
const FILES: usize = 6;
/// The flag a person turns on in Settings › Experiments.
const FLAG: &str = "sources.devices";
/// How far a patch of the drawn picture may be from the same patch of its file, in 8-bit codes
/// of luminance: the decoders differ in rounding and the picture is resampled to the screen.
const DRAWN_TOLERANCE: f64 = 10.0;

/// Every frame, in order.
pub fn plan() -> Plan {
    let select = |name: &str, step: SelectStep| Step::new(name, script::Step::Select(step));
    let develop = |name: &str, step: DevelopStep| Step::new(name, script::Step::Develop(step));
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
    let settings = |name: &str, open| Step::new(name, script::Step::Settings { open, tab: None });
    Plan::new(vec![
        Step::opened("opened"),
        settings("settings", true),
        Step::new(
            "flag",
            script::Step::Flag {
                id: FLAG.into(),
                value: Some(json!(true)),
            },
        ),
        settings("flag-on", false),
        select(
            "connected",
            SelectStep::Device(DeviceStep::Connect(CAMERA.into())),
        ),
        select("browse", SelectStep::Notice(NoticeChoice::Browse)),
        click("first", 0),
        key("loupe", "e"),
        key("focus", "z"),
        key("pick", "p").status_starts("Picked "),
        key("grid", script::KEY_ESCAPE),
        click("second", 1),
        key("pick-2", "p").status_starts("Picked "),
        develop("confirm", DevelopStep::Picks),
        develop("developed", DevelopStep::Confirm),
        develop("ready", DevelopStep::Ready),
        key("select", "g"),
        click("third", 2),
        key("pick-3", "p").status_starts("Picked "),
        select(
            "disconnected",
            SelectStep::Device(DeviceStep::Disconnect(CAMERA.into())),
        ),
    ])
}

/// One request through the runner's own client.
fn ask(owner: &OwnerHandle, client: ClientId, method: &str, params: Value) -> Result<Value> {
    let response = owner
        .call(
            client,
            ApiRequest {
                id: format!("connected-camera-smoke-{method}"),
                method: method.into(),
                params,
                token: None,
            },
        )
        .map_err(|error| format!("{method}: {error}"))?;
    match response.error {
        Some(error) => Err(format!("{method}: {}: {}", error.code, error.message).into()),
        None => Ok(response.result.unwrap_or(Value::Null)),
    }
}

/// Make the camera's folder and the empty catalog. Answers the camera's file names, in order.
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
    let source = generated
        .join("source")
        .join("images")
        .join("card")
        .join("DCIM")
        .join(CARD_FOLDER);
    let mut names: Vec<String> = fs::read_dir(&source)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.to_ascii_lowercase().ends_with(".jpg"))
        .collect();
    names.sort();
    names.truncate(FILES);
    ensure(
        names.len() == FILES,
        format!("The generated card holds {} JPEGs", names.len()),
    )?;
    let folder = generated.join("devices").join(CAMERA).join(CAMERA_FOLDER);
    fs::create_dir_all(&folder)?;
    for name in &names {
        fs::copy(source.join(name), folder.join(name))?;
    }
    let catalog = generated.join(generate_catalog::CATALOG);
    drop(EditorService::open(&catalog).map_err(|error| format!("a new catalog: {error}"))?);
    Ok(json!({"camera": CAMERA, "folder": CAMERA_FOLDER, "files": names}))
}

/// What the catalog the editor left says, to a client with no camera: each photograph and where
/// it points, the picks left, the camera's view answered from the index with its rows, and the
/// library's changes.
fn after(generated: &Path, device: &Value) -> Result<Value> {
    let catalog = generated.join(generate_catalog::CATALOG);
    let (owner, join) = OwnerHandle::start(&catalog)
        .map_err(|error| format!("the core cannot open the catalog: {error}"))?;
    let client = owner.register();
    let read = || -> Result<Value> {
        let rows_of = |source: Value| -> Result<(Value, Vec<Value>)> {
            let view = ask(&owner, client, "browse.view", json!({ "source": source }))?;
            let count = view["count"].as_u64().unwrap_or(0);
            let rows = if count == 0 {
                Vec::new()
            } else {
                ask(
                    &owner,
                    client,
                    "browse.rows",
                    json!({"from": 0, "count": count}),
                )?["rows"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            };
            Ok((view, rows))
        };
        let (_, photographs) = rows_of(json!({"kind": "all-photographs"}))?;
        let mut held = Vec::new();
        for row in &photographs {
            let state = ask(
                &owner,
                client,
                "asset.state",
                json!({"asset_id": row["asset_id"]}),
            )?;
            held.push(json!({
                "asset_id": row["asset_id"],
                "file_name": row["file_name"],
                "locator": state["asset"]["locator"],
            }));
        }
        let (view, rows) = rows_of(json!({"kind": "device", "device_id": device}))?;
        let rows: Vec<Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "file_name": row["file_name"],
                    "path": row["path"],
                    "availability": row["availability"],
                    "picked": row["picked"],
                })
            })
            .collect();
        let picks = ask(&owner, client, "pick.list", json!({}))?;
        let journal = ask(&owner, client, "library.journal", json!({"limit": 500}))?;
        let changes: Vec<Value> = journal["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|change| json!({"method": change["method"], "actor": change["actor"]}))
            .collect();
        Ok(json!({
            "photographs": held,
            "picks": picks["picks"],
            "device": {
                "count": view["count"],
                "unavailable": view["unavailable"],
                "picked": view["picked"],
                "rows": rows,
            },
            "changes": changes,
        }))
    };
    let outcome = read();
    owner.stop();
    let _ = join.join();
    outcome
}

/// Make the camera's folder and the catalog (a replay reads what was recorded), launch the editor
/// over them, read the catalog it left and check the frames.
pub fn run(mut run: Run, scenario: &'static Scenario, sources: Vec<PathBuf>) -> Result {
    let generated = run.out().join(GENERATED);
    let expected_file = run.out().join(EXPECTED);
    let after_file = run.out().join(AFTER);
    if let Some(note) = scenario.note {
        run.note(note);
    }
    run.check(|run| {
        let made = !run.replaying();
        if made {
            fs::create_dir_all(&generated)?;
            write_json(&expected_file, &make(&generated)?)?;
        }
        let plan = plan();
        let mut launch = Launch::app()
            .catalog(&generated.join(generate_catalog::CATALOG))
            .devices(&generated.join("devices"))
            .script("script.json", plan.script());
        if let Some(window) = scenario.window {
            launch = launch.window(window);
        }
        run.hash(&sources)?;
        let evidence = run.launch(launch)?.dir;
        let checked = plan.check(&evidence)?;
        if made {
            let device = select(checked.at("browse")?)["source"]["device_id"].clone();
            write_json(&after_file, &after(&generated, &device)?)?;
        }
        (scenario.verify)(run, std::slice::from_ref(&checked))?;
        run.sources_unchanged()?;
        Ok(())
    })
}

fn select(frame: &Frame) -> &Value {
    &frame.state()["select"]
}

fn loupe(frame: &Frame) -> &Value {
    &frame.state()["select"]["loupe"]
}

fn develop(frame: &Frame) -> &Value {
    &frame.state()["develop"]
}

/// The Cameras and cards section's device rows.
fn devices(frame: &Frame) -> &Value {
    &select(frame)["source_rows"]["devices"]
}

/// Whether `path` is inside the run's own output, however either is spelled.
fn inside_run(path: &Path, out: &Path) -> bool {
    path.starts_with(out) || out.canonicalize().is_ok_and(|out| path.starts_with(out))
}

/// Mean luminance of the middle of the image at `path`, a quarter of its short side either way,
/// decoded independently of the editor.
fn file_luminance(path: &Path) -> Result<f64> {
    let image = image::open(path)?.to_rgb8();
    let (width, height) = image.dimensions();
    crate::scenario::pixels::mean_luminance(
        &image,
        (f64::from(width) / 2.0, f64::from(height) / 2.0),
        i64::from(width.min(height) / 4),
    )
}

/// Mean luminance of the middle of `rect` (points, `[x, y, width, height]`) in the capture, a
/// quarter of its short side either way.
fn drawn_luminance(frame: &Frame, rect: &Value) -> Result<f64> {
    let scale = frame["scale"].as_f64().unwrap_or(1.0);
    let at = |index: usize| rect[index].as_f64().unwrap_or(0.0) * scale;
    let (x, y, width, height) = (at(0), at(1), at(2), at(3));
    ensure(
        width > 4.0 && height > 4.0,
        format!("An empty rectangle {rect}"),
    )?;
    crate::scenario::pixels::mean_luminance(
        frame.image()?,
        (x + width / 2.0, y + height / 2.0),
        (width.min(height) / 4.0) as i64,
    )
}

/// The frame shows the camera's view: its source, its count and its name in the title.
fn camera_view(frame: &Frame, name: &str, device: &Value, picked: u64) -> Result {
    let state = select(frame);
    ensure(
        state["shown"] == "select"
            && state["source"]["kind"] == "device"
            && state["source"]["device_id"] == *device
            && state["count"] == FILES
            && state["picked"] == picked
            && state["title"]["name"] == CAMERA,
        format!(
            "{name}: the view is of {}, {} files, {} picked, titled {}",
            state["source"], state["count"], state["picked"], state["title"]
        ),
    )
}

/// A `P` is Select's own pick of the camera's file: one `pick.set` as this desktop.
fn picked(checks: &mut Checks, frame: &Frame, name: &str) -> Result {
    let library = &select(frame)["library"];
    ensure(
        library["method"] == "pick.set"
            && library["params"]["picked"] == true
            && library["params"]["mutation"]["actor"] == "desktop"
            && library["error"].is_null(),
        format!("{name}: the pick sent {library}"),
    )?;
    checks.note(
        frame,
        &format!("{name}: P picked a frame on the camera"),
        json!({"library": library, "picked": select(frame)["picked"]}),
    );
    Ok(())
}

pub fn verify(run: &mut Run, launches: &[Checked]) -> Result {
    let launch = only(launches)?;
    let expected = read_json(&run.out().join(EXPECTED))?;
    let after = read_json(
        &run.recorded(&run.out().join(AFTER))
            .unwrap_or_else(|| run.out().join(AFTER)),
    )?;
    let files: Vec<&str> = expected["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    ensure(files.len() == FILES, format!("The camera holds {files:?}"))?;
    let on_camera = |name: &str| {
        run.out()
            .join(GENERATED)
            .join("devices")
            .join(CAMERA)
            .join(CAMERA_FOLDER)
            .join(name)
    };
    let mut checks = Checks::new();

    // An empty catalog opens in Select, which asks for no device: the flag is off.
    let opened = launch.at("opened")?;
    ensure(
        select(opened)["shown"] == "select" && devices(opened) == &json!([]),
        format!(
            "opened: {} shown, devices {}",
            select(opened)["shown"],
            devices(opened)
        ),
    )?;
    // Turned on as a person turns it on, and still no device: none is connected.
    let on = launch.at("flag-on")?;
    ensure(
        devices(on) == &json!([]) && select(on)["card_notice"].is_null(),
        format!("flag-on: devices {}", devices(on)),
    )?;

    // Connected: its row under Cameras and cards, named as it names itself, with its count, and
    // its notice.
    let connected = launch.at("connected")?;
    let rows = devices(connected).as_array().ok_or("no device rows")?;
    ensure(
        rows.len() == 1
            && rows[0]["name"] == CAMERA
            && rows[0]["count"] == json!(FILES.to_string())
            && rows[0]["pressable"] == true
            && rows[0]["dimmed"] == false
            && rows[0]["note"].is_null(),
        format!("connected: the section lists {rows:?}"),
    )?;
    let notice = &select(connected)["card_notice"];
    ensure(
        notice["title"] == format!("{CAMERA} connected")
            && notice["body"] == format!("{FILES} photographs. Nothing is copied or changed."),
        format!("connected: the notice says {notice}"),
    )?;
    checks.note(
        connected,
        "connected: the camera's row and its notice",
        json!({"devices": rows, "notice": notice}),
    );

    // Browse: the camera's view, every file it holds, none offline, the notice answered.
    let browse = launch.at("browse")?;
    let device = select(browse)["source"]["device_id"].clone();
    ensure(
        device.as_str().is_some_and(|device| !device.is_empty()),
        format!("browse: the view is of {}", select(browse)["source"]),
    )?;
    camera_view(browse, "browse", &device, 0)?;
    ensure(
        select(browse)["unavailable"] == 0
            && select(browse)["card_notice"].is_null()
            && select(browse)["rows"] == FILES,
        format!(
            "browse: {} offline, {} rows read, notice {}",
            select(browse)["unavailable"],
            select(browse)["rows"],
            select(browse)["card_notice"]
        ),
    )?;
    checks.note(
        browse,
        "browse: the camera's grid",
        json!({"source": select(browse)["source"], "count": select(browse)["count"],
            "title": select(browse)["title"], "previews": select(browse)["previews"]}),
    );

    // E: the loupe on the first frame, its own picture, against the camera's file.
    let open = launch.at("loupe")?;
    let block = loupe(open);
    let active = &block["active"];
    let name = active["name"].as_str().unwrap_or_default();
    ensure(
        block["open"] == true && block["subject"]["position"] == 0 && files.contains(&name),
        format!("loupe: open on {active}, the camera holds {files:?}"),
    )?;
    let picture = &block["picture"];
    ensure(
        block["identity"] == true
            && picture["item"] == active["item"]
            && picture["stand_in"] == false
            && block["settled"] == true,
        format!("loupe: the picture drawn is {picture} for {active}"),
    )?;
    checks.compare(
        open,
        "loupe: the drawn picture's middle against the camera's file",
        drawn_luminance(open, &active["rect"])?,
        file_luminance(&on_camera(name))?,
        Tolerance::Within(DRAWN_TOLERANCE),
    )?;
    checks.note(
        open,
        "loupe: the camera's first frame, its own picture",
        json!({"active": active, "picture": picture, "info": block["info"]}),
    );

    // Z: the focus check, a region of the same frame's own pixels.
    let focus = launch.at("focus")?;
    let check = &loupe(focus)["focus_check"];
    ensure(
        loupe(focus)["focus"] == true
            && check["region"]["item"] == loupe(focus)["active"]["item"]
            && check["region"]["rect"] == check["rect"]
            && check["pending"] == false,
        format!("focus: the focus check shows {check}"),
    )?;
    checks.note(
        focus,
        "focus: the 100% focus check of the camera's frame",
        json!({"focus_check": check}),
    );

    // P in the loupe, Escape, and P on the second frame: two picks, both the desktop's.
    picked(&mut checks, launch.at("pick")?, "pick")?;
    let grid = launch.at("grid")?;
    ensure(
        loupe(grid)["open"] == false,
        format!("grid: the loupe is {}", loupe(grid)["open"]),
    )?;
    camera_view(grid, "grid", &device, 1)?;
    let second = launch.at("pick-2")?;
    picked(&mut checks, second, "pick-2")?;
    camera_view(second, "pick-2", &device, 2)?;

    // Develop 2: the camera's sentence, no Leave them, and a request that copies.
    let confirm = &develop(launch.at("confirm")?)["confirm"];
    let model = &confirm["model"];
    let removable = &confirm["plan"]["events"][0]["removable"][0];
    ensure(
        confirm["plan"]["count"] == 2
            && removable["kind"] == "device"
            && removable["label"] == CAMERA
            && removable["count"] == 2,
        format!("confirm: the plan is {}", confirm["plan"]),
    )?;
    let copy_to = &removable["copy_to"];
    ensure(
        copy_to.as_array().is_some_and(|folders| {
            !folders.is_empty()
                && folders.iter().all(|folder| {
                    folder
                        .as_str()
                        .is_some_and(|folder| inside_run(Path::new(folder), run.out()))
                })
        }),
        format!("confirm: the copies would go to {copy_to}, outside the run"),
    )?;
    let notes = model["notes"].as_array().ok_or("no notes")?;
    ensure(
        model["title"] == "Develop 2 picks"
            && notes.len() == 1
            && notes[0].as_str().is_some_and(|note| {
                note.starts_with(&format!("2 photographs will be copied from {CAMERA} to "))
            })
            && model["leave"].is_null()
            && model["refusal"].is_null(),
        format!("confirm: the confirmation says {model}"),
    )?;
    let params = &confirm["params"];
    ensure(
        params["copy_to_originals"] == true && params.get("confirm_removable").is_none(),
        format!("confirm: the request would be {params}"),
    )?;
    checks.note(
        launch.at("confirm")?,
        "confirm: a camera's picks are copied, with no Leave them",
        json!({"notes": notes, "leave": model["leave"], "params": params}),
    );

    // Develop: that request sent, its job ready, each pick copied into the run's originals folder
    // with the camera's bytes and developed from the copy.
    let developed = launch.at("developed")?;
    let last = &develop(developed)["last"];
    let mut sent = last["request"].clone();
    ensure(
        sent["mutation"]["actor"] == "desktop",
        format!("developed: sent as {}", sent["mutation"]),
    )?;
    let mut shown = params.clone();
    for request in [&mut sent, &mut shown] {
        if let Some(object) = request.as_object_mut() {
            object.remove("mutation");
        }
    }
    ensure(
        sent == shown,
        format!("developed: sent {sent}, the confirmation showed {shown}"),
    )?;
    let record = &last["record"];
    let report = &record["result"];
    let copies = report["developed"].as_array().ok_or("no developed list")?;
    ensure(
        record["status"] == "ready" && copies.len() == 2 && report["failed"] == json!([]),
        format!("developed: the job ended {record}"),
    )?;
    for pick in copies {
        let copy = pick["copied_to"].as_str().map(Path::new);
        let name = copy
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let photograph = after["photographs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|photo| photo["asset_id"] == pick["asset_id"])
            .ok_or_else(|| format!("The catalog left holds no {}", pick["asset_id"]))?;
        ensure(
            files.contains(&name.as_str())
                && copy.is_some_and(|copy| {
                    inside_run(copy, run.out())
                        && copy
                            .components()
                            .any(|part| part.as_os_str() == "originals")
                })
                && photograph["locator"] == pick["copied_to"],
            format!("{name}: not developed from a copy in the run: {pick}, {photograph}"),
        )?;
        if let Some(copy) = copy.filter(|_| !run.replaying()) {
            ensure(
                fs::read(copy)? == fs::read(on_camera(&name))?,
                format!(
                    "{name}: its copy at {} is not the camera's bytes",
                    copy.display()
                ),
            )?;
        }
    }
    ensure(
        after["photographs"].as_array().map(Vec::len) == Some(2),
        format!("The catalog left holds {}", after["photographs"]),
    )?;
    ensure(
        developed.state()["select"]["shown"] == "develop"
            && develop(developed)["document"]["asset_id"] == copies[0]["asset_id"],
        format!(
            "developed: Develop shows {}",
            develop(developed)["document"]
        ),
    )?;
    checks.note(
        developed,
        "developed: the copies under the run's originals folder",
        json!({"developed": copies}),
    );

    // Back in Select, a third pick, and the camera taken away: its row gone, its view still on
    // screen from the index with every frame offline, the pick still picked.
    let third = launch.at("pick-3")?;
    picked(&mut checks, third, "pick-3")?;
    camera_view(third, "pick-3", &device, 1)?;
    ensure(
        devices(third).as_array().map(Vec::len) == Some(1),
        format!("pick-3: the section lists {}", devices(third)),
    )?;
    let gone = launch.at("disconnected")?;
    camera_view(gone, "disconnected", &device, 1)?;
    ensure(
        devices(gone) == &json!([])
            && select(gone)["unavailable"] == FILES
            && select(gone)["card_notice"].is_null()
            && select(gone)["title"]["summary"]
                .as_str()
                .is_some_and(|summary| summary.ends_with("offline")),
        format!(
            "disconnected: devices {}, {} offline, titled {}",
            devices(gone),
            select(gone)["unavailable"],
            select(gone)["title"]
        ),
    )?;
    checks.note(
        gone,
        "disconnected: the row gone, the view offline, the pick kept",
        json!({"devices": devices(gone), "unavailable": select(gone)["unavailable"],
            "picked": select(gone)["picked"], "title": select(gone)["title"]}),
    );

    // The catalog the editor left, read by a client with no camera: one pick, by the camera's
    // locator; the camera's view answered from the index, every row offline; and nothing but the
    // desktop's picks and its Develop in the journal.
    let picks = after["picks"].as_array().ok_or("no picks")?;
    ensure(
        picks.len() == 1
            && picks[0]["path"].as_str().is_some_and(|path| {
                path.starts_with(&format!("device:{}/", device.as_str().unwrap_or_default()))
            }),
        format!("The picks left are {picks:?}"),
    )?;
    let view = &after["device"];
    ensure(
        view["count"] == FILES
            && view["unavailable"] == FILES
            && view["picked"] == 1
            && view["rows"].as_array().is_some_and(|rows| {
                rows.len() == FILES
                    && rows.iter().all(|row| {
                        row["availability"] == "offline"
                            && row["file_name"]
                                .as_str()
                                .is_some_and(|name| files.contains(&name))
                    })
            }),
        format!("The camera's view after the run is {view}"),
    )?;
    let changes = after["changes"].as_array().ok_or("no changes")?;
    let sent_by_desktop = |method: &str| {
        changes
            .iter()
            .filter(|change| change["method"] == method && change["actor"] == "desktop")
            .count()
    };
    ensure(
        sent_by_desktop("pick.set") == 3
            && sent_by_desktop("pick.develop") >= 1
            && changes.len() == 3 + sent_by_desktop("pick.develop"),
        format!("The journal recorded {changes:?}"),
    )?;
    checks.write(
        &launch.evidence,
        "connected-camera",
        json!({"expected": expected, "after": after, "tolerance": DRAWN_TOLERANCE}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connected_camera_plan_is_well_formed() {
        let plan = plan();
        plan.validate().unwrap();
        assert_eq!(plan.len(), 20);
        assert!(plan.scripted());
    }
}
