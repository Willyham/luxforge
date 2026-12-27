//! Connected cameras in Select against a real owner over the scripted device port
//! ([connected cameras](../../../../docs/design/connected-cameras.md)): the flag off asking for no
//! device; a camera connected while Select is shown reaching the Cameras and cards section and
//! its notice through the owner's wake; Browse, a pick and Develop N each sending the request an
//! independent JSON client sends, with what the catalog holds after read back through that
//! client; a locked phone's row; and a camera taken away leaving its view offline and its picks
//! picked. Each owner call runs exactly as its task would, through the `*_now` functions the
//! tasks run, and its answer is handed back as the task's message.
use crate::{
    Config,
    app::{
        Boot, Editor,
        develop::{develop_now, ended_now, plan_now},
        message::{Message, develop::DevelopMessage, select::SelectMessage, sync::SyncMessage},
        select::{refresh_now, session_now},
        select_owner_tests::{answer_reads, evaluate, read_rows},
        tasks::{SyncResult, owner_calls, sync_now},
        testing::{descriptors, read_flags},
    },
    state::select::{Availability, Count, ReadSource, Shown, SourcePress, cell_facts},
};
use iced::Size;
use luxforge_core::{
    ApiRequest, ClientId, HostConfig, ModuleRegistry, OwnerHandle,
    catalog_types::{DevelopPlan, RemovableKind, ViewSource, VolumeId, device_volume},
    flags::SOURCES_DEVICES,
};
use luxforge_devices::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest};
use luxforge_testbase::{
    paths::{fixture, temp_dir},
    wait_for,
};
use luxforge_ui::{GridPress, PressModifiers};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

/// An independent API client on the editor's owner, and its plain JSON requests.
struct Client {
    owner: OwnerHandle,
    id: ClientId,
}

impl Client {
    fn ok(&self, method: &str, params: Value) -> Value {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let response = self
            .owner
            .call(
                self.id,
                ApiRequest {
                    id: format!("camera-client-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
                    method: method.into(),
                    params,
                    token: None,
                },
            )
            .unwrap_or_else(|error| panic!("{method}: {error}"));
        match response.error {
            Some(error) => panic!("{method}: {}: {}", error.code, error.message),
            None => response.result.unwrap_or(Value::Null),
        }
    }

    /// `device.list`'s entry for `id` once `ready` holds of it.
    fn device(&self, id: &VolumeId, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
        wait_for(what, || {
            self.ok("device.list", json!({}))["devices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["device"]["id"] == json!(id) && ready(entry))
                .cloned()
        })
    }

    /// Wait until `device.list` names no device `id`.
    fn gone(&self, id: &VolumeId) {
        wait_for("the device to leave the owner's list", || {
            self.ok("device.list", json!({}))["devices"]
                .as_array()
                .unwrap()
                .iter()
                .all(|entry| entry["device"]["id"] != json!(id))
                .then_some(())
        });
    }
}

/// A scratch catalog whose host follows scripted devices and copies into its own originals
/// folder, the editor over it with Select shown, and an independent client.
struct Scene {
    dir: PathBuf,
    editor: Editor,
    client: Client,
    devices: ScriptedDevices,
    originals: PathBuf,
}

/// The scene, with connected devices turned on through `flags.set` when `flag`, the flags read as
/// the launch reads them, and what showing Select reads answered.
fn scene(name: &str, flag: bool) -> Scene {
    let dir = temp_dir(&format!("connected-camera-{name}"))
        .canonicalize()
        .unwrap();
    let catalog = dir.join("catalog.sqlite");
    OwnerHandle::read_no_host_mounts(&catalog);
    let devices = ScriptedDevices::new();
    let originals = dir.join("originals");
    let (owner, join) = OwnerHandle::start_with_host(
        &catalog,
        Arc::new(ModuleRegistry::builtin()),
        HostConfig {
            preferences_dir: Some(dir.join("config")),
            devices: Some(devices.port()),
            originals_default: Some(originals.clone()),
            ..HostConfig::unconfigured()
        },
    )
    .unwrap();
    let client = Client {
        id: owner.register(),
        owner: owner.clone(),
    };
    if flag {
        client.ok("flags.set", json!({"flag": SOURCES_DEVICES, "value": true}));
    }
    let (mut editor, _) = Editor::new(Boot {
        owner,
        join,
        live_server: None,
        config: Config::default(),
        client: None,
        initial_import: None,
        window: (1440.0, 900.0),
    });
    let _ = editor.update(Message::Sync(SyncMessage::ModulesLoaded(Ok(descriptors()))));
    read_flags(&mut editor);
    let _ = editor.update(Message::Select(SelectMessage::Switch(Shown::Select)));
    answer_reads(&mut editor);
    Scene {
        dir,
        editor,
        client,
        devices,
        originals,
    }
}

fn finish(scene: Scene) {
    let Scene {
        mut editor, dir, ..
    } = scene;
    editor.owner.stop();
    editor.owner_join.take().unwrap().join().unwrap();
    drop(editor);
    let _ = fs::remove_dir_all(dir);
}

/// The bytes of the camera's file `at` (1 to 4): a fixture JPEG with its header.
fn shot(at: u64) -> Vec<u8> {
    fs::read(fixture(&format!("s0/orientation-{at}.jpg"))).unwrap()
}

/// A camera holding four JPEGs and a movie, which Luxforge does not show.
fn camera(name: &str) -> ScriptedDevice {
    let dated = |path: &str, bytes: Vec<u8>, at: u64| {
        ScriptedFile::new(path, bytes)
            .modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_757_671_200 + at))
    };
    (1..=4)
        .fold(ScriptedDevice::camera(name), |device, at| {
            device.file(dated(
                &format!("DCIM/100_FUJI/DSCF000{at}.JPG"),
                shot(at),
                at,
            ))
        })
        .file(dated("DCIM/100_FUJI/DSCF0005.MOV", vec![0; 64], 5))
}

