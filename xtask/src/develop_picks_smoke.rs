//! The `develop-picks` smoke scenario: from picks on a camera card to Develop, in the real editor at
//! 1440 × 900.
//!
//! The run first makes its photographs: real generated JPEGs (`generate-catalog --images 120`),
//! the first Nikon Z 8 folder of the generated card copied onto a disk image labelled "NIKON Z 8"
//! (on macOS made with `hdiutil` and attached at a mount point inside the run as a volume a person
//! browses, with `-noautoopen`, so that Luxforge knows it as a removable volume, as a card is —
//! `-nobrowse` would leave it part of the volume it is mounted in; elsewhere a scratch folder
//! stands in for it, which is not removable). Into a new catalog
//! it adds a catalog folder, "Portfolio picks", and an indexed folder, `Pictures`, holding copies
//! of two of the card's first three files (`Card dumps/2026-09-12`), as a photographer who copied
//! part of the card would have. Over a pristine copy of that catalog it asks the core, through its
//! own client, for the answers the frames are checked against (`develop-picks-expected.json`): the
//! card's folder as the desktop first views it, and `pick.plan` of its first three files picked.
//!
//! The pristine owner keeps its preferences in its scratch folder and, as the editor's own step
//! does, chooses `generated/originals` as its originals folder, so the plan names the dated folders
//! copies go into there: an evidence run has no Pictures folder, and nothing is ever copied into the
//! person's.
//!
//! The editor then opens that catalog with nothing open, which shows Select, as an empty catalog
//! starts there. Its frames, in [`plan`] order: the launch's own; Settings › General's Copy
//! photographs from cameras and cards to set to `generated/originals` through its own control; the card's `DCIM` folder browsed; its first file clicked and picked with `P`; its second
//! the same; its third clicked and picked with `P`, then Develop N's confirmation opened;
//! Or add to an existing folder choosing "Portfolio picks"; a place name typed over it, back to a
//! place, with the year, place and day folders it makes shown beneath; Escape, which changes
//! nothing; Develop N again; the place typed again; Develop, captured once the Develop has ended
//! and Develop shows the first photograph it developed, with the place's folders in the filmstrip;
//! the neighbours' large previews decoded; `→`, captured in the frame after the key with the next
//! photograph's cached preview drawn; and that photograph's exact render. Then `G` back to Select,
//! the card's fourth file clicked and picked, Develop N, Leave them on the card chosen, and
//! Develop.
//!
//! Every frame's confirmation is checked against the core's own `pick.plan` answer — one sentence
//! saying the pick without a copy is copied from the card into the originals folder, Leave them on
//! the card off — the Develop's request against what an agent writes for the same choice
//! (`use_copies` and `copy_to_originals`), and its `job.read` record against where the catalog the
//! editor left points each photograph (`develop-picks-after.json`): the two picks with copies at
//! their copies, the third at its copy in `generated/originals`, byte for byte the card's file,
//! each filed under the place typed; the card's files unchanged. The fourth pick's request is
//! `confirm_removable` with no copy, its photograph points at the card, and the originals folder
//! holds only the one copy.
//! Each photograph drawn is its own:
//! the picture's middle against its file's, decoded independently.
use crate::{
    generate_catalog,
    resolve_missing_smoke::DiskImage,
    scenario::{Checked, Checks, Frame, Launch, Plan, Run, Step, Tolerance, plan::only},
    smoke::Scenario,
    *,
};
use luxforge_core::{ApiRequest, ClientId, EditorService, OwnerHandle};
use luxforge_evidence::{self as script, DevelopStep, SelectStep, StripStep};

pub const SCENARIO: &str = "develop-picks";
/// What `reproduce.md` says the run does before it launches.
pub const NOTE: &str = "The run first generates real JPEGs with `cargo xtask generate-catalog \
    --images 120 --seed 1`, copies the generated card's first Nikon Z 8 folder onto a disk image \
    labelled NIKON Z 8, made with `hdiutil` and attached inside the run with `-noautoopen` as a \
    removable volume, as a card is (a scratch folder elsewhere than macOS), and makes `generated/catalog.sqlite` with a catalog folder, \
    Portfolio picks, and an indexed folder holding copies of two of the card's first three files; \
    it asks the core for the answers the frames are checked against over a pristine copy, with \
    `generated/originals` as its originals folder (`develop-picks-expected.json`), and launches the \
    editor over that catalog with `--catalog`, whose first step chooses the same originals folder; \
    after the run it reads the catalog the editor left, the card's files and the originals folder \
    (`develop-picks-after.json`) and detaches the image.";
