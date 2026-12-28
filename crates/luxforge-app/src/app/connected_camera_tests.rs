//! Cameras and phones connected by cable in Select and Develop N, against a real owner whose host
//! serves the core's scripted device port (`docs/design/connected-cameras.md`): the Cameras and
//! cards section lists a device as `device.list` answers an independent client, the connection
//! notice offers it, pressing it sends `index.refresh` then `browse.view` with the device's source,
//! the view names the device and what it does not show, Info places a file by the device's name and
//! its folder, a disconnect takes the row and leaves the view offline, and Develop N copies the
//! picks into the originals folder with no Leave choice. The owner's wake reaches the desktop
//! through its real event sync. With `sources.devices` off the desktop never asks for devices.
use super::*;
use crate::app::{
    message::select::SelectMessage,
    select::{Disks, disks_now},
    tasks::sync_now,
};
use crate::state::{
    develop::{breadcrumb, decimal_bytes},
    select::{Connected, Count, InfoModel, ReadSource, SourceIcon, SourcePress},
};
use luxforge_core::{
    catalog_types::{ConnectedState, DeviceKey, DeviceList, DeviceLocator, FilePlace, IndexSource},
    device_source::DevicePortStarter,
    flags::{LaunchFlags, SOURCES_DEVICES},
};
use luxforge_devices::{
    DeviceId,
    scripted::{ScriptedDevice, ScriptedDevices, ScriptedFile, ScriptedRequest},
};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

const CAMERA: &str = "X100VI";
const FOLDER: &str = "DCIM/100_FUJI";

/// The scene: an owner with `sources.devices` on, serving the scripted port, with `<dir>/config`
/// for preferences and `<dir>/Pictures` as its Pictures folder; the editor over it in Select; and
/// the port once the owner has started it.
struct Devices {
    scene: Scene,
    port: Arc<ScriptedDevices>,
}

fn devices_scene(name: &str, asks: bool) -> Devices {
    let dir = temp_dir(&format!("connected-camera-{name}"))
        .canonicalize()
        .unwrap();
    let catalog = dir.join("catalog.sqlite");
    drop(EditorService::open(&catalog).unwrap());
    let slot: Arc<Mutex<Option<Arc<ScriptedDevices>>>> = Arc::default();
    let starter = {
        let slot = slot.clone();
        DevicePortStarter::new(move |events| {
            let port = Arc::new(ScriptedDevices::new(events));
            *slot.lock().unwrap() = Some(port.clone());
            port
        })
    };
    let host = luxforge_core::HostConfig {
        launch_flags: LaunchFlags::resolve(None, &[(SOURCES_DEVICES, json!(true), "test")]),
        devices: Some(starter),
        preferences_dir: Some(dir.join("config")),
        pictures_dir: Some(dir.join("Pictures")),
        ..luxforge_core::HostConfig::unconfigured()
    };
    let (owner, join) = OwnerHandle::start_with_host(
        &catalog,
        Arc::new(luxforge_core::ModuleRegistry::builtin()),
        host,
    )
    .unwrap();
    let client = Client {
        id: owner.register(),
        owner: owner.clone(),
    };
    let (mut editor, _) = Editor::new(Boot {
        owner,
        join,
        live_server: None,
        config: Config::default(),
        client: None,
        initial_import: None,
        window: (1440.0, 900.0),
    });
    // As a launch with the flag on and a device backend decides; the default configuration's
    // flag is off.
    editor.select.devices = asks;
    let _ = editor.update(Message::Sync(SyncMessage::ModulesLoaded(Ok(descriptors()))));
    let _ = editor.update(Message::Select(SelectMessage::Switch(Shown::Select)));
    answer_reads(&mut editor);
    let _ = editor.update(Message::Select(SelectMessage::Viewport(Size::new(
        1000.0, 700.0,
    ))));
    // The owner started the port as Select first asked about the disk.
    let port = slot.lock().unwrap().clone().expect("the port started");
    Devices {
        scene: Scene {
            dir,
            editor,
            client,
            files: Vec::new(),
        },
        port,
    }
}