/// Poll the event log as the event sync does and hand the answer to the desktop.
fn poll(editor: &mut Editor) -> SyncResult {
    let own: Vec<String> = editor.sync.own_requests.iter().cloned().collect();
    let polled = sync_now(
        &editor.owner,
        editor.client,
        None,
        editor.sync.sequence,
        &own,
        None,
    )
    .unwrap();
    let _ = editor.update(Message::Sync(SyncMessage::Synced(Ok(polled.clone()))));
    polled
}

/// What the owner's wake does: the staleness check it starts answered, the event log polled, and
/// whatever those asked for — the sources, the view again and its rows — answered as their tasks
/// would. Answers the poll.
fn woken(editor: &mut Editor) -> SyncResult {
    let _ = editor.update(Message::Sync(SyncMessage::Changed));
    if editor.select.check.in_flight() {
        let checked = session_now(&editor.owner, editor.client).map(Box::new);
        let _ = editor.update(Message::Select(SelectMessage::Checked(checked)));
    }
    let polled = poll(editor);
    answer_reads(editor);
    if editor.select.state.loading {
        evaluate(editor);
        read_rows(editor);
    }
    polled
}

/// Press a row or the notice's Browse: the index lane reads the source for this desktop, and it
/// is viewed once the job has ended, its rows read. Answers the `index.refresh` request sent.
fn browse(editor: &mut Editor, source: ReadSource) -> Value {
    let sent = source.refresh_params();
    let _ = editor.update(Message::Select(SelectMessage::Read(source.clone())));
    let job = refresh_now(&editor.owner, editor.client, &source);
    let _ = editor.update(Message::Select(SelectMessage::Reading(job.clone())));
    let job = job.unwrap();
    let record = ended_now(&editor.owner, editor.client, &job).unwrap();
    assert_eq!(record["status"], "ready", "{record}");
    let _ = editor.update(Message::Select(SelectMessage::ReadWatched {
        job,
        result: Ok(record),
    }));
    evaluate(editor);
    let _ = editor.update(Message::Select(SelectMessage::Viewport(Size::new(
        1000.0, 700.0,
    ))));
    read_rows(editor);
    answer_reads(editor);
    sent
}

