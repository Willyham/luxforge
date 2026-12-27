//! Copying on Develop in the desktop against a real owner (`docs/design/connected-cameras.md`,
//! "Developing picks"): picks on a camera card — fixture JPEGs on a disk image attached as a volume
//! a person browses, which Luxforge knows as removable as it does a card — with the owner's
//! originals folder in the scratch directory's own Pictures folder. Develop N's confirmation says
//! what `pick.plan` answers an independent client, Develop sends the `pick.develop` that client
//! writes for the choice, and the catalog the job leaves names the copies, or the card when the
//! person chose Leave them on the card. Disk images are macOS's; each test attaches one, so each
//! is `#[slow]`.
use super::*;
use crate::state::develop::{breadcrumb, decimal_bytes};
use sha2::{Digest, Sha256};
use std::{path::Path, process::Command, sync::Mutex};

/// One card image attached at a time in this binary.
static ATTACHED: Mutex<()> = Mutex::new(());

/// A scratch HFS+ image labelled as a camera card, attached at a folder beside it without
/// `-nobrowse`, so the platform reports it as removable media; detached when dropped.
struct CardImage {
    mount: PathBuf,
    _one_at_a_time: std::sync::MutexGuard<'static, ()>,
}

const CARD: &str = "NIKON Z 8";

impl CardImage {
    fn attach(dir: &Path) -> Self {
        let lock = ATTACHED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let image = dir.join("card.dmg");
        hdiutil(
            Command::new("hdiutil")
                .args([
                    "create", "-quiet", "-size", "32m", "-fs", "HFS+", "-volname", CARD,
                ])
                .arg(&image),
        );
        let mount = dir.join("volumes").join(CARD);
        fs::create_dir_all(&mount).unwrap();
        hdiutil(
            Command::new("hdiutil")
                .args(["attach", "-quiet", "-noautoopen", "-mountpoint"])
                .arg(&mount)
                .arg(&image),
        );
        let card = Self {
            mount,
            _one_at_a_time: lock,
        };
        wait_until("the card image to be mounted", || card.mounted());
        card
    }

    /// The folder is on another device than its parent.
    fn mounted(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        let device = |path: &Path| path.metadata().ok().map(|metadata| metadata.dev());
        match (device(&self.mount), self.mount.parent().and_then(device)) {
            (Some(mounted), Some(parent)) => mounted != parent,
            _ => false,
        }
    }
}

impl Drop for CardImage {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(&self.mount)
            .status();
    }
}