/// Four fixture JPEGs in the camera's [`FOLDER`], and a video Luxforge does not read.
fn camera() -> ScriptedDevice {
    ScriptedDevice::camera(CAMERA)
        .files((1..=4).map(|at| {
            ScriptedFile::new(
                &format!("{FOLDER}/DSCF000{at}.JPG"),
                fs::read(fixture(&format!("s0/orientation-{at}.jpg"))).unwrap(),
            )
        }))
        .file(ScriptedFile::new(
            &format!("{FOLDER}/DSCF0005.MOV"),
            vec![0; 4096],
        ))
}

/// The independent client's `device.list`.
fn listed(client: &Client) -> DeviceList {
    serde_json::from_value(client.ok("device.list", json!({}))).unwrap()
}

/// Wait until the owner lists the device `id` ready with its listing's count, as the independent
/// client reads it.
fn wait_listed(client: &Client, id: DeviceId) {
    wait_until("the device listed", || {
        listed(client).devices.iter().any(|device| {
            device.device.id == DeviceKey(id)
                && device.state == ConnectedState::Ready
                && device.files.is_some()
        })
    });
}

/// One poll of the event log, as the owner's wake starts it, handed back as its task would, and
/// Select's reads it started answered.
fn woken(editor: &mut Editor) -> bool {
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
    let watched = polled.index_watch;
    let _ = editor.update(Message::Sync(SyncMessage::Synced(Ok(polled))));
    answer_reads(editor);
    watched
}

/// Connect the camera, wait for its listing, and let the owner's wake reach Select.
fn connect(devices: &mut Devices) -> DeviceId {
    let id = devices.port.connect(camera());
    wait_listed(&devices.scene.client, id);
    assert!(
        woken(&mut devices.scene.editor),
        "the owner announced the device"
    );
    id
}

/// Press the device's row, and run the `index.refresh` it sends and the view it then reads, as
/// their tasks would. Answers the refresh's parameters.
fn browse(editor: &mut Editor, source: ReadSource) -> Value {
    let params = source.refresh_params();
    let _ = editor.update(Message::Select(SelectMessage::Read(source.clone())));
    let job = refresh_now(&editor.owner, editor.client, &source);
    let _ = editor.update(Message::Select(SelectMessage::Reading(job.clone())));
    let job = job.unwrap();
    let record = wait_job(editor, &job);
    assert_eq!(record["status"], "ready", "{record}");
    let _ = editor.update(Message::Select(SelectMessage::ReadWatched {
        job,
        result: Ok(record),
    }));
    evaluate(editor);
    answer_reads(editor);
    read_rows(editor);
    params
}

fn wait_job(editor: &Editor, job: &str) -> Value {
    let mut record = Value::Null;
    wait_until("the device's index.refresh to end", || {
        record = editor
            .owner
            .call(
                editor.client,
                luxforge_core::ApiRequest {
                    id: format!("job-{job}"),
                    method: "job.read".into(),
                    params: json!({"job_id": job}),
                    token: None,
                },
            )
            .unwrap()
            .result
            .unwrap_or(Value::Null);
        !matches!(record["status"].as_str(), Some("queued" | "running"))
    });
    record
}

