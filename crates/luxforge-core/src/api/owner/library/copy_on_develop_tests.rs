//! Copying on Develop through the catalog owner (`docs/design/connected-cameras.md`): a card's
//! picks copied into dated folders of the originals folder, each copy its source's bytes and the
//! photograph's original, with the card unchanged in bytes and listing; an existing file never
//! replaced; a copy that does not verify deleted and its pick left picked; too little room and an
//! unwritable folder refused before any copy; a cancel mid-copy leaving no temporary file; an undo
//! keeping the copies and a second Develop reusing them; a RAW file's JPEG copied with it; and a
//! copy in an indexed folder, or the card itself when confirmed, taken first. The card is a
//! folder of the scratch directory the catalog records as a removable volume.
use super::*;
use std::collections::BTreeMap;

/// A card of the scratch directory with `shots` in its `DCIM/100NZ8_1`, indexed on a removable
/// volume the catalog records, and picked: the volume and the files' paths.
fn card_with(harness: &Harness, shots: &[(&str, Shot)]) -> (Volume, Vec<PathBuf>) {
    let dcim = harness.dir.join("card").join("DCIM").join("100NZ8_1");
    let paths: Vec<PathBuf> = shots
        .iter()
        .map(|(name, shot)| photo(&dcim.join(name), shot))
        .collect();
    let volume = recorded_card(harness, &paths);
    (volume, paths)
}

/// Record a removable volume mounted at the scratch directory's `card`, list `paths` on it and
/// pick them.
fn recorded_card(harness: &Harness, paths: &[PathBuf]) -> Volume {
    let volume = card(&harness.dir.join("card"));
    harness.index(paths.iter().map(|path| record(path, &volume.id)).collect());
    let recorded = volume.clone();
    harness.arrange(move |tx| upsert_volume(tx, &recorded));
    let refs: Vec<&PathBuf> = paths.iter().collect();
    harness.pick(&refs, "pick-card");
    volume
}

/// Every file under `root` by its path relative to it, with its bytes' hash, length and
/// modification time: what a card or the originals folder holds.
fn listing(root: &Path) -> BTreeMap<PathBuf, (String, u64, std::time::SystemTime)> {
    fn walk(
        dir: &Path,
        root: &Path,
        found: &mut BTreeMap<PathBuf, (String, u64, std::time::SystemTime)>,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, found);
            } else {
                let (hash, len, modified, _) = untouched(&path);
                found.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    (hash, len, modified),
                );
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

fn names(listing: &BTreeMap<PathBuf, (String, u64, std::time::SystemTime)>) -> Vec<String> {
    listing
        .keys()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect()
}

fn targets(paths: &[PathBuf]) -> Value {
    json!({"kind": "paths", "paths": paths})
}