/// Where the run writes its photographs, image and catalog.
pub const GENERATED: &str = "generated";
pub const EXPECTED: &str = "develop-picks-expected.json";
pub const AFTER: &str = "develop-picks-after.json";
const SEED: u64 = 1;
const IMAGES: u32 = 120;
/// The card's label, and the folder of the generated card copied onto it.
const CARD: &str = "NIKON Z 8";
const CARD_FOLDER: &str = "100NZ8_1";
/// The catalog folder the run makes, which Or add to an existing folder offers.
const EXISTING: &str = "Portfolio picks";
/// The place typed over the proposed one.
const NAMED: &str = "Konstanz trip";
/// The card's first files picked, and how many of them have copies.
const PICKS: usize = 3;
const COPIED: usize = 2;
/// The card's file picked afterwards and developed with Leave them on the card: its position.
const LEFT: usize = 3;
/// The originals folder the run chooses, inside its own `generated` folder: never the person's.
const ORIGINALS: &str = "originals";
/// How far a patch of the drawn picture may be from the same patch of its file, in 8-bit codes
/// of luminance: the decoders differ in rounding and the picture is resampled to the screen.
const DRAWN_TOLERANCE: f64 = 10.0;

/// Every frame, in order, from the core's answers.
pub fn plan(expected: &Value) -> Result<Plan> {
    let card = expected["card"]
        .as_str()
        .ok_or("The expected answers name no card folder")?;
    let count = expected["count"]
        .as_u64()
        .ok_or("The expected answers hold no card view")?;
    let originals = expected["originals"]
        .as_str()
        .ok_or("The expected answers name no originals folder")?;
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
    Ok(Plan::new(vec![
        Step::opened("opened"),
        // Settings › General's Copy photographs from cameras and cards to, through its own control:
        // the run's own folder, as the folder dialog would answer.
        Step::new(
            "originals",
            script::Step::preference([("originals_folder", json!(originals))]),
        ),
        select("card", SelectStep::Folder(card.into()))
            .status(format!("DCIM \u{b7} {count} in view")),
        click("first", 0),
        key("pick-1", "p").status_starts("Picked "),
        click("second", 1),
        key("pick-2", "p").status_starts("Picked "),
        click("third", 2),
        key("pick-3", "p").status_starts("Picked "),
        develop("active", DevelopStep::Picks),
        develop(
            "existing",
            DevelopStep::Existing {
                event: 0,
                folder: EXISTING.into(),
            },
        ),
        develop(
            "named",
            DevelopStep::Name {
                event: 0,
                text: NAMED.into(),
            },
        ),
        develop("cancel", DevelopStep::Cancel).status("Nothing developed"),
        develop("again", DevelopStep::Picks),
        develop(
            "renamed",
            DevelopStep::Name {
                event: 0,
                text: NAMED.into(),
            },
        ),
        develop("developed", DevelopStep::Confirm),
        develop("ready", DevelopStep::Ready),
        develop("next", DevelopStep::Step(StripStep::Next)),
        develop("settled", DevelopStep::Settle),
        // Back in Select, one more file picked and developed with Leave them on the card.
        key("select", "g"),
        click("fourth", LEFT as u32),
        key("pick-4", "p").status_starts("Picked "),
        develop("leave-open", DevelopStep::Picks),
        develop("leave", DevelopStep::Leave(true)),
        develop("left", DevelopStep::Confirm),
    ]))
}