/// The device's row in Cameras and cards.
fn device_row(editor: &Editor) -> Option<crate::state::select::SourceRow> {
    editor
        .workspace
        .select
        .sources
        .cards
        .iter()
        .find(|row| row.name == CAMERA)
        .cloned()
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The section lists the camera as `device.list` answers the independent client, by its own name
/// with its count; the camera connected while Select was shown gets the notice, with Browse; and
/// `card.list`, `volume.list`, `index.folders` and `device.list` are read in one owner task.
#[test]
fn connected_camera_is_listed_with_its_count_and_offered_by_the_notice() {
    let mut devices = devices_scene("listed", true);
    let editor = &mut devices.scene.editor;
    assert_eq!(
        editor.select.state.devices,
        Some(DeviceList {
            supported: true,
            devices: Vec::new()
        }),
        "the first read asked for devices"
    );
    assert!(device_row(editor).is_none());
    assert!(editor.workspace.select.card_notice.is_none());
    let id = connect(&mut devices);
    let editor = &devices.scene.editor;
    let agents = listed(&devices.scene.client);
    assert_eq!(editor.select.state.devices.as_ref(), Some(&agents));
    let row = device_row(editor).expect("the camera's row");
    assert_eq!(row.icon, SourceIcon::Camera);
    assert_eq!(row.count, Count::Total("4".into()));
    assert_eq!(row.secondary, None);
    assert!(!row.dimmed);
    let source = ReadSource::Device {
        device_id: DeviceKey(id),
        name: CAMERA.into(),
    };
    assert_eq!(row.press, Some(SourcePress::Read(source.clone())));
    let notice = editor.workspace.select.card_notice.clone().expect("notice");
    assert_eq!(notice.title, "X100VI connected");
    assert_eq!(notice.body, "4 photos. Nothing is copied or changed.");
    assert_eq!(notice.browse, Some(source));
    // One read answers the whole section.
    let Disks { devices: read, .. } = *disks_now(&editor.owner, editor.client, true).unwrap();
    assert_eq!(read, Some(agents));
    finish(devices.scene);
}

/// Browsing a camera whose card is still being read views it as soon as the owner has taken the
/// request, without waiting for its listing to end, and says nothing went wrong; the rest arrive
/// in the view as they are listed.
#[test]
fn connected_camera_browses_while_its_card_is_still_being_read() {
    let mut devices = devices_scene("growing", true);
    let id = devices.port.connect(camera().reporting(2));
    let key = DeviceKey(id);
    wait_until("the first two photos", || {
        listed(&devices.scene.client)
            .devices
            .iter()
            .any(|device| device.readable && device.files == Some(2))
    });
    let editor = &mut devices.scene.editor;
    assert!(woken(editor));
    let row = device_row(editor).expect("the camera's row");
    assert_eq!(row.secondary.as_deref(), Some("2 photos so far\u{2026}"));
    let Some(SourcePress::Read(source)) = row.press else {
        panic!("pressable");
    };
    let _ = editor.update(Message::Select(SelectMessage::Read(source.clone())));
    let job = refresh_now(&editor.owner, editor.client, &source);
    assert!(job.is_ok(), "{job:?}");
    let _ = editor.update(Message::Select(SelectMessage::Reading(job)));
    assert!(editor.select.reading.is_none(), "nothing is waited for");
    evaluate(editor);
    answer_reads(editor);
    assert_eq!(
        editor
            .select
            .state
            .query
            .as_ref()
            .map(|query| &query.source),
        Some(&ViewSource::Device { device_id: key })
    );
    // The device counts a file as it is reported, a moment before the index holds its row, so the
    // view may be asked for in between; the owner's wake then evaluates it again.
    wait_until("the first two photos in the view", || {
        woken(editor);
        evaluate(editor);
        summary(editor).count == 2
    });

    devices.port.complete(id);
    wait_listed(&devices.scene.client, id);
    let editor = &mut devices.scene.editor;
    woken(editor);
    evaluate(editor);
    assert_eq!(summary(editor).count, 4);
    finish(devices.scene);
}

/// With `sources.devices` off the desktop never asks: its reads carry no `device.list`, and a
/// connected camera has no row and no notice, though the owner lists it to any client that asks.
#[test]
fn connected_camera_flag_off_asks_for_no_devices() {
    let mut devices = devices_scene("flag-off", false);
    let id = devices.port.connect(camera());
    wait_listed(&devices.scene.client, id);
    let editor = &mut devices.scene.editor;
    woken(editor);
    let _ = editor.update(Message::Select(SelectMessage::Switch(Shown::Select)));
    answer_reads(editor);
    assert_eq!(
        editor.select.state.devices, None,
        "device.list was never read"
    );
    assert!(device_row(editor).is_none());
    assert!(editor.workspace.select.card_notice.is_none());
    let Disks { devices: read, .. } = *disks_now(&editor.owner, editor.client, false).unwrap();
    assert_eq!(read, None);
    finish(devices.scene);
}

/// A locked phone's row says what to do and cannot be pressed; its notice offers no Browse.
#[test]
fn connected_camera_locked_phone_is_not_pressable() {
    let mut devices = devices_scene("locked", true);
    let id = devices
        .port
        .connect(ScriptedDevice::phone("iPhone").locked());
    wait_until("the phone listed locked", || {
        listed(&devices.scene.client).devices.iter().any(|device| {
            device.device.id == DeviceKey(id) && device.state == ConnectedState::Locked
        })
    });
    let editor = &mut devices.scene.editor;
    woken(editor);
    let row = editor
        .workspace
        .select
        .sources
        .cards
        .iter()
        .find(|row| row.name == "iPhone")
        .cloned()
        .expect("the phone's row");
    assert_eq!(row.icon, SourceIcon::Phone);
    assert_eq!(row.press, None, "a locked phone is not pressable");
    assert_eq!(
        row.secondary.as_deref(),
        Some("Unlock iPhone and trust this Mac")
    );
    let notice = editor.workspace.select.card_notice.clone().expect("notice");
    assert_eq!(notice.title, "iPhone connected");
    assert_eq!(notice.browse, None);
    finish(devices.scene);
}

/// Pressing the row sends `index.refresh` with the device's source, as an independent client
/// writes it, then `browse.view` with the device's view source; the title names the camera and the
/// item it does not show; Info places a file by the camera's name and folder and offers no path;
/// the device was only listed and read. Disconnected, the row leaves, the view stays with the
/// status line saying so, and its cells are offline.
#[test]
fn connected_camera_browses_and_goes_offline_when_disconnected() {
    let mut devices = devices_scene("browse", true);
    let id = connect(&mut devices);
    let key = DeviceKey(id);
    let editor = &mut devices.scene.editor;
    let params = browse(
        editor,
        ReadSource::Device {
            device_id: key,
            name: CAMERA.into(),
        },
    );
    assert_eq!(
        params,
        json!({"source": {"kind": "device", "device_id": key.to_hex()}})
    );
    assert_eq!(
        serde_json::to_value(IndexSource::Device { device_id: key }).unwrap(),
        params["source"],
        "the core's own source"
    );
    let query = editor.select.state.query.clone().expect("a view");
    assert_eq!(query.source, ViewSource::Device { device_id: key });
    assert!(
        editor.workspace.select.card_notice.is_none(),
        "browsing answers the notice"
    );
    let title = &editor.workspace.select.title;
    assert_eq!(title.name, CAMERA);
    assert!(
        title
            .summary
            .contains("1 other item not shown (video and formats Luxforge does not read)"),
        "{}",
        title.summary
    );
    assert_eq!(summary(editor).count, 4);
    assert!(device_row(editor).is_some_and(|row| row.selected));

    // Info of the first file.
    let layout = &editor.select.layout;
    let cell = layout.cell(layout.cell_of_item(0).expect("a cell"));
    let _ = editor.update(Message::Select(SelectMessage::Press(
        luxforge_ui::GridPress {
            cell: cell.cell,
            item: cell.item,
            span: cell.span,
            modifiers: luxforge_ui::PressModifiers::default(),
            double: false,
        },
    )));
    answer_reads(editor);
    let InfoModel::One(info) = editor.workspace.select.info.clone() else {
        panic!("one item's Info: {:?}", editor.workspace.select.info);
    };
    let folder = info
        .metadata
        .iter()
        .find(|(label, _)| label == "Folder")
        .map(|(_, value)| value.clone());
    assert_eq!(folder.as_deref(), Some("X100VI \u{203a} DCIM/100_FUJI"));
    assert!(
        info.metadata
            .iter()
            .all(|(_, value)| !value.starts_with('/') && !value.contains("device:")),
        "no path on disk and no stored locator: {:?}",
        info.metadata
    );
    for request in devices.port.requests(id) {
        assert!(
            matches!(
                request,
                ScriptedRequest::List
                    | ScriptedRequest::Read { .. }
                    | ScriptedRequest::Thumbnail { .. }
            ),
            "the camera was sent {request:?}"
        );
    }

    // Disconnected.
    devices.port.disconnect(id);
    wait_until("the device gone", || {
        listed(&devices.scene.client)
            .devices
            .iter()
            .all(|device| device.device.id != key)
    });
    let editor = &mut devices.scene.editor;
    assert!(woken(editor));
    assert!(device_row(editor).is_none(), "the row left");
    assert_eq!(
        editor
            .select
            .state
            .query
            .as_ref()
            .map(|query| &query.source),
        Some(&ViewSource::Device { device_id: key }),
        "the view stays"
    );
    assert!(
        editor
            .workspace
            .select
            .status
            .line
            .starts_with("X100VI disconnected \u{b7} "),
        "{}",
        editor.workspace.select.status.line
    );
    assert_eq!(editor.workspace.select.title.name, CAMERA);
    // The view read again says its files are offline.
    if editor.select.state.query.is_some() && editor.select.state.loading {
        evaluate(editor);
    }
    // The index lane marks them just after the camera has left the owner's list.
    wait_until("the camera's cells offline", || {
        let query = editor.select.state.query.clone().unwrap();
        let _ = editor.evaluate(query);
        evaluate(editor);
        read_rows(editor);
        editor.select.state.rows.row(0).map(|row| row.availability)
            == Some(luxforge_core::catalog_types::FileAvailability::Offline)
    });
    finish(devices.scene);
}

/// Develop N over two of the camera's picks says the camera's sentence — copied to the originals
/// folder, up to the plan's bytes — with no Leave choice and "Nothing on the camera changes.", as
/// the independent client's `pick.plan` answers; Develop sends `copy_to_originals` and no
/// `confirm_removable`; the copies in the originals folder are the camera's bytes and the catalog
/// names them.
#[test]
fn connected_camera_develop_copies_picks_without_a_leave_choice() {
    let mut devices = devices_scene("develop", true);
    let id = connect(&mut devices);
    let key = DeviceKey(id);
    let scene = &mut devices.scene;
    browse(
        &mut scene.editor,
        ReadSource::Device {
            device_id: key,
            name: CAMERA.into(),
        },
    );
    let places: Vec<String> = [1, 2]
        .iter()
        .map(|at| {
            DeviceLocator::new(key, &format!("{FOLDER}/DSCF000{at}.JPG"))
                .unwrap()
                .to_stored()
        })
        .collect();
    scene.client.ok(
        "pick.set",
        json!({"targets": {"kind": "paths", "paths": places}, "picked": true,
            "mutation": scene.client.mutation()}),
    );
    let query = scene.editor.select.state.query.clone().unwrap();
    let _ = scene.editor.evaluate(query.clone());
    evaluate(&mut scene.editor);
    read_rows(&mut scene.editor);

    let editor = &mut scene.editor;
    editor.develop.frames.paused = true;
    send(editor, DevelopMessage::Open);
    let plan = answer_plan(editor);
    scene
        .client
        .ok("browse.view", serde_json::to_value(&query).unwrap());
    let agents: DevelopPlan =
        serde_json::from_value(scene.client.ok("pick.plan", json!({}))).unwrap();
    assert_eq!(plan, agents, "the confirmation is the core's own plan");
    let on_camera = &plan.events[0].removable[0];
    assert_eq!((on_camera.label.as_str(), on_camera.count), (CAMERA, 2));
    let originals = scene.dir.join("Pictures").join("Luxforge");
    let editor = &mut scene.editor;
    let model = editor.workspace.develop.confirm.clone().expect("open");
    assert_eq!(model.leave, None, "a camera offers no Leave");
    assert_eq!(
        model.notes,
        [format!(
            "2 photos will be copied from {CAMERA} to {} ({}).",
            breadcrumb(&originals),
            decimal_bytes(on_camera.bytes)
        )]
    );
    assert_eq!(model.footnote, "Nothing on the camera changes.");
    send(editor, DevelopMessage::Confirm);
    let mut sent = editor.develop.last.request.clone().expect("a Develop sent");
    sent.as_object_mut().unwrap().remove("mutation");
    assert_eq!(sent["copy_to_originals"], true, "{sent}");
    assert!(sent.get("confirm_removable").is_none(), "{sent}");
    let record = run_develop(editor);
    assert_eq!(record["status"], "ready", "{record}");
    let report: DevelopReport = serde_json::from_value(record["result"].clone()).unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.developed.len(), 2);
    for developed in &report.developed {
        let FilePlace::Device(locator) = &developed.path else {
            panic!("a camera's pick: {:?}", developed.path);
        };
        let at: u32 = locator.name()[7..8].parse().unwrap();
        let copy = developed.copied_to.clone().expect("copied");
        assert!(copy.starts_with(&originals), "{copy:?}");
        assert_eq!(
            sha(&fs::read(&copy).unwrap()),
            sha(&fs::read(fixture(&format!("s0/orientation-{at}.jpg"))).unwrap()),
            "the copy is the camera's bytes"
        );
        let locator = scene
            .client
            .ok("asset.state", json!({"asset_id": developed.asset_id}))["asset"]["locator"]
            .clone();
        assert_eq!(locator, json!(copy), "the catalog names the copy");
    }
    finish(devices.scene);
}