/// Disk Arbitration may be busy: retry within the shared bound.
fn hdiutil(command: &mut Command) {
    let mut last = None;
    let result = luxforge_testbase::try_wait_for("the disk-image command to succeed", || {
        let output = command.output().expect("hdiutil runs; this test needs it");
        let succeeded = output.status.success();
        last = Some(output);
        succeeded.then_some(())
    });
    if let Err(hung) = result {
        let output = last.expect("attempted");
        panic!(
            "{hung}\n{command:?}: {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn sha(path: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}

/// The scene over a card: three fixture JPEGs in the card's `DCIM/100NZ8_1`, viewed in Select, an
/// owner whose host has `<dir>/config` for preferences and `<dir>/Pictures` as its Pictures folder,
/// so copies go into `<dir>/Pictures/Luxforge`; and, with `dumps`, an indexed folder holding a copy
/// of the card's first file.
fn card_scene(name: &str, dumps: bool) -> (Scene, CardImage) {
    let dir = temp_dir(&format!("develop-copy-{name}"))
        .canonicalize()
        .unwrap();
    let card = CardImage::attach(&dir);
    let folder = card.mount.join("DCIM").join("100NZ8_1");
    fs::create_dir_all(&folder).unwrap();
    let files: Vec<PathBuf> = (1..=3)
        .map(|at| {
            let path = folder.join(format!("DSC_000{at}.JPG"));
            fs::copy(fixture(&format!("s0/orientation-{at}.jpg")), &path).unwrap();
            path
        })
        .collect();
    let catalog = dir.join("catalog.sqlite");
    drop(EditorService::open(&catalog).unwrap());
    let host = luxforge_core::HostConfig {
        preferences_dir: Some(dir.join("config")),
        pictures_dir: Some(dir.join("Pictures")),
        ..luxforge_core::HostConfig::unconfigured()
    };
    let (owner, join) = OwnerHandle::start_with_host(
        &catalog,
        std::sync::Arc::new(luxforge_core::ModuleRegistry::builtin()),
        host,
    )
    .unwrap();
    let client = Client {
        id: owner.register(),
        owner: owner.clone(),
    };
    if dumps {
        let dumps = dir.join("Dumps");
        fs::create_dir_all(&dumps).unwrap();
        fs::copy(&files[0], dumps.join("DSC_0001.JPG")).unwrap();
        let added = client.ok(
            "index.add-folder",
            json!({"path": dumps, "mutation": client.mutation()}),
        );
        if !added["job_id"].is_null() {
            wait_until("the indexed folder listed", || {
                let read = client.ok("job.read", json!({"job_id": added["job_id"]}));
                !matches!(read["status"].as_str(), Some("queued" | "running"))
            });
        }
    }
    let folder = folder.canonicalize().unwrap();
    let files = files
        .into_iter()
        .map(|file| file.canonicalize().unwrap())
        .collect();
    (viewed(dir, owner, join, client, folder, files), card)
}

/// The confirmation the editor opened on, and the plan an independent client reads of the same
/// view.
fn plans(scene: &mut Scene) -> (DevelopPlan, DevelopPlan) {
    let query = summary(&scene.editor).query.clone();
    let editor = &mut scene.editor;
    editor.develop.frames.paused = true;
    send(editor, DevelopMessage::Open);
    let plan = answer_plan(editor);
    scene
        .client
        .ok("browse.view", serde_json::to_value(&query).unwrap());
    let agents: DevelopPlan =
        serde_json::from_value(scene.client.ok("pick.plan", json!({}))).unwrap();
    (plan, agents)
}

/// The request the confirmation sent, without its mutation.
fn sent(editor: &Editor) -> Value {
    let mut sent = editor.develop.last.request.clone().expect("a Develop sent");
    assert_eq!(sent["mutation"]["actor"], "desktop");
    sent.as_object_mut().unwrap().remove("mutation");
    sent
}

fn finish_card(scene: Scene, card: CardImage) {
    finish(scene);
    drop(card);
}

/// Develop N over three card picks, one with a copy in an indexed folder: the confirmation says
/// what the independent client's `pick.plan` answers — two photographs copied from the card to
/// Pictures › Luxforge, up to the plan's bytes — with the copies used and Leave them on the card
/// off. Develop sends `{into, use_copies, copy_to_originals}`, as that client would; the job copies
/// the two into the originals folder byte for byte and the catalog names the copies and the used
/// copy, while the card's files are unchanged.
#[test]
#[slow]
fn develop_copy_copies_a_cards_picks_by_default() {
    let (mut scene, card) = card_scene("default", true);
    let files = scene.files.clone();
    let before: Vec<String> = files.iter().map(|file| sha(file)).collect();
    pick(&mut scene, &files);
    let (plan, agents) = plans(&mut scene);
    assert_eq!(plan, agents, "the confirmation is the core's own plan");
    let removable = &plan.events[0].removable;
    assert_eq!(removable.len(), 1, "{removable:?}");
    let on_card = &removable[0];
    assert_eq!(
        (on_card.label.as_str(), on_card.count, on_card.with_copy),
        (CARD, 3, 1)
    );
    let originals = scene.dir.join("Pictures").join("Luxforge");
    assert!(
        on_card
            .copy_to
            .iter()
            .all(|folder| folder.starts_with(&originals)),
        "{:?}",
        on_card.copy_to
    );
    let editor = &mut scene.editor;
    let model = editor.workspace.develop.confirm.clone().expect("open");
    assert_eq!(
        model.notes,
        [format!(
            "2 photographs will be copied from {CARD} to {} (up to {}, the size of all 3). The \
             other has a copy in indexed folders, used once the fingerprints match.",
            breadcrumb(&originals),
            decimal_bytes(on_card.bytes)
        )]
    );
    assert_eq!(breadcrumb(&originals), "Pictures \u{203a} Luxforge");
    assert_eq!(
        (model.leave, model.copies),
        (Some(false), Some(true)),
        "Leave them off, the copies used"
    );

    send(editor, DevelopMessage::Confirm);
    let into = json!([{"event_id": plan.events[0].event_id, "folder": plan.events[0].folder}]);
    assert_eq!(
        sent(editor),
        json!({"into": into, "use_copies": true, "copy_to_originals": true})
    );
    let record = run_develop(editor);
    assert_eq!(record["status"], "ready", "{record}");
    let report: DevelopReport = serde_json::from_value(record["result"].clone()).unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.developed.len(), 3);
    let dumps = scene.dir.join("Dumps").canonicalize().unwrap();
    for (developed, (file, sum)) in report.developed.iter().map(|developed| {
        let at = files
            .iter()
            .position(|file| developed.path.disk() == Some(file.as_path()))
            .expect("one of the picks");
        (developed, (&files[at], &before[at]))
    }) {
        let locator = scene
            .client
            .ok("asset.state", json!({"asset_id": developed.asset_id}))["asset"]["locator"]
            .clone();
        let name = file.file_name().unwrap();
        if name == "DSC_0001.JPG" {
            assert_eq!(developed.used.as_deref(), Some(dumps.join(name).as_path()));
            assert_eq!(developed.copied_to, None);
            assert_eq!(locator, json!(dumps.join(name)));
        } else {
            let copy = developed.copied_to.clone().expect("copied");
            assert!(copy.starts_with(&originals), "{copy:?}");
            assert_eq!(copy.file_name(), Some(name));
            assert_eq!(&sha(&copy), sum, "the copy is the card's bytes");
            assert_eq!(locator, json!(copy), "the catalog names the copy");
        }
        assert_eq!(&sha(file), sum, "the card's file is unchanged");
    }
    finish_card(scene, card);
}

/// Leave them on the card says today's sentence, sends `{into, confirm_removable}` and no copy, as
/// an independent client would for the same choice; nothing is written to the originals folder and
/// the catalog points at the card.
#[test]
#[slow]
fn develop_copy_leave_them_on_the_card_develops_from_the_card() {
    let (mut scene, card) = card_scene("leave", false);
    let files = scene.files[..2].to_vec();
    pick(&mut scene, &files);
    let (plan, agents) = plans(&mut scene);
    assert_eq!(plan, agents);
    let editor = &mut scene.editor;
    send(editor, DevelopMessage::Leave(true));
    let model = editor.workspace.develop.confirm.clone().expect("open");
    assert_eq!(model.leave, Some(true));
    assert_eq!(model.copies, None, "no copies to use");
    assert_eq!(
        model.notes,
        [format!(
            "2 picks are on {CARD}. They are developed from it, and the catalog points at it."
        )]
    );
    send(editor, DevelopMessage::Confirm);
    let into = json!([{"event_id": plan.events[0].event_id, "folder": plan.events[0].folder}]);
    assert_eq!(
        sent(editor),
        json!({"into": into, "confirm_removable": true})
    );
    let record = run_develop(editor);
    assert_eq!(record["status"], "ready", "{record}");
    let report: DevelopReport = serde_json::from_value(record["result"].clone()).unwrap();
    assert_eq!(report.developed.len(), 2, "{:?}", report.failed);
    for developed in &report.developed {
        assert_eq!((&developed.used, &developed.copied_to), (&None, &None));
        let locator = scene
            .client
            .ok("asset.state", json!({"asset_id": developed.asset_id}))["asset"]["locator"]
            .clone();
        assert_eq!(
            locator,
            json!(developed.path),
            "the catalog points at the card"
        );
    }
    assert!(
        !scene.dir.join("Pictures").join("Luxforge").exists(),
        "nothing was copied"
    );
    finish_card(scene, card);
}

/// Copy all to folder… over a card shown in Select: the title bar offers it, `card.sync` copies the
/// card's files into the chosen folder and none of what the volume carries of its own, the notice
/// says how many, the card is unchanged and the catalog empty. A folder on the card is refused.
#[test]
#[slow]
fn card_copy_copies_a_card_shown_to_a_chosen_folder() {
    use crate::app::select_copy_all::copy_all_now;
    use crate::state::{
        select::{Connected, ReadSource},
        select_copy_all::CopyAllModel,
    };
    use luxforge_core::catalog_types::{ViewQuery, ViewSource};
    let (mut scene, card) = card_scene("copy-all", false);
    let before: Vec<String> = scene.files.iter().map(|file| sha(file)).collect();
    let cards: luxforge_core::catalog_types::Cards =
        serde_json::from_value(scene.client.ok("card.list", json!({}))).unwrap();
    let id = cards
        .cards
        .iter()
        .find(|card| card.volume.label == CARD)
        .expect("the card")
        .volume
        .id
        .clone();
    let folder = scene.dir.join("Backup");
    let editor = &mut scene.editor;
    editor.select.state.take_cards(cards);
    let shown = ReadSource::Card {
        volume_id: id.clone(),
        name: CARD.into(),
    };
    let listed = refresh_now(&editor.owner, editor.client, &shown).unwrap();
    wait_until("the card listed", || {
        let read = scene.client.ok("job.read", json!({"job_id": listed}));
        !matches!(read["status"].as_str(), Some("queued" | "running"))
    });
    let _ = editor.evaluate(ViewQuery::of(ViewSource::Card {
        volume_id: id.clone(),
    }));
    evaluate(editor);
    let source = Connected::Card(id);
    assert_eq!(
        editor.workspace.select.title.copy_all,
        Some(CopyAllModel::Offer {
            source: source.clone(),
            name: CARD.into(),
            narrowed: None,
        })
    );
    let _ = editor.update(Message::Select(SelectMessage::CopyAllPicked {
        source: source.clone(),
        name: CARD.into(),
        narrowed: None,
        folder: Some(folder.clone()),
    }));
    let job = copy_all_now(&editor.owner, editor.client, &source, &folder, None).unwrap();
    let _ = editor.update(Message::Select(SelectMessage::CopyAllStarted {
        source: source.clone(),
        result: Ok(job.clone()),
    }));
    let client = &scene.client;
    let record = luxforge_testbase::wait_for("the card's copy to end", || {
        let record = client.ok("job.read", json!({"job_id": job}));
        (!matches!(record["status"].as_str(), Some("queued" | "running"))).then_some(record)
    });
    let _ = editor.update(Message::Select(SelectMessage::CopyAllEnded {
        job,
        result: Ok(record),
    }));
    let notice = editor.workspace.select.copied.clone().expect("the notice");
    assert_eq!(notice.title, "3 files copied to Backup");
    assert!(!notice.error);
    for (file, sum) in scene.files.iter().zip(&before) {
        let copy = folder.join("DCIM/100NZ8_1").join(file.file_name().unwrap());
        assert_eq!((sha(file), sha(&copy)), (sum.clone(), sum.clone()));
    }
    let on_card = card.mount.join("Backup");
    let refused = copy_all_now(&editor.owner, editor.client, &source, &on_card, None).unwrap_err();
    assert!(refused.contains("itself"), "{refused}");
    assert!(!on_card.exists());
    let counts = scene.client.ok("catalog.info", json!({}))["counts"].clone();
    assert_eq!(counts["photographs"], 0, "{counts}");
    finish_card(scene, card);
}