/// A card's picks are refused until something covers them; `pick.plan` says what copying them
/// would write and where; with `copy_to_originals` each is copied into its capture day's folder,
/// byte for byte with its modification time, and its photograph's original is the copy. Undoing
/// the Develop picks the card's files again and keeps the copies, and developing again reuses
/// them, writing nothing. The card's bytes and listing are the same throughout.
#[test]
fn copy_on_develop_copies_card_picks_into_dated_folders_and_reuses_them_after_an_undo() {
    let harness = Harness::copying("copy", u64::MAX);
    let (volume, paths) = card_with(
        &harness,
        &[
            ("x.jpg", Shot::at("2026:09:12 10:00:00")),
            ("y.jpg", Shot::at("2026:09:13 09:00:00")),
            ("u.jpg", Shot::undated("3009999")),
        ],
    );
    let card_root = harness.dir.join("card");
    let originals = harness.dir.join("originals");
    let before = listing(&card_root);
    let bytes: u64 = before.values().map(|(_, len, _)| len).sum();

    let plan = harness.ok("pick.plan", json!({"targets": targets(&paths)}));
    let groups: Vec<&Value> = plan["events"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|event| event["removable"].as_array().unwrap())
        .collect();
    assert!(
        groups
            .iter()
            .all(|group| group["kind"] == "card" && group["volume_id"] == json!(volume.id))
    );
    assert_eq!(
        groups
            .iter()
            .map(|group| group["bytes"].as_u64().unwrap())
            .sum::<u64>(),
        bytes
    );
    let mut copy_to: Vec<&str> = groups
        .iter()
        .flat_map(|group| group["copy_to"].as_array().unwrap())
        .map(|folder| folder.as_str().unwrap())
        .collect();
    copy_to.sort_unstable();
    assert_eq!(
        copy_to,
        [
            originals.join("2026").join("2026-09-12").to_str().unwrap(),
            originals.join("2026").join("2026-09-13").to_str().unwrap(),
            originals.join("Undated").to_str().unwrap(),
        ]
    );

    let refused = harness.develop("refused", json!({"targets": targets(&paths)}));
    let error = refused.error.expect("removable picks are refused");
    assert_eq!(error.code, "conflict");
    assert!(
        error.message.contains("copy_to_originals"),
        "{}",
        error.message
    );
    assert!(
        !originals.exists(),
        "nothing is made before a Develop copies"
    );

    let job = harness.developed(
        "copy",
        json!({"targets": targets(&paths), "copy_to_originals": true}),
    );
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let copied = listing(&originals);
    assert_eq!(
        names(&copied),
        [
            "2026/2026-09-12/x.jpg",
            "2026/2026-09-13/y.jpg",
            "Undated/u.jpg"
        ]
    );
    for (path, copy) in paths.iter().zip([
        "2026/2026-09-12/x.jpg",
        "2026/2026-09-13/y.jpg",
        "Undated/u.jpg",
    ]) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let source = &before[path.strip_prefix(&card_root).unwrap()];
        assert_eq!(
            &copied[Path::new(copy)],
            source,
            "{name}: bytes, length and time"
        );
        let developed = report["developed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pick| pick["path"] == json!(path))
            .unwrap_or_else(|| panic!("{name} was developed: {report}"));
        assert_eq!(developed["copied_to"], json!(originals.join(copy)));
        assert!(developed.get("used").is_none());
        let asset = &harness.state(&developed["asset_id"])["asset"];
        assert_eq!(asset["locator"], json!(originals.join(copy)));
        assert_eq!(asset["fingerprint"], json!(source.0));
    }
    assert!(harness.picks().is_empty());
    assert_eq!(listing(&card_root), before, "the card is unchanged");
    // The card's files are shown as in the catalog, each as its copy's photograph.
    let view = |harness: &Harness| {
        harness.ok(
            "browse.view",
            json!({"source": {"kind": "folder", "path": paths[0].parent().unwrap()}}),
        )
    };
    assert_eq!(view(&harness)["in_catalog"], 3);
    let rows = harness.ok("browse.rows", json!({"from": 0, "count": 3}));
    for row in rows["rows"].as_array().unwrap() {
        let developed = report["developed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pick| pick["path"] == row["path"])
            .unwrap();
        assert_eq!(row["developed_as"], developed["asset_id"], "{row}");
    }

    // Undone, the card's files are picked again and the copies stay.
    let batches = report["changes"].as_array().unwrap().len();
    for at in 0..batches {
        let undone = harness.ok(
            "library.undo",
            json!({"mutation": envelope(&format!("undo-{at}"))}),
        );
        assert_eq!(undone["outcome"], "applied", "{undone}");
        if harness.photographs() == 0 {
            break;
        }
    }
    assert_eq!(harness.photographs(), 0);
    assert_eq!(view(&harness)["in_catalog"], 0);
    let mut picked = harness.picks();
    picked.sort();
    let mut expected = paths.clone();
    expected.sort();
    assert_eq!(picked, expected);
    assert_eq!(listing(&originals), copied, "the copies are kept");

    // Developed again, the copies are found by name and bytes and nothing is written.
    let job = harness.developed(
        "copy-again",
        json!({"targets": targets(&paths), "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    assert_eq!(report["developed"].as_array().unwrap().len(), 3);
    assert_eq!(listing(&originals), copied, "nothing was copied again");
    assert_eq!(listing(&card_root), before);
}

/// A file of the copy's name with other bytes is never replaced: the copy takes the next suffix.
/// A copy whose bytes on disk are not the bytes read is deleted, and its pick fails and stays
/// picked.
#[test]
fn copy_on_develop_never_replaces_a_file_and_fails_a_copy_that_does_not_verify() {
    let harness = Harness::copying("names", u64::MAX);
    let (_, paths) = card_with(
        &harness,
        &[
            ("x.jpg", Shot::at("2026:09:12 10:00:00")),
            ("y.jpg", Shot::at("2026:09:12 10:10:00")),
        ],
    );
    let day = harness
        .dir
        .join("originals")
        .join("2026")
        .join("2026-09-12");
    fs::create_dir_all(&day).unwrap();
    fs::write(day.join("x.jpg"), b"another photograph").unwrap();
    let existing = untouched(&day.join("x.jpg"));

    let job = harness.developed(
        "suffix",
        json!({"targets": targets(&paths[..1]), "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(
        report["developed"][0]["copied_to"],
        json!(day.join("x-2.jpg"))
    );
    assert_eq!(
        untouched(&day.join("x.jpg")),
        existing,
        "the other file is as it was"
    );
    assert_eq!(untouched(&day.join("x-2.jpg")).0, untouched(&paths[0]).0);

    // y's copy is damaged once it is written and before it is read back.
    let folder = day.clone();
    let damage: Hold = Arc::new(move |phase| {
        if phase == Phase::Copied {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.to_string_lossy().ends_with(".luxforge-copy") {
                    fs::write(path, b"damaged").unwrap();
                }
            }
        }
    });
    harness.post(LibraryMessage::Hold(Some(damage)));
    let job = harness.developed(
        "damaged",
        json!({"targets": targets(&paths[1..]), "copy_to_originals": true}),
    );
    harness.release_holds();
    let report = &job["result"];
    assert_eq!(report["developed"], json!([]), "{report}");
    assert_eq!(report["failed"][0]["path"], json!(paths[1]));
    assert_eq!(report["failed"][0]["code"], "read-error", "{report}");
    assert_eq!(harness.picks(), [paths[1].clone()]);
    assert_eq!(
        names(&listing(&day)),
        ["x-2.jpg", "x.jpg"],
        "no copy and no temporary file"
    );
}

/// Too little room refuses the Develop before any copy, naming both figures, and so does an
/// originals folder that cannot be made; the picks stay picked and nothing is written.
#[test]
fn copy_on_develop_refuses_too_little_room_and_an_unwritable_folder_before_any_copy() {
    let harness = Harness::copying("room", 1000);
    let (_, paths) = card_with(
        &harness,
        &[
            ("x.jpg", Shot::at("2026:09:12 10:00:00")),
            ("y.jpg", Shot::at("2026:09:12 10:10:00")),
        ],
    );
    let originals = harness.dir.join("originals");
    let needed: u64 = paths
        .iter()
        .map(|path| path.metadata().unwrap().len())
        .sum();
    let job = harness.developed(
        "full",
        json!({"targets": targets(&paths), "copy_to_originals": true}),
    );
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["error"]["code"], "resource-limit", "{job}");
    let message = job["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("1000") && message.contains(&needed.to_string()),
        "{message}"
    );
    assert!(listing(&originals).is_empty(), "nothing was copied");
    assert_eq!(harness.photographs(), 0);
    assert_eq!(harness.picks().len(), 2);

    // An originals folder under a regular file cannot be made.
    let file = harness.dir.join("a-file");
    fs::write(&file, b"").unwrap();
    harness.ok(
        "preferences.set",
        json!({"originals_folder": file.join("originals")}),
    );
    let job = harness.developed(
        "unwritable",
        json!({"targets": targets(&paths), "copy_to_originals": true}),
    );
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["error"]["code"], "read-error", "{job}");
    assert!(
        job["error"]["message"].as_str().unwrap().contains("a-file"),
        "{job}"
    );
    assert_eq!(harness.photographs(), 0);
    assert_eq!(harness.picks().len(), 2);
}

/// A Develop cancelled while its first file is being copied ends cancelled with no photograph,
/// its picks kept and no temporary file left.
#[test]
fn copy_on_develop_cancelled_mid_copy_leaves_no_temporary_file() {
    let harness = Harness::copying("cancel", u64::MAX);
    let (_, paths) = card_with(&harness, &[("x.jpg", Shot::at("2026:09:12 10:00:00"))]);
    // Held before the second chunk: the temporary file exists and holds the first.
    let gate = harness.hold_at(Phase::Copying, 2);
    let started = harness
        .develop(
            "cancelled",
            json!({"targets": targets(&paths), "copy_to_originals": true}),
        )
        .result
        .unwrap();
    let job = &started["job_id"];
    gate.wait_reached(1, "the copy's second chunk");
    let day = harness
        .dir
        .join("originals")
        .join("2026")
        .join("2026-09-12");
    assert_eq!(
        listing(&day).len(),
        1,
        "the temporary file is being written"
    );
    let board = harness.ok("activity.list", json!({}));
    let entry = board["active"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["kind"] == "pick.develop")
        .cloned()
        .unwrap_or_else(|| panic!("the Develop is on the board: {board}"));
    assert_eq!(entry["progress"]["message"], "Copying 1 of 1");
    harness.ok("job.cancel", json!({"job_id": job}));
    gate.open();
    let settled = harness.settle(job);
    assert_eq!(settled["status"], "cancelled", "{settled}");
    harness.release_holds();
    assert!(listing(&harness.dir.join("originals")).is_empty());
    assert_eq!(harness.photographs(), 0);
    assert_eq!(harness.picks(), paths);
}

/// A RAW file's JPEG beside it is copied with it when the pair is picked as its RAW file, and
/// the plan counts its bytes. The RAW file here is one its decoder refuses, so its pick fails and
/// stays picked with both copies in place, which the next Develop would find.
#[test]
fn copy_on_develop_copies_a_raw_files_jpeg_with_it() {
    let harness = Harness::copying("pair", u64::MAX);
    let dcim = harness.dir.join("card").join("DCIM").join("100NZ8_1");
    let raw = broken_raw(&dcim.join("DSC_0001.NEF"));
    let jpeg = photo(&dcim.join("DSC_0001.JPG"), &Shot::at("2026:09:12 10:00:00"));
    let volume = card(&harness.dir.join("card"));
    harness.index(vec![record(&raw, &volume.id), record(&jpeg, &volume.id)]);
    let recorded = volume.clone();
    harness.arrange(move |tx| upsert_volume(tx, &recorded));
    harness.pick(&[&raw], "pick-pair");
    let both = raw.metadata().unwrap().len() + jpeg.metadata().unwrap().len();

    let plan = harness.ok(
        "pick.plan",
        json!({"targets": targets(std::slice::from_ref(&raw))}),
    );
    assert_eq!(
        plan["events"][0]["removable"][0]["bytes"],
        json!(both),
        "{plan}"
    );
    let job = harness.developed(
        "pair",
        json!({"targets": targets(std::slice::from_ref(&raw)), "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"][0]["path"], json!(raw), "{report}");
    let undated = harness.dir.join("originals").join("Undated");
    assert_eq!(
        untouched(&undated.join("DSC_0001.NEF")).0,
        untouched(&raw).0
    );
    assert_eq!(
        untouched(&undated.join("DSC_0001.JPG")).0,
        untouched(&jpeg).0
    );
    assert_eq!(names(&listing(&undated)), ["DSC_0001.JPG", "DSC_0001.NEF"]);
    assert_eq!(harness.picks(), [raw]);
}

/// With `use_copies` a card's pick whose copy in an indexed folder holds its bytes is developed
/// from that copy and not copied again; one whose copy holds other bytes is copied into the
/// originals folder; and with `confirm_removable` as well a card's picks stay on the card.
#[test]
fn copy_on_develop_takes_an_indexed_copy_first_and_leaves_confirmed_picks_on_the_card() {
    let harness = Harness::copying("covered", u64::MAX);
    let (_, paths) = card_with(
        &harness,
        &[
            ("x.jpg", Shot::at("2026:09:12 10:00:00")),
            ("y.jpg", Shot::at("2026:09:12 10:10:00")),
            ("z.jpg", Shot::at("2026:09:12 10:20:00")),
        ],
    );
    let (x, y, z) = (&paths[0], &paths[1], &paths[2]);
    let dump = harness.dir.join("dump").join("2026-09-12");
    fs::create_dir_all(&dump).unwrap();
    fs::copy(x, dump.join("x.jpg")).unwrap();
    let x_copy = dump.join("x.jpg").canonicalize().unwrap();
    let y_copy = photo(&dump.join("y.jpg"), &Shot::at("2026:09:12 10:10:01"));
    harness.index_paths(&[&x_copy, &y_copy]);
    let indexed = IndexedFolder {
        path: harness.dir.join("dump"),
        volume_id: volume_of(&dump, 0).unwrap().id,
        added_ms: 1,
        actor: ACTOR.into(),
    };
    let fixed = volume_of(&dump, 0).unwrap();
    harness.arrange(move |tx| {
        upsert_volume(tx, &fixed)?;
        insert_indexed_folder(tx, &indexed)
    });
    let dump_before = listing(&harness.dir.join("dump"));

    let job = harness.developed(
        "covered",
        json!({"targets": targets(&paths[..2]), "use_copies": true, "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let of = |name: &str| {
        report["developed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pick| pick["path"].as_str().unwrap().ends_with(name))
            .unwrap()
            .clone()
    };
    assert_eq!(of("x.jpg")["used"], json!(x_copy));
    assert!(of("x.jpg").get("copied_to").is_none());
    let day = harness
        .dir
        .join("originals")
        .join("2026")
        .join("2026-09-12");
    assert_eq!(of("y.jpg")["copied_to"], json!(day.join("y.jpg")));
    assert_eq!(untouched(&day.join("y.jpg")).0, untouched(y).0);
    assert_eq!(names(&listing(&day)), ["y.jpg"], "x was not copied");
    assert_eq!(listing(&harness.dir.join("dump")), dump_before);

    // Confirmed, z stays on the card whatever else is asked.
    let job = harness.developed(
        "left",
        json!({"targets": targets(&paths[2..]), "copy_to_originals": true, "confirm_removable": true}),
    );
    let report = &job["result"];
    assert!(
        report["developed"][0].get("copied_to").is_none(),
        "{report}"
    );
    assert_eq!(
        harness.state(&report["developed"][0]["asset_id"])["asset"]["locator"],
        json!(z)
    );
    assert_eq!(names(&listing(&day)), ["y.jpg"]);
}

/// A host with no originals folder refuses a copying Develop until the preference names one, and
/// a Develop of files on a fixed disk needs none.
#[test]
fn copy_on_develop_needs_an_originals_folder_only_for_removable_picks() {
    let harness = Harness::new("no-originals");
    let (_, paths) = card_with(&harness, &[("x.jpg", Shot::at("2026:09:12 10:00:00"))]);
    let refused = harness.develop(
        "no-folder",
        json!({"targets": targets(&paths), "copy_to_originals": true}),
    );
    assert_eq!(
        refused.error.expect("no originals folder").code,
        "not-ready"
    );
    let fixed = photo(
        &harness.dir.join("trip").join("k.jpg"),
        &Shot::at("2026:09:12 11:00:00"),
    );
    harness.index_paths(&[&fixed]);
    let job = harness.developed(
        "fixed",
        json!({"targets": targets(std::slice::from_ref(&fixed)), "copy_to_originals": true}),
    );
    assert_eq!(job["status"], "ready", "{job}");
    assert!(job["result"]["developed"][0].get("copied_to").is_none());
}