/// One request through the runner's own client.
pub(crate) fn ask(
    owner: &OwnerHandle,
    client: ClientId,
    method: &str,
    params: Value,
) -> Result<Value> {
    let response = owner
        .call(
            client,
            ApiRequest {
                id: format!("develop-picks-smoke-{method}"),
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

/// Read a job until it ends.
pub(crate) fn settle(owner: &OwnerHandle, client: ClientId, job: &Value) -> Result<Value> {
    let started = std::time::Instant::now();
    loop {
        let read = ask(owner, client, "job.read", json!({ "job_id": job }))?;
        if !matches!(read["status"].as_str(), Some("queued" | "running")) {
            return Ok(read);
        }
        ensure(
            started.elapsed() < std::time::Duration::from_secs(120),
            format!("A job did not end: {read}"),
        )?;
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// `body` through an owner of the runner's own over `catalog`.
fn with_owner<T>(
    catalog: &Path,
    body: impl FnOnce(&OwnerHandle, ClientId) -> Result<T>,
) -> Result<T> {
    with_host(catalog, luxforge_core::HostConfig::unconfigured(), body)
}

/// `body` through an owner of the runner's own over `catalog` on `host`.
pub(crate) fn with_host<T>(
    catalog: &Path,
    host: luxforge_core::HostConfig,
    body: impl FnOnce(&OwnerHandle, ClientId) -> Result<T>,
) -> Result<T> {
    let (owner, join) = OwnerHandle::start_with_host(
        catalog,
        std::sync::Arc::new(luxforge_core::ModuleRegistry::builtin()),
        host,
    )
    .map_err(|error| format!("the core cannot open the catalog: {error}"))?;
    let client = owner.register();
    let outcome = body(&owner, client);
    owner.stop();
    let _ = join.join();
    outcome
}

pub(crate) fn mutation(id: &str) -> Value {
    json!({"request_id": format!("setup-{id}"), "actor": "setup"})
}

fn copy_dir(from: &Path, to: &Path) -> Result {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The SHA-256 of the file at `path`, as the catalog's fingerprints are written.
pub(crate) fn sha(path: &Path) -> Result<String> {
    use sha2::Digest;
    Ok(format!("{:x}", sha2::Sha256::digest(fs::read(path)?)))
}

/// The card's files the run picks, by path, with their length and SHA-256.
fn card_files(rows: &[Value]) -> Result<Value> {
    let mut files = serde_json::Map::new();
    for row in rows.iter().take(LEFT + 1) {
        let path = row["path"].as_str().ok_or("a row without a path")?;
        files.insert(
            path.to_owned(),
            json!({"len": fs::metadata(path)?.len(), "sha": sha(Path::new(path))?}),
        );
    }
    Ok(Value::Object(files))
}

/// Every file under `dir`, by path, with its length and SHA-256; none when it does not exist.
pub(crate) fn listing(dir: &Path) -> Result<Value> {
    let mut files = serde_json::Map::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                files.insert(
                    path.to_string_lossy().into_owned(),
                    json!({"len": fs::metadata(&path)?.len(), "sha": sha(&path)?}),
                );
            }
        }
    }
    Ok(Value::Object(files))
}

/// The card's folder read by the index lane and viewed as the desktop first views it: its listed
/// path, its count and its rows, `{position, file_name, path}`.
fn card_view(owner: &OwnerHandle, client: ClientId, folder: &Path) -> Result<Value> {
    let started = ask(
        owner,
        client,
        "index.refresh",
        json!({"source": {"kind": "folder", "path": folder}}),
    )?;
    let read = settle(owner, client, &started["job_id"])?;
    ensure(
        read["status"] == "ready",
        format!("the core could not read the card: {read}"),
    )?;
    let listed = read["result"]["roots"][0].clone();
    let view = ask(
        owner,
        client,
        "browse.view",
        json!({"source": {"kind": "folder", "path": listed, "subfolders": true}}),
    )?;
    let count = view["count"].as_u64().ok_or("The card view has no count")?;
    let rows = ask(
        owner,
        client,
        "browse.rows",
        json!({"from": 0, "count": count}),
    )?;
    let rows: Vec<Value> = rows["rows"]
        .as_array()
        .ok_or("The card view answered no rows")?
        .iter()
        .map(|row| json!({"position": row["position"], "file_name": row["file_name"], "path": row["path"]}))
        .collect();
    Ok(json!({"listed": listed, "count": count, "rows": rows, "view": view["query"]}))
}

/// Make the card, the catalog and its indexed copies, and ask the core for its answers over a
/// pristine copy. The image stays attached until the catalog the editor left has been read.
fn make(generated: &Path) -> Result<(DiskImage, Value)> {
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
    let card = DiskImage::card(generated, CARD)?;
    let dcim = card.root()?.join("DCIM");
    copy_dir(&source, &dcim.join(CARD_FOLDER))?;
    let catalog = generated.join(generate_catalog::CATALOG);
    drop(EditorService::open(&catalog).map_err(|error| format!("a new catalog: {error}"))?);
    let pictures = generated.join("Pictures");
    let copies = pictures.join("Card dumps").join("2026-09-12");
    let (existing, view) = with_owner(&catalog, |owner, client| {
        let created = ask(
            owner,
            client,
            "folder.create",
            json!({"name": EXISTING, "mutation": mutation("folder")}),
        )?;
        let view = card_view(owner, client, &dcim)?;
        Ok((created["folder"].clone(), view))
    })?;
    let rows = view["rows"].as_array().ok_or("no rows")?.clone();
    ensure(
        rows.len() > PICKS,
        format!("The card holds {} files", rows.len()),
    )?;
    let picks: Vec<Value> = rows[..PICKS]
        .iter()
        .map(|row| row["path"].clone())
        .collect();
    let copied: Vec<String> = rows[..COPIED]
        .iter()
        .filter_map(|row| row["file_name"].as_str().map(str::to_owned))
        .collect();
    fs::create_dir_all(&copies)?;
    for (row, name) in rows.iter().zip(&copied) {
        let from = row["path"].as_str().ok_or("a path")?;
        fs::copy(from, copies.join(name))?;
    }
    let pictures = pictures.canonicalize()?;
    with_owner(&catalog, |owner, client| {
        let added = ask(
            owner,
            client,
            "index.add-folder",
            json!({"path": pictures, "mutation": mutation("pictures")}),
        )?;
        if !added["job_id"].is_null() {
            let read = settle(owner, client, &added["job_id"])?;
            ensure(
                read["status"] == "ready",
                format!("the core could not list the copies: {read}"),
            )?;
        }
        Ok(())
    })?;
    // The plan of the three picks, over a pristine copy the editor never opens.
    let scratch = std::env::temp_dir().join(format!(
        "luxforge-develop-picks-expected-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch)?;
    let index = generated.join(format!("{}.index", generate_catalog::CATALOG));
    fs::copy(&catalog, scratch.join(generate_catalog::CATALOG))?;
    if index.is_dir() {
        copy_dir(
            &index,
            &scratch.join(format!("{}.index", generate_catalog::CATALOG)),
        )?;
    }
    // The originals folder the editor's own step chooses, in the run's `generated` folder; the
    // pristine owner keeps its preferences in the scratch folder, as the editor keeps its own in
    // the run's evidence directory.
    let originals = generated.canonicalize()?.join(ORIGINALS);
    let host = luxforge_core::HostConfig {
        preferences_dir: Some(scratch.join("config")),
        ..luxforge_core::HostConfig::unconfigured()
    };
    let answers = with_host(
        &scratch.join(generate_catalog::CATALOG),
        host,
        |owner, client| {
            ask(
                owner,
                client,
                "preferences.set",
                json!({"originals_folder": originals}),
            )?;
            let view = card_view(owner, client, &dcim)?;
            ask(
                owner,
                client,
                "pick.set",
                json!({"targets": {"kind": "paths", "paths": picks}, "picked": true,
                "mutation": mutation("picks")}),
            )?;
            ask(owner, client, "browse.view", view["view"].clone())?;
            let plan = ask(owner, client, "pick.plan", json!({}))?;
            let journal = ask(owner, client, "library.journal", json!({"limit": 500}))?;
            Ok(json!({"plan": plan, "journal": journal["changes"].as_array().map_or(0, Vec::len)}))
        },
    );
    let _ = fs::remove_dir_all(&scratch);
    let answers = answers?;
    let copies = copies.canonicalize()?;
    Ok((
        card,
        json!({
            "originals": originals,
            "card_files": card_files(&rows)?,
            "card": dcim.canonicalize()?,
            "listed": view["listed"],
            "count": view["count"],
            "rows": rows,
            "picks": picks,
            "copied": copied,
            "copies": copies,
            "existing": existing,
            "plan": answers["plan"],
            // The changes the catalog holds before the editor opens it: the folder and the indexed
            // folder, the expected run's picks being its own.
            "journal": answers["journal"].as_u64().unwrap_or(0).saturating_sub(1),
        }),
    ))
}

/// What the catalog the editor left says: its folders, where each photograph points, the picks
/// left, and the changes recorded after the run's own setup.
fn after(generated: &Path, expected: &Value) -> Result<Value> {
    let catalog = generated.join(generate_catalog::CATALOG);
    with_owner(&catalog, |owner, client| {
        let folders = ask(owner, client, "folder.list", json!({}))?;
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
                    "file_name": row["file_name"],
                    "folder_id": row["folder_id"],
                    "locator": state["asset"]["locator"],
                }));
            }
        }
        let picks = ask(owner, client, "pick.list", json!({}))?;
        let journal = ask(owner, client, "library.journal", json!({"limit": 500}))?;
        let changes: Vec<Value> = journal["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .skip(expected["journal"].as_u64().unwrap_or(0) as usize)
            .map(|change| {
                json!({"method": change["method"], "label": change["label"], "actor": change["actor"]})
            })
            .collect();
        let rows = expected["rows"].as_array().ok_or("no rows")?;
        let originals = expected["originals"]
            .as_str()
            .ok_or("no originals folder")?;
        Ok(json!({
            "folders": folders["folders"],
            "photographs": photographs,
            "picks": picks["picks"],
            "changes": changes,
            // The card's files as the run left them, read while it is still attached, and every
            // file in the originals folder.
            "card_files": card_files(rows)?,
            "originals": listing(Path::new(originals))?,
        }))
    })
}

/// Make the card and catalog and the core's answers (a replay reads the recorded ones), launch the
/// editor over it, read the catalog it left and check the frames.
pub fn run(mut run: Run, scenario: &'static Scenario, sources: Vec<PathBuf>) -> Result {
    let generated = run.out().join(GENERATED);
    let expected_file = run.out().join(EXPECTED);
    let after_file = run.out().join(AFTER);
    if let Some(note) = scenario.note {
        run.note(note);
    }
    run.check(|run| {
        let card = if run.replaying() {
            None
        } else {
            fs::create_dir_all(&generated)?;
            let (card, expected) = make(&generated)?;
            write_json(&expected_file, &expected)?;
            Some(card)
        };
        let expected = read_json(&expected_file)?;
        let plan = plan(&expected)?;
        let mut launch = Launch::app()
            .catalog(&generated.join(generate_catalog::CATALOG))
            .script("script.json", plan.script());
        if let Some(window) = scenario.window {
            launch = launch.window(window);
        }
        run.hash(&sources)?;
        let evidence = run.launch(launch)?.dir;
        if let Some(card) = card {
            write_json(&after_file, &after(&generated, &expected)?)?;
            drop(card);
        }
        let checked = plan.check(&evidence)?;
        (scenario.verify)(run, std::slice::from_ref(&checked))?;
        run.sources_unchanged()?;
        Ok(())
    })
}

fn develop(frame: &Frame) -> &Value {
    &frame.state()["develop"]
}

/// The confirmation's request as the frame records it, without its request identity.
fn params(frame: &Frame) -> Value {
    let mut params = develop(frame)["confirm"]["params"].clone();
    if let Some(object) = params.as_object_mut() {
        object.remove("mutation");
    }
    params
}

/// Mean luminance of the middle of the image at `path`, a quarter of its short side either way,
/// decoded independently of the editor.
fn file_luminance(path: &str) -> Result<f64> {
    let image = image::open(path)?.to_rgb8();
    let (width, height) = image.dimensions();
    crate::scenario::pixels::mean_luminance(
        &image,
        (f64::from(width) / 2.0, f64::from(height) / 2.0),
        i64::from(width.min(height) / 4),
    )
}

/// Mean luminance of the middle of the photograph the frame draws, a quarter of its short side
/// either way.
fn drawn_luminance(frame: &Frame) -> Result<f64> {
    let [left, top, right, bottom] = frame.photo()?;
    let (width, height) = (f64::from(right - left), f64::from(bottom - top));
    crate::scenario::pixels::mean_luminance(
        frame.image()?,
        (f64::from(left) + width / 2.0, f64::from(top) + height / 2.0),
        (width.min(height) / 4.0) as i64,
    )
}

/// The confirmation a frame shows is the core's plan, its one event's folder as `field` (a place,
/// with the folders it makes listed beneath) or `existing` says, the card's picks with their copies said, and the request it would send.
fn confirmation(
    frame: &Frame,
    name: &str,
    expected: &Value,
    folder: Value,
    model_folder: (&str, Option<&str>),
) -> Result {
    let confirm = &develop(frame)["confirm"];
    ensure(
        confirm["plan"] == expected["plan"],
        format!(
            "{name}: the confirmation shows {}, the core planned {}",
            confirm["plan"], expected["plan"]
        ),
    )?;
    let model = &confirm["model"];
    ensure(
        model["title"] == format!("Develop {PICKS} picks"),
        format!("{name}: titled {}", model["title"]),
    )?;
    let event = &model["events"][0];
    let (tag, value) = model_folder;
    ensure(
        event["tag"] == tag
            && match tag {
                "place" => {
                    event["field"] == json!(value)
                        && event["folders"].as_array().is_some_and(|lines| {
                            !lines.is_empty()
                                && lines.iter().all(|line| {
                                    line.as_str().is_some_and(|line| {
                                        line.contains(&format!(" \u{203a} {}", value.unwrap_or("")))
                                    })
                                })
                        })
                }
                _ => event["existing"] == json!(value),
            },
        format!("{name}: the event's folder is {event}"),
    )?;
    // One copy sentence for the card: the pick without a copy is copied into the run's originals
    // folder, the two with copies use them, and Leave them on the card is offered, off.
    let notes = model["notes"].as_array().ok_or("no notes")?;
    let to = Path::new(expected["originals"].as_str().unwrap_or_default());
    let breadcrumb = format!(
        "{} \u{203a} {}",
        to.parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy())
            .unwrap_or_default(),
        to.file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
    );
    let copied = PICKS - COPIED;
    ensure(
        notes.len() == 1
            && notes[0].as_str().is_some_and(|note| {
                note.starts_with(&format!(
                    "{copied} photograph will be copied from {CARD} to {breadcrumb} (up to "
                )) && note.contains(&format!(
                    "the size of all {PICKS}). The other {COPIED} have copies in indexed folders"
                ))
            })
            && model["copies"] == true
            && model["leave"] == false
            && model["leave_label"] == "Leave them on the card"
            && model["footnote"] == "Nothing on the card changes.",
        format!("{name}: the card's picks are said as {notes:?} in {model}"),
    )?;
    let event_id = &expected["plan"]["events"][0]["event_id"];
    let mut into = json!({"folder": folder});
    if !event_id.is_null() {
        into["event_id"] = event_id.clone();
    }
    let wanted = json!({"into": [into], "use_copies": true, "copy_to_originals": true});
    ensure(
        params(frame) == wanted,
        format!(
            "{name}: the request would be {}, expected {wanted}",
            params(frame)
        ),
    )?;
    Ok(())
}