/// Copy all to folder… is offered while the camera is shown and by its notice, and sends
/// `device.sync` for the folder chosen: the title bar says it copies, the folder then holds the
/// camera's layout, the notice says how many, and nothing is in the catalog.
#[test]
fn connected_camera_copies_everything_to_a_chosen_folder() {
    use crate::app::select_copy_all::copy_all_now;
    use crate::state::select_copy_all::CopyAllModel;
    let mut devices = devices_scene("copy-all", true);
    let id = connect(&mut devices);
    let key = DeviceKey(id);
    let folder = devices.scene.dir.join("Backup");
    let editor = &mut devices.scene.editor;
    assert_eq!(editor.workspace.select.title.copy_all, None);
    let source = ReadSource::Device {
        device_id: key,
        name: CAMERA.into(),
    };
    browse(editor, source);
    assert_eq!(
        editor.workspace.select.title.copy_all,
        Some(CopyAllModel::Offer {
            source: Connected::Device(key),
            name: CAMERA.into(),
            narrowed: None,
        })
    );

    // Dismissing the dialog starts nothing.
    let picked = |folder| {
        Message::Select(SelectMessage::CopyAllPicked {
            source: Connected::Device(key),
            name: CAMERA.into(),
            narrowed: None,
            folder,
        })
    };
    let _ = editor.update(picked(None));
    assert!(editor.select.state.copying.is_empty());

    let _ = editor.update(picked(Some(folder.clone())));
    let started = copy_all_now(
        &editor.owner,
        editor.client,
        &Connected::Device(key),
        &folder,
        None,
    );
    let job = started.clone().unwrap();
    let _ = editor.update(Message::Select(SelectMessage::CopyAllStarted {
        source: Connected::Device(key),
        result: started,
    }));
    assert!(
        matches!(
            &editor.workspace.select.title.copy_all,
            Some(CopyAllModel::Running { label, job: Some(running), .. })
                if label.starts_with("Copying") && label.ends_with(" to Backup") && *running == job
        ),
        "{:?}",
        editor.workspace.select.title.copy_all
    );
    let record = wait_job(editor, &job);
    let _ = editor.update(Message::Select(SelectMessage::CopyAllEnded {
        job,
        result: Ok(record),
    }));
    let notice = editor.workspace.select.copied.clone().expect("the notice");
    assert_eq!(notice.title, "5 files copied to Backup");
    assert!(!notice.error);
    assert!(matches!(
        editor.workspace.select.title.copy_all,
        Some(CopyAllModel::Offer { .. })
    ));
    assert_eq!(
        fs::read(folder.join(FOLDER).join("DSCF0001.JPG")).unwrap(),
        fs::read(fixture("s0/orientation-1.jpg")).unwrap()
    );
    assert!(folder.join(FOLDER).join("DSCF0005.MOV").is_file());
    let counts = devices.scene.client.ok("catalog.info", json!({}))["counts"].clone();
    assert_eq!(counts["photographs"], 0, "{counts}");
    let editor = &mut devices.scene.editor;
    let _ = editor.update(Message::Select(SelectMessage::DismissCopied));
    assert_eq!(editor.workspace.select.copied, None);
    finish(devices.scene);
}