/// The view an independent client evaluates of `source`, without the revisions it was evaluated
/// at (the client's own `index.refresh` is another), and its rows'
/// items and paths.
fn agents_view(client: &Client, source: &Value) -> (Value, Vec<Value>) {
    let mut view = client.ok("browse.view", json!({ "source": source }));
    let count = view["count"].as_u64().unwrap();
    for at in ["revision", "index_revision"] {
        view.as_object_mut().unwrap().remove(at);
    }
    let rows = client.ok("browse.rows", json!({"from": 0, "count": count.max(1)}));
    let rows = rows["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| json!({"item": row["item"], "path": row["path"], "availability": row["availability"]}))
        .collect();
    (view, rows)
}

/// The view the editor holds, as [`agents_view`] answers an independent client's.
fn editors_view(editor: &Editor) -> (Value, Vec<Value>) {
    let summary = editor.select.state.summary.as_ref().expect("a view");
    let mut view = serde_json::to_value(summary).unwrap();
    for at in ["revision", "index_revision"] {
        view.as_object_mut().unwrap().remove(at);
    }
    let rows = (0..summary.count)
        .map(|position| {
            let row = editor.select.state.rows.row(position).expect("a row read");
            let row = serde_json::to_value(row).unwrap();
            json!({"item": row["item"], "path": row["path"], "availability": row["availability"]})
        })
        .collect();
    (view, rows)
}

/// With `sources.devices` off the desktop asks for no device and shows none: showing Select reads
/// the cards, the volumes and the indexed folders alone, a wake for the devices reads nothing,
/// and the scripted port is never asked for anything.
#[test]
fn connected_camera_flag_off_asks_for_no_device_and_shows_none() {
    owner_calls::take();
    let mut scene = scene("flag-off", false);
    scene.devices.connect(camera("X100VI"));
    let asked = owner_calls::take();
    for method in ["card.list", "volume.list", "index.folders"] {
        assert!(asked.iter().any(|sent| sent == method), "{asked:?}");
    }
    assert!(
        !asked.iter().any(|sent| sent.starts_with("device.")),
        "{asked:?}"
    );

    let editor = &mut scene.editor;
    assert!(!editor.devices_on());
    assert_eq!(editor.select.state.devices, None);
    let sources = &editor.workspace.select.sources;
    assert!(sources.devices.is_empty() && sources.cards.is_empty());
    assert_eq!(editor.workspace.select.card_notice, None);

    // A wake, and the sources read again: still no device asked for.
    woken(editor);
    drop(editor.select_devices_changed());
    assert!(!editor.select.disks.in_flight());
    drop(editor.read_disks());
    answer_reads(editor);
    let asked = owner_calls::take();
    assert!(
        !asked.iter().any(|sent| sent.starts_with("device.")),
        "{asked:?}"
    );
    assert!(editor.workspace.select.sources.devices.is_empty());
    assert_eq!(scene.devices.requests(), []);

    // Turned on by another client while Select is shown: the flags are read again, and the
    // sources with them, which now ask for the devices and list the camera.
    scene
        .client
        .ok("flags.set", json!({"flag": SOURCES_DEVICES, "value": true}));
    let id = device_volume("scripted:X100VI");
    scene
        .client
        .device(&id, "the camera listed", |entry| entry["state"] == "ready");
    assert!(poll(editor).flags);
    read_flags(editor);
    assert!(
        editor.select.disks.in_flight(),
        "the sources are read again"
    );
    answer_reads(editor);
    assert!(owner_calls::take().iter().any(|sent| sent == "device.list"));
    let row = &editor.workspace.select.sources.devices[0];
    assert_eq!(row.name, "X100VI");
    assert_eq!(row.count, Count::Total("4".into()));
    // It was connected before the desktop first asked: no notice.
    assert_eq!(editor.workspace.select.card_notice, None);
    finish(scene);
}

/// A camera connected while Select is shown reaches the section and its notice through the
/// owner's wake, with nothing polled. Browse sends the `index.refresh` and `browse.view` an
/// independent client sends and holds the view that client is answered; `P` picks the file an
/// agent's `pick.list` then names by its locator; and Develop N plans what an agent's plan of the
/// same view says, says the camera's sentence with no Leave them choice, sends `copy_to_originals`
/// and leaves the photograph pointing at a copy of the camera's bytes in the originals folder.
#[test]
fn connected_camera_browse_pick_and_develop_send_what_an_independent_client_sends() {
    let mut scene = scene("journey", true);
    let editor = &mut scene.editor;
    assert!(editor.devices_on());
    assert_eq!(
        editor
            .select
            .state
            .devices
            .as_ref()
            .map(|list| list.supported),
        Some(true)
    );
    assert!(editor.workspace.select.sources.devices.is_empty());

    // Connected: the owner's event, the desktop's poll, the sources read again.
    let id = device_volume(scene.devices.connect(camera("X100VI")).as_str());
    scene
        .client
        .device(&id, "the camera listed", |entry| entry["state"] == "ready");
    assert!(!editor.select.disks.in_flight(), "nothing reads on its own");
    assert!(woken(editor).devices, "the connection is an event");
    let row = editor.workspace.select.sources.devices[0].clone();
    assert_eq!(row.name, "X100VI");
    assert_eq!(row.count, Count::Total("4".into()));
    assert_eq!((row.secondary.clone(), row.note.clone()), (None, None));
    let source = ReadSource::Device {
        device_id: id.clone(),
        name: "X100VI".into(),
    };
    assert_eq!(row.press, Some(SourcePress::Read(source.clone())));
    let notice = editor
        .workspace
        .select
        .card_notice
        .clone()
        .expect("a notice");
    assert_eq!(notice.title, "X100VI connected");
    assert_eq!(notice.body, "4 photographs. Nothing is copied or changed.");
    assert_eq!(notice.browse, source);

    // Browse: the request an independent client sends, and the view it is answered.
    let device = json!({"kind": "device", "device_id": id});
    let sent = browse(editor, notice.browse);
    assert_eq!(sent, json!({ "source": device }));
    assert_eq!(
        editor.workspace.select.card_notice, None,
        "browsing answers it"
    );
    let query = editor.select.state.query.clone().unwrap();
    assert_eq!(
        query.source,
        ViewSource::Device {
            device_id: id.clone()
        }
    );
    let again = scene.client.ok("index.refresh", sent);
    let again = ended_now(
        &scene.client.owner,
        scene.client.id,
        again["job_id"].as_str().expect("a job"),
    )
    .unwrap();
    assert_eq!(again["status"], "ready", "{again}");
    let (view, rows) = editors_view(editor);
    assert_eq!(
        (view.clone(), rows.clone()),
        agents_view(&scene.client, &device)
    );
    assert_eq!(view["count"], 4);
    let title = &editor.workspace.select.title;
    assert_eq!(title.name, "X100VI");
    assert_eq!(title.summary, "4 photographs \u{b7} 1 item not shown");
    assert!(editor.workspace.select.sources.devices[0].selected);

    // P on the first frame: the pick an agent reads back, by the file's locator.
    let cell = editor
        .select
        .layout
        .cell(editor.select.layout.cell_of_item(0).unwrap());
    let _ = editor.update(Message::Select(SelectMessage::Press(GridPress {
        cell: cell.cell,
        item: cell.item,
        span: cell.span,
        modifiers: PressModifiers::default(),
        double: false,
    })));
    let _ = editor.update(Message::Select(SelectMessage::Pick));
    let library = editor.select.library.clone().expect("a pick sent");
    assert_eq!(library["method"], "pick.set");
    assert_eq!(library["params"]["targets"], json!({"kind": "selection"}));
    assert_eq!(library["params"]["picked"], true);
    assert_eq!(library["params"]["mutation"]["actor"], "desktop");
    assert!(library["error"].is_null(), "{library}");
    evaluate(editor);
    read_rows(editor);
    let picks = scene.client.ok("pick.list", json!({}));
    let picks = picks["picks"].as_array().unwrap();
    assert_eq!(picks.len(), 1, "{picks:?}");
    assert_eq!(picks[0]["path"], rows[0]["path"]);
    assert!(
        picks[0]["path"]
            .as_str()
            .is_some_and(|path| path.starts_with("device:")),
        "{picks:?}"
    );

    // Develop N: the plan an agent's own view of the camera plans, the camera's sentence, no
    // Leave them choice, and the request an agent writes for a copy.
    scene.devices.clear_requests();
    editor.develop.frames.paused = true;
    let _ = editor.update(Message::Develop(DevelopMessage::Open));
    let serial = editor.develop.plan_serial;
    let planned = plan_now(&editor.owner, editor.client);
    let plan = planned.as_ref().expect("a plan").0.clone();
    let _ = editor.update(Message::Develop(DevelopMessage::Planned {
        serial,
        result: planned,
    }));
    scene
        .client
        .ok("browse.view", serde_json::to_value(&query).unwrap());
    let agents: DevelopPlan =
        serde_json::from_value(scene.client.ok("pick.plan", json!({}))).unwrap();
    assert_eq!(plan, agents);
    let removable = &plan.events[0].removable[0];
    assert_eq!(removable.kind, RemovableKind::Device);
    assert_eq!((removable.label.as_str(), removable.count), ("X100VI", 1));
    assert_eq!(
        scene.devices.requests(),
        [],
        "a plan asks the camera for nothing"
    );
    // The folder is said by its whole path, or from the home folder when it is inside it.
    let model = editor.workspace.develop.confirm.clone().expect("open");
    assert_eq!(model.title, "Develop 1 pick");
    assert_eq!(model.notes.len(), 1, "{:?}", model.notes);
    assert!(
        model.notes[0].starts_with("1 photograph will be copied from X100VI to ")
            && model.notes[0].contains("originals ("),
        "{:?}",
        model.notes
    );
    assert_eq!(model.leave, None, "a camera's picks are never left on it");
    assert_eq!(model.refusal, None);

    let _ = editor.update(Message::Develop(DevelopMessage::Confirm));
    let sent = editor.develop.last.request.clone().expect("a Develop sent");
    assert_eq!(sent["copy_to_originals"], true);
    assert!(sent.get("confirm_removable").is_none(), "{sent}");
    assert_eq!(sent["mutation"]["actor"], "desktop");
    assert_eq!(
        sent["into"],
        json!([{"event_id": plan.events[0].event_id, "folder": plan.events[0].folder}])
    );
    let job = develop_now(&editor.owner, editor.client, sent).expect("a Develop started");
    let _ = editor.update(Message::Develop(DevelopMessage::Started(Ok(job.clone()))));
    let record = ended_now(&editor.owner, editor.client, &job);
    let _ = editor.update(Message::Develop(DevelopMessage::Ended {
        job,
        result: record.clone(),
    }));
    let record = record.unwrap();
    assert_eq!(record["status"], "ready", "{record}");
    let developed = record["result"]["developed"].as_array().unwrap();
    assert_eq!(developed.len(), 1, "{record}");
    assert_eq!(record["result"]["failed"], json!([]));

    // The catalog an independent client reads: no pick left, the photograph's original the copy
    // in the originals folder, with the camera's bytes; the camera was asked only for that file.
    assert_eq!(scene.client.ok("pick.list", json!({}))["picks"], json!([]));
    let copy = PathBuf::from(developed[0]["copied_to"].as_str().expect("a copy"));
    assert!(copy.starts_with(&scene.originals), "{}", copy.display());
    assert_eq!(copy.file_name().unwrap(), "DSCF0001.JPG");
    assert_eq!(fs::read(&copy).unwrap(), shot(1));
    let state = scene
        .client
        .ok("asset.state", json!({"asset_id": developed[0]["asset_id"]}));
    assert_eq!(state["asset"]["locator"], developed[0]["copied_to"]);
    let asked = scene.devices.requests();
    assert!(!asked.is_empty());
    assert!(
        asked.iter().all(|(_, request)| !matches!(
            request,
            ScriptedRequest::List | ScriptedRequest::Thumbnail { .. }
        )),
        "{asked:?}"
    );
    assert!(!editor.select_shown(), "Develop opens on what it developed");
    finish(scene);
}

/// A camera taken away leaves the section through the owner's wake; the view of it stays on
/// screen from the index, every frame offline as an unmounted volume's is, as an independent
/// client's view of it says; its pick stays picked, and Develop N counts it offline and sends
/// nothing to the camera. Connected again, it is back in the section with its pick.
#[test]
fn connected_camera_taken_away_leaves_its_view_offline_and_its_picks_picked() {
    let mut scene = scene("taken-away", true);
    let editor = &mut scene.editor;
    let port = scene.devices.connect(camera("X100VI"));
    let id = device_volume(port.as_str());
    scene
        .client
        .device(&id, "the camera listed", |entry| entry["state"] == "ready");
    woken(editor);
    let source = ReadSource::Device {
        device_id: id.clone(),
        name: "X100VI".into(),
    };
    let device = json!({"kind": "device", "device_id": id});
    browse(editor, source);
    let (_, rows) = editors_view(editor);
    scene.client.ok(
        "pick.set",
        json!({"targets": {"kind": "paths", "paths": [rows[1]["path"]]}, "picked": true,
            "mutation": {"request_id": "agent-pick", "actor": "agent"}}),
    );
    woken(editor);
    assert_eq!(editor.select.state.summary.as_ref().unwrap().picked, 1);

    scene.devices.disconnect(&port);
    scene.client.gone(&id);
    let polled = woken(editor);
    assert!(polled.devices, "leaving is an event");
    assert!(editor.workspace.select.sources.devices.is_empty());
    assert_eq!(editor.workspace.select.card_notice, None);
    let summary = editor.select.state.summary.clone().unwrap();
    assert_eq!(
        summary.query.source,
        ViewSource::Device {
            device_id: id.clone()
        }
    );
    assert_eq!(
        (summary.count, summary.unavailable, summary.picked),
        (4, 4, 1)
    );
    let (view, offline) = editors_view(editor);
    assert_eq!((view, offline.clone()), agents_view(&scene.client, &device));
    assert!(
        offline.iter().all(|row| row["availability"] == "offline"),
        "{offline:?}"
    );
    for position in 0..4 {
        let row = editor.select.state.rows.row(position).unwrap();
        assert_eq!(cell_facts(row).availability, Availability::Offline);
    }
    let title = &editor.workspace.select.title;
    assert_eq!(title.name, "X100VI");
    assert_eq!(title.summary, "4 photographs \u{b7} offline");
    assert_eq!(title.picks, 1);
    assert_eq!(
        scene.client.ok("pick.list", json!({}))["picks"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );

    // Develop N: the pick is offline, nothing is copied, and the camera is asked for nothing.
    scene.devices.clear_requests();
    let _ = editor.update(Message::Develop(DevelopMessage::Open));
    let serial = editor.develop.plan_serial;
    let planned = plan_now(&editor.owner, editor.client);
    let plan = planned.as_ref().expect("a plan").0.clone();
    let _ = editor.update(Message::Develop(DevelopMessage::Planned {
        serial,
        result: planned,
    }));
    assert_eq!((plan.count, plan.offline), (1, 1));
    assert!(plan.events.iter().all(|event| event.removable.is_empty()));
    let _ = editor.update(Message::Develop(DevelopMessage::Cancel));
    assert_eq!(scene.devices.requests(), []);

    // Connected again: back in the section, offered by its notice, its pick its row's.
    scene.devices.connect(camera("X100VI"));
    scene
        .client
        .device(&id, "the camera listed again", |entry| {
            entry["state"] == "ready"
        });
    woken(editor);
    assert_eq!(editor.workspace.select.sources.devices.len(), 1);
    assert_eq!(
        editor
            .workspace
            .select
            .card_notice
            .as_ref()
            .map(|notice| notice.title.as_str()),
        Some("X100VI connected")
    );
    let summary = editor.select.state.summary.clone().unwrap();
    assert_eq!(
        (summary.count, summary.unavailable, summary.picked),
        (4, 0, 1)
    );
    assert_eq!(
        editor.workspace.select.title.summary,
        "4 photographs \u{b7} 1 item not shown"
    );
    finish(scene);
}

/// A locked phone is a row that says what it waits for and does nothing, with no notice; once the
/// core reports it unlocked, through the same wake, it is browsable and offered. Not now puts the
/// notice away and leaves the row.
#[test]
fn connected_camera_locked_phone_becomes_browsable_when_the_core_reports_it_unlocked() {
    let mut scene = scene("locked", true);
    let editor = &mut scene.editor;
    let port = scene.devices.connect(
        ScriptedDevice::phone("iPhone")
            .locked()
            .file(ScriptedFile::new("DCIM/100APPLE/IMG_0001.JPG", shot(1))),
    );
    let id = device_volume(port.as_str());
    scene
        .client
        .device(&id, "the locked phone", |entry| entry["state"] == "locked");
    assert!(
        woken(editor).devices,
        "a locked phone connecting is an event"
    );
    let row = editor.workspace.select.sources.devices[0].clone();
    assert_eq!(row.name, "iPhone");
    let computer = if cfg!(target_os = "macos") {
        "Mac"
    } else {
        "computer"
    };
    assert_eq!(
        row.note,
        Some(format!("Unlock the iPhone and trust this {computer}"))
    );
    assert_eq!((row.press.clone(), row.count.clone()), (None, Count::None));
    assert!(row.dimmed);
    assert_eq!(editor.workspace.select.card_notice, None);
    assert_eq!(
        scene.devices.requests(),
        [],
        "a locked phone is asked nothing"
    );

    scene.devices.unlock(&port);
    scene
        .client
        .device(&id, "the phone listed", |entry| entry["state"] == "ready");
    woken(editor);
    let row = editor.workspace.select.sources.devices[0].clone();
    assert_eq!((row.note.clone(), row.dimmed), (None, false));
    assert_eq!(row.count, Count::Total("1".into()));
    assert!(matches!(row.press, Some(SourcePress::Read(_))));
    let notice = editor
        .workspace
        .select
        .card_notice
        .clone()
        .expect("a notice");
    assert_eq!(notice.title, "iPhone connected");

    let _ = editor.update(Message::Select(SelectMessage::DismissCard));
    assert_eq!(editor.workspace.select.card_notice, None);
    assert_eq!(editor.workspace.select.sources.devices.len(), 1);
    finish(scene);
}

/// A camera that offers no part reads says so beside its name, as `device.list` reports it, and
/// is browsable all the same.
#[test]
fn connected_camera_without_part_reads_says_it_reads_whole_files() {
    let mut scene = scene("whole-files", true);
    let editor = &mut scene.editor;
    let port = scene
        .devices
        .connect(camera("Old Camera").without_part_reads());
    let id = device_volume(port.as_str());
    let entry = scene
        .client
        .device(&id, "the camera listed", |entry| entry["state"] == "ready");
    assert_eq!(entry["part_reads"], false, "{entry}");
    woken(editor);
    let row = editor.workspace.select.sources.devices[0].clone();
    assert_eq!(row.name, "Old Camera");
    assert_eq!(row.secondary.as_deref(), Some("reading whole files"));
    assert_eq!(row.count, Count::Total("4".into()));
    assert!(matches!(row.press, Some(SourcePress::Read(_))) && !row.dimmed);
    finish(scene);
}