pub fn verify(run: &mut Run, launches: &[Checked]) -> Result {
    let launch = only(launches)?;
    let expected = read_json(&run.out().join(EXPECTED))?;
    let after = read_json(
        &run.recorded(&run.out().join(AFTER))
            .unwrap_or_else(|| run.out().join(AFTER)),
    )?;
    let mut checks = Checks::new();
    let plan = &expected["plan"];
    let event = &plan["events"][0];
    ensure(
        plan["count"] == PICKS && plan["events"].as_array().map(Vec::len) == Some(1),
        format!("The core planned {plan}"),
    )?;
    let removable = &event["removable"][0];
    ensure(
        removable["label"] == CARD
            && removable["count"] == PICKS
            && removable["with_copy"] == COPIED,
        format!(
            "The core found the picks on the card as {}",
            event["removable"]
        ),
    )?;
    let proposed = event["folder"]["name"]
        .as_str()
        .filter(|_| event["folder"]["kind"] == "place")
        .ok_or_else(|| format!("The core proposes no place: {event}"))?;

    // An empty catalog opened with nothing to open starts in Select.
    let opened = launch.at("opened")?;
    ensure(
        opened.state()["select"]["shown"] == "select",
        format!("The launch showed {}", opened.state()["select"]["shown"]),
    )?;
    // An evidence run has no Pictures folder: no originals folder until the run chooses its own,
    // through the General row, which then shows it.
    let originals = expected["originals"]
        .as_str()
        .ok_or("no originals folder")?;
    ensure(
        opened.state()["preferences"]["applied"]["originals_folder"].is_null(),
        format!(
            "opened: an originals folder before the run chose one: {}",
            opened.state()["preferences"]["applied"]
        ),
    )?;
    // The General row is derived only while Settings is open; its own test covers it.
    let chosen = launch.at("originals")?;
    let preferences = &chosen.state()["preferences"];
    ensure(
        preferences["stored"]["originals_folder"] == originals
            && preferences["applied"]["originals_folder"] == originals,
        format!(
            "originals: the preference stored is {}, applied {}",
            preferences["stored"], preferences["applied"]
        ),
    )?;

    // The card's folder is the core's view; the picks are Select's own `pick.set`s.
    let card = launch.at("card")?;
    ensure(
        card.state()["select"]["count"] == expected["count"],
        format!("The card shows {}", card.state()["select"]["count"]),
    )?;
    for (name, position) in [("pick-1", 0usize), ("pick-2", 1), ("pick-3", 2)] {
        let library = &launch.at(name)?.state()["select"]["library"];
        ensure(
            library["method"] == "pick.set"
                && library["params"]["picked"] == true
                && library["error"].is_null(),
            format!("{name}: the pick sent {library}"),
        )?;
        checks.note(
            launch.at(name)?,
            &format!(
                "{name}: P picked {}",
                expected["rows"][position]["file_name"]
            ),
            json!({"library": library}),
        );
    }

    // Develop N opens the confirmation on the core's plan after the three picks.
    let active = launch.at("active")?;
    confirmation(
        active,
        "active",
        &expected,
        json!({"kind": "place", "name": proposed}),
        ("place", Some(proposed)),
    )?;
    let existing_id = expected["existing"]["id"].clone();
    confirmation(
        launch.at("existing")?,
        "existing",
        &expected,
        json!({"kind": "existing", "folder_id": existing_id}),
        ("existing folder", Some(EXISTING)),
    )?;
    let named = json!({"kind": "place", "name": NAMED});
    confirmation(
        launch.at("named")?,
        "named",
        &expected,
        named.clone(),
        ("place", Some(NAMED)),
    )?;
    // Escape changes nothing: no confirmation, nothing sent.
    let cancel = launch.at("cancel")?;
    ensure(
        develop(cancel)["confirm"].is_null() && develop(cancel)["last"]["request"].is_null(),
        format!("cancel: {}", develop(cancel)),
    )?;
    confirmation(
        launch.at("again")?,
        "again",
        &expected,
        json!({"kind": "place", "name": proposed}),
        ("place", Some(proposed)),
    )?;
    confirmation(
        launch.at("renamed")?,
        "renamed",
        &expected,
        named.clone(),
        ("place", Some(NAMED)),
    )?;

    // Develop: the request the confirmation showed, its job ready, and Develop on what it answered.
    let developed = launch.at("developed")?;
    let last = &develop(developed)["last"];
    let mut sent = last["request"].clone();
    ensure(
        sent["mutation"]["actor"] == "desktop",
        format!("developed: sent as {}", sent["mutation"]),
    )?;
    if let Some(object) = sent.as_object_mut() {
        object.remove("mutation");
    }
    ensure(
        sent == params(launch.at("renamed")?),
        format!(
            "developed: sent {sent}, the confirmation showed {}",
            params(launch.at("renamed")?)
        ),
    )?;
    let record = &last["record"];
    ensure(
        record["status"] == "ready" && last["answer"]["job_id"] == record["job_id"],
        format!(
            "developed: the job ended {record}, answered {}",
            last["answer"]
        ),
    )?;
    let report = &record["result"];
    let developed_list = report["developed"].as_array().ok_or("no developed list")?;
    ensure(
        developed_list.len() == PICKS && report["failed"] == json!([]),
        format!("developed: the report is {report}"),
    )?;
    let copies = expected["copies"].as_str().unwrap_or_default();
    let copied: Vec<&str> = expected["copied"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for pick in developed_list {
        let name = Path::new(pick["path"].as_str().unwrap_or_default())
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let used = pick["used"].as_str();
        let photograph = after["photographs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|photo| photo["asset_id"] == pick["asset_id"])
            .ok_or_else(|| format!("The catalog left holds no {}", pick["asset_id"]))?;
        if copied.contains(&name.as_str()) {
            ensure(
                used.is_some_and(|used| Path::new(used) == Path::new(copies).join(&name))
                    && pick["copied_to"].is_null()
                    && photograph["locator"] == json!(used),
                format!("{name}: its copy was not used: {pick}, {photograph}"),
            )?;
        } else {
            // Copied into the run's originals folder, byte for byte; the catalog names the copy.
            let copy = pick["copied_to"].as_str().unwrap_or_default();
            let card_file = &expected["card_files"][pick["path"].as_str().unwrap_or_default()];
            ensure(
                used.is_none()
                    && Path::new(copy).starts_with(originals)
                    && Path::new(copy).file_name() == Some(std::ffi::OsStr::new(&name))
                    && photograph["locator"] == json!(copy)
                    && after["originals"][copy] == *card_file
                    && !card_file.is_null(),
                format!(
                    "{name}: not copied into the originals folder: {pick}, {photograph}, the \
                     folder holds {}",
                    after["originals"]
                ),
            )?;
        }
    }
    // Nothing on the card changed.
    ensure(
        after["card_files"] == expected["card_files"],
        format!(
            "The card's files changed: {} before, {} after",
            expected["card_files"], after["card_files"]
        ),
    )?;
    // The filmstrip is the folder the photographs were filed into, beneath the place typed, open
    // on the first photograph the Develop answered.
    let strip = &develop(developed)["filmstrip"];
    let assets: Vec<&Value> = developed_list
        .iter()
        .map(|pick| &pick["asset_id"])
        .collect();
    let held: Vec<&Value> = strip["assets"].as_array().into_iter().flatten().collect();
    let sorted = |list: &[&Value]| {
        let mut list: Vec<String> = list.iter().map(|asset| asset.to_string()).collect();
        list.sort();
        list
    };
    let active = strip["active"].as_u64().unwrap_or(u64::MAX) as usize;
    ensure(
        sorted(&held) == sorted(&assets)
            && held.get(active) == Some(&assets[0])
            && strip["folder"] == develop(developed)["folder"]
            && strip["path"]
                .as_array()
                .is_some_and(|path| path.iter().any(|name| name == NAMED)),
        format!("developed: the strip is {strip}, the Develop answered {assets:?}"),
    )?;
    let next_asset = held
        .get(active + 1)
        .copied()
        .ok_or_else(|| format!("developed: no photograph follows the first in {strip}"))?;
    ensure(
        developed.state()["select"]["shown"] == "develop"
            && develop(developed)["filmstrip_shown"] == true
            && develop(developed)["strip"]["total"] == PICKS
            && develop(developed)["document"]["asset_id"] == *assets[0],
        format!("developed: Develop shows {}", develop(developed)),
    )?;
    // Year › place › day: the place in a year's folder, every photograph in a day's folder in it.
    let folders = after["folders"].as_array().ok_or("no folders")?;
    let by_id = |id: &Value| folders.iter().find(|folder| folder["id"] == *id);
    let place = folders
        .iter()
        .find(|folder| folder["name"] == NAMED)
        .ok_or("The catalog left has no folder named as the place typed")?;
    let year = by_id(&place["parent_id"]).ok_or("The place is not in a year's folder")?;
    ensure(
        year["parent_id"].is_null()
            && year["name"]
                .as_str()
                .is_some_and(|name| name.len() == 4 && name.bytes().all(|b| b.is_ascii_digit())),
        format!("The place is in {year}"),
    )?;
    // The first Develop's photographs, and the one left on the card after them.
    let photographs: Vec<&Value> = after["photographs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|photo| assets.contains(&&photo["asset_id"]))
        .collect();
    ensure(
        after["photographs"].as_array().map(Vec::len) == Some(PICKS + 1)
            && photographs.len() == PICKS
            && photographs.iter().all(|photo| {
                by_id(&photo["folder_id"]).is_some_and(|day| day["parent_id"] == place["id"])
            }),
        format!("The place typed holds {photographs:?}, its folders {folders:?}"),
    )?;
    ensure(
        after["picks"] == json!([]),
        format!("Picks were left: {}", after["picks"]),
    )?;
    let changes = after["changes"].as_array().ok_or("no changes")?;
    let picks_recorded = changes
        .iter()
        .filter(|change| change["method"] == "pick.set" && change["actor"] == "desktop")
        .count();
    ensure(
        picks_recorded == PICKS + 1
            && changes
                .iter()
                .filter(|change| change["method"] == "pick.develop" && change["actor"] == "desktop")
                .count()
                >= 2
            && changes.iter().all(|change| {
                change["actor"] == "desktop"
                    && matches!(change["method"].as_str(), Some("pick.set" | "pick.develop"))
            }),
        format!("The journal recorded {changes:?}"),
    )?;
    let path_of = |asset: &Value| -> Result<String> {
        after["photographs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|photo| photo["asset_id"] == *asset)
            .and_then(|photo| photo["locator"].as_str().map(str::to_owned))
            .ok_or_else(|| format!("No locator for {asset}").into())
    };
    checks.compare(
        developed,
        "developed: the first photograph's middle against its file's",
        drawn_luminance(developed)?,
        file_luminance(&path_of(assets[0])?)?,
        Tolerance::Within(DRAWN_TOLERANCE),
    )?;

    // →: the next photograph's cached preview, drawn in the frame after the key — the surface's own
    // record of the frame it first drew it in — and still on screen, or already replaced by the
    // photograph's render when its small original opened before the capture.
    let next = launch.at("next")?;
    let state = develop(next);
    let (preview, timing) = (&state["preview"], &state["timing"]);
    ensure(
        timing["asset_id"] == *next_asset
            && !timing["preview_version"].is_null()
            && timing["presented_after"] == 1
            && state["filmstrip"]["active"] == active + 1,
        format!("next: the move's preview was not drawn in the frame after the key: {timing}"),
    )?;
    if preview.is_null() {
        ensure(
            state["document"]["asset_id"] == *next_asset,
            format!("next: no preview, and {} open", state["document"]),
        )?;
    } else {
        ensure(
            preview["asset_id"] == *next_asset
                && preview["drawn"] == true
                // Before the open answers, nothing is open; after, the photograph at the preview's
                // own entry, until its render replaces the preview.
                && (state["document"].is_null()
                    || (state["document"]["asset_id"] == *next_asset
                        && state["document"]["entry_id"] == preview["entry_id"])),
            format!("next: the preview drawn is {preview}"),
        )?;
        ensure(
            next.state()["status_bar"]["render"]
                .as_str()
                .is_some_and(|render| render.contains("preview")),
            format!(
                "next: the render slot reads {}",
                next.state()["status_bar"]["render"]
            ),
        )?;
    }
    checks.compare(
        next,
        "next: the picture's middle against its photograph's file",
        drawn_luminance(next)?,
        file_luminance(&path_of(next_asset)?)?,
        Tolerance::Within(DRAWN_TOLERANCE),
    )?;
    let settled = launch.at("settled")?;
    ensure(
        develop(settled)["document"]["asset_id"] == *next_asset
            && develop(settled)["preview"].is_null(),
        format!("settled: {}", develop(settled)),
    )?;
    checks.compare(
        settled,
        "settled: the render's middle against its photograph's file",
        drawn_luminance(settled)?,
        file_luminance(&path_of(next_asset)?)?,
        Tolerance::Within(DRAWN_TOLERANCE),
    )?;

    // One more pick, developed with Leave them on the card: the confirmation offers the copy, then
    // says today's sentence once it is chosen, and Develop sends `confirm_removable` with no copy;
    // the catalog points at the card and nothing more is in the originals folder.
    let left_row = &expected["rows"][LEFT];
    let left_path = left_row["path"].as_str().ok_or("no fourth row")?;
    let left_name = left_row["file_name"].as_str().unwrap_or_default();
    let offered = &develop(launch.at("leave-open")?)["confirm"];
    let on_card = &offered["plan"]["events"][0]["removable"][0];
    ensure(
        offered["plan"]["count"] == 1
            && on_card["label"] == CARD
            && on_card["count"] == 1
            && on_card["with_copy"] == 0
            && on_card["copy_to"].as_array().is_some_and(|folders| {
                !folders.is_empty()
                    && folders.iter().all(|folder| {
                        folder
                            .as_str()
                            .is_some_and(|folder| folder.starts_with(originals))
                    })
            })
            && offered["model"]["leave"] == false
            && offered["model"]["notes"][0].as_str().is_some_and(|note| {
                note.starts_with(&format!("1 photograph will be copied from {CARD} to "))
            })
            && offered["params"]["copy_to_originals"] == true,
        format!("leave-open: the confirmation is {offered}"),
    )?;
    let leave = &develop(launch.at("leave")?)["confirm"];
    ensure(
        leave["leave"] == true
            && leave["model"]["leave"] == true
            && leave["model"]["notes"]
                == json!([format!(
                    "1 pick is on {CARD}. They are developed from it, and the catalog points at it."
                )])
            && leave["params"]["confirm_removable"] == true
            && leave["params"].get("copy_to_originals").is_none()
            && leave["params"].get("use_copies").is_none(),
        format!("leave: the confirmation is {leave}"),
    )?;
    let left = launch.at("left")?;
    let last = &develop(left)["last"];
    let mut sent = last["request"].clone();
    if let Some(object) = sent.as_object_mut() {
        object.remove("mutation");
    }
    ensure(
        sent == params(launch.at("leave")?),
        format!(
            "left: sent {sent}, the confirmation showed {}",
            params(launch.at("leave")?)
        ),
    )?;
    let record = &last["record"];
    let developed = &record["result"]["developed"];
    let asset = &developed[0]["asset_id"];
    ensure(
        record["status"] == "ready"
            && developed.as_array().map(Vec::len) == Some(1)
            && developed[0]["path"] == left_path
            && developed[0]["copied_to"].is_null()
            && developed[0]["used"].is_null()
            && path_of(asset)? == left_path,
        format!("left: the Develop answered {record}"),
    )?;
    let in_originals: Vec<&String> = after["originals"]
        .as_object()
        .into_iter()
        .flat_map(|files| files.keys())
        .collect();
    ensure(
        in_originals.len() == PICKS - COPIED
            && !in_originals
                .iter()
                .any(|path| Path::new(path).file_name() == Some(std::ffi::OsStr::new(left_name))),
        format!("The originals folder holds {in_originals:?}"),
    )?;
    checks.note(
        left,
        "left: Leave them on the card developed the pick where it is",
        json!({"request": sent, "developed": developed}),
    );
    checks.write(
        &launch.evidence,
        "develop-picks",
        json!({"expected": {"plan": plan, "copied": copied, "originals": originals},
               "tolerance": DRAWN_TOLERANCE}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_develop_picks_plan_is_well_formed() {
        let expected = json!({"card": "/Volumes/NIKON Z 8/DCIM", "count": 20,
                              "originals": "/tmp/run/generated/originals"});
        let plan = plan(&expected).unwrap();
        plan.validate().unwrap();
        assert_eq!(plan.len(), 25);
        assert!(plan.scripted());
    }
}