/// The title bar's button says what it copies and sends it as `device.sync`'s `targets`:
/// everything, what a filter shows, or the selection, which wins over the filter.
#[test]
fn connected_camera_offers_to_copy_the_selection_or_what_the_filter_shows() {
    use crate::app::select_copy_all::copy_all_now;
    use crate::state::select::QueryChange;
    use crate::state::select_copy_all::{CopyAllModel, Narrowed, offer_label};
    use luxforge_core::{SourceTag, catalog_types::SyncTargets};
    let mut devices = devices_scene("copy-selected", true);
    // Its first JPEG is a RAW file's pair.
    let raw = ScriptedFile::new(
        &format!("{FOLDER}/DSCF0001.RAF"),
        b"not a raw file".to_vec(),
    );
    let id = devices.port.connect(camera().file(raw));
    wait_listed(&devices.scene.client, id);
    assert!(woken(&mut devices.scene.editor));
    let key = DeviceKey(id);
    let backup = devices.scene.dir.join("Backup");
    let editor = &mut devices.scene.editor;
    let source = ReadSource::Device {
        device_id: key,
        name: CAMERA.into(),
    };
    browse(editor, source);
    let offered = |editor: &Editor| match &editor.workspace.select.title.copy_all {
        Some(CopyAllModel::Offer { narrowed, .. }) => narrowed.clone(),
        other => panic!("no offer: {other:?}"),
    };
    // What the button's request leaves in a folder of its own.
    let copied = |editor: &Editor, narrowed: &Narrowed, name: &str| {
        let folder = backup.join(name);
        let targets = Some(&narrowed.targets);
        let job = copy_all_now(
            &editor.owner,
            editor.client,
            &Connected::Device(key),
            &folder,
            targets,
        )
        .unwrap();
        assert_eq!(wait_job(editor, &job)["status"], "ready");
        let mut names: Vec<String> = fs::read_dir(folder.join(FOLDER))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let select = |editor: &mut Editor| {
        let cell = editor.select.layout.cell(0);
        let _ = editor.update(Message::Select(SelectMessage::Press(
            luxforge_ui::GridPress {
                cell: cell.cell,
                item: cell.item,
                span: cell.span,
                modifiers: luxforge_ui::PressModifiers::default(),
                double: false,
            },
        )));
    };

    assert_eq!(offered(editor), None);
    assert_eq!(offer_label(None), "Copy all to folder\u{2026}");

    let _ = editor.update(Message::Select(SelectMessage::Change(QueryChange::Kind(
        Some(SourceTag::Raw),
    ))));
    evaluate(editor);
    let filtered = Narrowed {
        targets: SyncTargets::View,
        count: 1,
        raw_only: true,
    };
    assert_eq!(offered(editor), Some(filtered.clone()));
    assert_eq!(
        offer_label(Some(&filtered)),
        "Copy 1 selected to folder\u{2026}"
    );
    assert_eq!(copied(editor, &filtered, "raw"), ["DSCF0001.RAF"]);

    let _ = editor.update(Message::Select(SelectMessage::Change(QueryChange::Kind(
        Some(SourceTag::Jpeg),
    ))));
    evaluate(editor);
    assert_eq!(offered(editor).map(|narrowed| narrowed.count), Some(4));
    select(editor);
    let selected = Narrowed {
        targets: SyncTargets::Selection,
        count: 1,
        raw_only: false,
    };
    assert_eq!(offered(editor), Some(selected.clone()));
    assert_eq!(copied(editor, &selected, "selection").len(), 1);

    assert_eq!(
        offer_label(Some(&Narrowed {
            count: 2587,
            ..filtered
        })),
        "Copy 2,587 selected to folder\u{2026}"
    );
    finish(devices.scene);
}
