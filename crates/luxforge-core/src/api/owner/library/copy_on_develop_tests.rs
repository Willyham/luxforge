//! Copying a card's picks into the originals folder as a Develop brings them in, through the
//! catalog owner as clients call it (`docs/design/connected-cameras.md`): byte-identical copies in
//! dated folders that the photographs name, the card's files and listing unchanged; a copy already
//! there reused and other bytes given the next suffix; a copy that does not verify deleted and its
//! pick left picked; a full or unwritable originals folder refusing before anything is copied; a
//! cancel mid-copy leaving no temporary file; `library.undo` keeping the copies, which a Develop
//! again reuses; a RAW+JPEG pair copied together; `use_copies` winning over copying, and
//! `confirm_removable` alone leaving photographs on the card; and the card's copied files "In the
//! catalog". Every file is written in a scratch directory, and the originals folder is the
//! harness's own Pictures folder's.
use super::develop_picks_tests::{Harness, asset_of, card, envelope};
use crate::{
    catalog_types::{IndexRoot, IndexedFolder, RootKind, Volume},
    editor::{insert_indexed_folder, upsert_volume},
    index::{upsert_root, volume_of},
    library::{
        develop::develop_picks_tests::{Shot, photo, record, untouched},
        locate::Phase,
    },
};
use luxforge_test_macros::slow;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A card in `harness.dir/card` holding `shots` in its `DCIM/100NZ8_1` folder, recorded as a
/// removable volume, indexed as a card, its files listed in the index: the volume and the files.
fn card_with(harness: &Harness, shots: &[(&str, Shot)]) -> (Volume, Vec<PathBuf>) {
    let mount = harness.dir.join("card");
    let dcim = mount.join("DCIM").join("100NZ8_1");
    let paths: Vec<PathBuf> = shots
        .iter()
        .map(|(name, shot)| photo(&dcim.join(name), shot))
        .collect();
    let card = card(&mount.canonicalize().unwrap());
    list_card(harness, &card, &paths);
    (card, paths)
}

/// Record `card` in the catalog and list its root and `paths` in the index.
fn list_card(harness: &Harness, card: &Volume, paths: &[PathBuf]) {
    let recorded = card.clone();
    harness.arrange(move |tx| upsert_volume(tx, &recorded));
    harness.index(paths.iter().map(|path| record(path, &card.id)).collect());
    let root = IndexRoot {
        path: card.mount_point.clone(),
        kind: RootKind::Card,
        volume_id: card.id.clone(),
        listed_ms: Some(1),
        file_count: Some(paths.len() as u32),
        offline: false,
    };
    harness.run(move |owner| {
        let mut index = owner.service.index().unwrap();
        let tx = index.connection_mut().transaction().unwrap();
        upsert_root(&tx, &root).unwrap();
        tx.commit().unwrap();
    });
}

/// The default originals folder of a configured harness.
fn originals(harness: &Harness) -> PathBuf {
    harness.dir.join("Pictures").join("Luxforge")
}

/// Every file under `dir` with the SHA-256 of its bytes, by path; none when it does not exist.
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
            found.push((
                path.clone(),
                format!("{:x}", Sha256::digest(fs::read(&path).unwrap())),
            ));
        }
    }
    found.sort();
    found
}

/// The SHA-256 of the file at `path`.
fn sha(path: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}

/// The report row of the file named `name`.
fn row<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["developed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"].as_str().unwrap().ends_with(name))
        .unwrap_or_else(|| panic!("{name} was not developed: {report}"))
}

/// Develop `paths` with `options` and wait, answering the finished job.
fn develop(harness: &Harness, request_id: &str, paths: &[&PathBuf], options: Value) -> Value {
    let mut params = json!({"targets": {"kind": "paths", "paths": paths}});
    for (key, value) in options.as_object().unwrap() {
        params[key] = value.clone();
    }
    harness.developed(request_id, params)
}

/// A card's picks are refused naming their bytes, planned with the dated folders copying them
/// fills, and with `copy_to_originals` copied byte for byte into `<originals>/2026/2026-09-12` and
/// `<originals>/Undated` with the card's modification times; each photograph's original is its
/// copy, on its volume; the card's bytes and listing are unchanged; and the card's files are "In
/// the catalog" by the photographs of their copies.
#[test]
#[slow]
fn copy_on_develop_copies_card_picks_into_dated_folders_that_the_photographs_name() {
    let harness = Harness::configured("copy-dated");
    let (card, paths) = card_with(
        &harness,
        &[
            ("DSC_0001.JPG", Shot::at("2026:09:12 10:00:00")),
            ("DSC_0002.JPG", Shot::undated("3001299")),
        ],
    );
    let card_before = listing(&card.mount_point);
    let times: Vec<_> = paths.iter().map(|path| untouched(path).2).collect();
    let refs: Vec<&PathBuf> = paths.iter().collect();
    harness.pick(&refs, "pick-copy");
    let bytes: u64 = paths
        .iter()
        .map(|path| path.metadata().unwrap().len())
        .sum();
    let originals = originals(&harness);
    let dated = originals.join("2026").join("2026-09-12");
    let undated = originals.join("Undated");

    let plan = harness.ok(
        "pick.plan",
        json!({"targets": {"kind": "paths", "paths": refs}}),
    );
    let removable: Vec<Value> = plan["events"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|event| event["removable"].as_array().cloned().unwrap_or_default())
        .collect();
    let planned_bytes: u64 = removable.iter().map(|r| r["bytes"].as_u64().unwrap()).sum();
    assert_eq!(planned_bytes, bytes, "{plan}");
    let folders: Vec<Value> = removable
        .iter()
        .flat_map(|r| r["copy_to"].as_array().cloned().unwrap())
        .collect();
    assert_eq!(folders, [json!(dated), json!(undated)], "{plan}");
    assert!(removable.iter().all(|r| r["kind"] == "card"));

    let refused = harness
        .develop(
            "refused",
            json!({"targets": {"kind": "paths", "paths": refs}}),
        )
        .error
        .expect("card picks are refused");
    assert_eq!(refused.code, "conflict");
    assert!(
        refused.message.contains("copy_to_originals"),
        "{}",
        refused.message
    );
    assert_eq!(refused.data.unwrap()["bytes"], json!(bytes));
    assert!(!originals.exists(), "a refusal copies nothing");

    let job = develop(&harness, "copy", &refs, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "ready", "{job}");
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    for (path, folder, modified) in [
        (&paths[0], &dated, times[0]),
        (&paths[1], &undated, times[1]),
    ] {
        let name = path.file_name().unwrap().to_str().unwrap();
        let copy = folder.join(name);
        assert_eq!(sha(&copy), sha(path), "{name} is copied byte for byte");
        assert_eq!(copy.metadata().unwrap().modified().unwrap(), modified);
        let developed = row(report, name);
        assert_eq!(developed["path"], json!(path));
        assert_eq!(developed["copied_to"], json!(copy));
        assert!(developed.get("used").is_none());
        let asset = harness.state(&developed["asset_id"])["asset"].clone();
        assert_eq!(
            asset["locator"],
            json!(copy),
            "the photograph names the copy"
        );
        assert_eq!(asset["fingerprint"], json!(sha(path)));
    }
    assert_eq!(listing(&originals).len(), 2, "two copies and nothing else");
    assert_eq!(
        listing(&card.mount_point),
        card_before,
        "the card is as it was"
    );
    for (path, modified) in paths.iter().zip(&times) {
        assert_eq!(untouched(path).2, *modified);
    }
    assert!(harness.picks().is_empty());
    // No photograph names the card's files: each is in the catalog by its copy's photograph.
    let view = harness.ok(
        "browse.view",
        json!({"source": {"kind": "card", "volume_id": card.id}}),
    );
    assert_eq!(
        (view["count"].clone(), view["in_catalog"].clone()),
        (json!(2), json!(2)),
        "{view}"
    );
    let rows = harness.ok("browse.rows", json!({"from": 0, "count": 2}));
    for at in 0..2 {
        let shown = &rows["rows"][at];
        let name = shown["file_name"].as_str().unwrap();
        assert_eq!(
            shown["developed_as"],
            asset_of(report, name),
            "{name} is developed as its copy's photograph"
        );
    }
}

/// A file of its name with its bytes in the dated folder is used as it is; one with other bytes is
/// kept and the copy takes the next suffix. Nothing in the originals folder is replaced.
#[test]
#[slow]
fn copy_on_develop_reuses_the_same_bytes_and_suffixes_other_bytes() {
    let harness = Harness::configured("copy-names");
    let (_, paths) = card_with(
        &harness,
        &[
            ("DSC_0001.JPG", Shot::at("2026:09:12 10:00:00")),
            ("DSC_0002.JPG", Shot::at("2026:09:12 10:05:00")),
        ],
    );
    let dated = originals(&harness).join("2026").join("2026-09-12");
    fs::create_dir_all(&dated).unwrap();
    fs::copy(&paths[0], dated.join("DSC_0001.JPG")).unwrap();
    // Another frame's bytes under the second file's name.
    let other = photo(
        &dated.join("DSC_0002.JPG"),
        &Shot::at("2026:09:12 10:05:01"),
    );
    let other_before = untouched(&other);
    let refs: Vec<&PathBuf> = paths.iter().collect();
    harness.pick(&refs, "pick-names");
    let job = develop(&harness, "names", &refs, json!({"copy_to_originals": true}));
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    assert_eq!(
        row(report, "DSC_0001.JPG")["copied_to"],
        json!(dated.join("DSC_0001.JPG")),
        "the same bytes are used as they are"
    );
    let suffixed = dated.join("DSC_0002-2.JPG");
    assert_eq!(row(report, "DSC_0002.JPG")["copied_to"], json!(suffixed));
    assert_eq!(sha(&suffixed), sha(&paths[1]));
    assert_eq!(untouched(&other), other_before, "never replaced");
    assert_eq!(listing(&dated).len(), 3);
}

/// A copy whose bytes do not read back as the card's is deleted, and its pick fails with
/// read-error and stays picked; nothing is developed of it.
#[test]
#[slow]
fn copy_on_develop_deletes_a_copy_that_does_not_verify() {
    let harness = Harness::configured("copy-verify");
    let (card, paths) = card_with(
        &harness,
        &[("DSC_0001.JPG", Shot::at("2026:09:12 10:00:00"))],
    );
    let card_before = listing(&card.mount_point);
    harness.pick(&[&paths[0]], "pick-verify");
    let dated = originals(&harness).join("2026").join("2026-09-12");
    // Held once the temporary file is written, before it is read back: it is damaged meanwhile.
    let gate = harness.hold_at(Phase::Copied, 1);
    let started = harness
        .develop(
            "verify",
            json!({"targets": {"kind": "paths", "paths": [&paths[0]]}, "copy_to_originals": true}),
        )
        .result
        .unwrap();
    gate.wait_reached(1, "the written copy");
    let written = listing(&dated);
    assert_eq!(written.len(), 1, "one temporary file");
    let mut damaged = fs::read(&written[0].0).unwrap();
    let last = damaged.len() - 3;
    damaged[last] ^= 0xff;
    fs::write(&written[0].0, damaged).unwrap();
    gate.open();
    let job = harness.settle(&started["job_id"]);
    harness.release_holds();
    let report = &job["result"];
    assert_eq!(report["developed"], json!([]), "{job}");
    assert_eq!(report["failed"][0]["path"], json!(paths[0]));
    assert_eq!(report["failed"][0]["code"], "read-error", "{report}");
    assert_eq!(listing(&dated), [], "the copy is deleted");
    assert_eq!(harness.picks(), [paths[0].clone()]);
    assert_eq!(harness.photographs(), 0);
    assert_eq!(listing(&card.mount_point), card_before);
}

/// Before anything is copied, a Develop is refused whole: with resource-limit naming both figures
/// when the copies need more than the originals folder's volume has free, with read-error naming
/// the folder when it cannot be made, and with not-ready when there is no originals folder.
#[test]
#[slow]
fn copy_on_develop_refuses_a_full_or_unwritable_originals_folder_before_copying() {
    let harness = Harness::configured("copy-room");
    let (card, paths) = card_with(
        &harness,
        &[
            ("DSC_0001.JPG", Shot::at("2026:09:12 10:00:00")),
            ("DSC_0002.JPG", Shot::at("2026:09:12 10:05:00")),
        ],
    );
    let card_before = listing(&card.mount_point);
    let refs: Vec<&PathBuf> = paths.iter().collect();
    harness.pick(&refs, "pick-room");
    let bytes: u64 = paths
        .iter()
        .map(|path| path.metadata().unwrap().len())
        .sum();
    harness.run(move |owner| owner.originals_room = Some(bytes - 1));
    let job = develop(&harness, "full", &refs, json!({"copy_to_originals": true}));
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["error"]["code"], "resource-limit");
    let data = &job["error"]["data"];
    assert_eq!(
        (data["copy_bytes"].clone(), data["available_bytes"].clone()),
        (json!(bytes), json!(bytes - 1))
    );
    assert_eq!(listing(&originals(&harness)), [], "nothing is copied");

    // An originals folder under a file cannot be made.
    harness.run(|owner| owner.originals_room = None);
    let blocker = harness.dir.join("blocker");
    fs::write(&blocker, b"a file").unwrap();
    let unwritable = blocker.join("Originals");
    harness.ok("preferences.set", json!({"originals_folder": unwritable}));
    let job = develop(
        &harness,
        "unwritable",
        &refs,
        json!({"copy_to_originals": true}),
    );
    assert_eq!(job["status"], "failed", "{job}");
    assert_eq!(job["error"]["code"], "read-error");
    assert_eq!(job["error"]["data"]["folder"], json!(unwritable));
    assert!(
        job["error"]["message"]
            .as_str()
            .unwrap()
            .contains("blocker"),
        "{job}"
    );
    assert_eq!(harness.photographs(), 0);
    assert_eq!(harness.picks().len(), 2);
    assert_eq!(listing(&card.mount_point), card_before);

    // A host with no Pictures folder and no chosen folder has nowhere to copy to.
    let bare = Harness::new("copy-nowhere");
    let (_, paths) = card_with(&bare, &[("DSC_0001.JPG", Shot::at("2026:09:12 10:00:00"))]);
    bare.pick(&[&paths[0]], "pick-nowhere");
    let refused = bare
        .develop(
            "nowhere",
            json!({"targets": {"kind": "paths", "paths": [&paths[0]]}, "copy_to_originals": true}),
        )
        .error
        .expect("there is no originals folder");
    assert_eq!(refused.code, "not-ready", "{}", refused.message);
}

/// Cancelled while it copies, a Develop deletes the temporary file it was writing, develops
/// nothing and leaves the pick picked; its progress said it was copying meanwhile.
#[test]
#[slow]
fn copy_on_develop_cancelled_mid_copy_leaves_no_temporary_file() {
    let harness = Harness::configured("copy-cancel");
    let mount = harness.dir.join("card");
    let path = photo(
        &mount.join("DCIM").join("100NZ8_1").join("DSC_0001.JPG"),
        &Shot::at("2026:09:12 10:00:00"),
    );
    // Past two chunks, so the copy is held between them.
    let mut bytes = fs::read(&path).unwrap();
    bytes.resize(bytes.len() + 2 * crate::library::locate::CHUNK, 0);
    fs::write(&path, bytes).unwrap();
    let card = card(&mount.canonicalize().unwrap());
    list_card(&harness, &card, std::slice::from_ref(&path));
    let card_before = listing(&card.mount_point);
    harness.pick(&[&path], "pick-cancel");
    let gate = harness.hold_at(Phase::Copying, 2);
    let started = harness
        .develop(
            "cancel",
            json!({"targets": {"kind": "paths", "paths": [&path]}, "copy_to_originals": true}),
        )
        .result
        .unwrap();
    let job = &started["job_id"];
    gate.wait_reached(1, "the second chunk");
    let dated = originals(&harness).join("2026").join("2026-09-12");
    assert_eq!(
        listing(&dated).len(),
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
    assert_eq!(entry["progress"]["message"], "Copying 1 of 1", "{entry}");
    harness.ok("job.cancel", json!({"job_id": job}));
    gate.open();
    let settled = harness.settle(job);
    harness.release_holds();
    assert_eq!(settled["status"], "cancelled", "{settled}");
    assert_eq!(
        listing(&originals(&harness)),
        [],
        "no temporary file is left"
    );
    assert_eq!(harness.photographs(), 0);
    assert_eq!(harness.picks(), std::slice::from_ref(&path));
    assert_eq!(listing(&card.mount_point), card_before);
}

/// `library.undo` of a copying Develop sends its photographs back and picks the card's files
/// again, keeping the copies, which a Develop again reuses rather than copying anew.
#[test]
#[slow]
fn copy_on_develop_undo_keeps_the_copies_and_a_develop_again_reuses_them() {
    let harness = Harness::configured("copy-undo");
    let (_, paths) = card_with(
        &harness,
        &[("DSC_0001.JPG", Shot::at("2026:09:12 10:00:00"))],
    );
    harness.pick(&[&paths[0]], "pick-undo");
    let job = develop(
        &harness,
        "first",
        &[&paths[0]],
        json!({"copy_to_originals": true}),
    );
    let copy = PathBuf::from(
        row(&job["result"], "DSC_0001.JPG")["copied_to"]
            .as_str()
            .unwrap(),
    );
    let copied = untouched(&copy);
    let undone = harness.ok("library.undo", json!({"mutation": envelope("undo")}));
    assert_eq!(undone["outcome"], "applied", "{undone}");
    assert_eq!(harness.photographs(), 0);
    assert_eq!(
        harness.picks(),
        [paths[0].clone()],
        "the card's file is picked"
    );
    assert_eq!(untouched(&copy), copied, "the copy is kept");

    let job = develop(
        &harness,
        "again",
        &[&paths[0]],
        json!({"copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(row(report, "DSC_0001.JPG")["copied_to"], json!(copy));
    assert_eq!(untouched(&copy), copied, "used as it is");
    assert_eq!(listing(&originals(&harness)).len(), 1);
    assert_eq!(harness.photographs(), 1);
}

/// A RAW file picked with its JPEG beside it copies both into its dated folder; the catalog
/// develops the RAW file.
#[test]
#[slow]
fn copy_on_develop_copies_a_raw_and_jpeg_pair_together() {
    use crate::merge::hdr::hdr_bracket::{Bracket, BracketSpec};
    let harness = Harness::configured("copy-pair");
    let mount = harness.dir.join("card");
    let dcim = mount.join("DCIM").join("100LXF_1");
    let bracket = Bracket::new(&BracketSpec {
        frames: 2,
        noise: false,
        ..BracketSpec::default()
    });
    luxforge_raw::admit_test_cameras();
    fs::create_dir_all(&dcim).unwrap();
    fs::write(dcim.join("LXF_0001.DNG"), bracket.dng(0)).unwrap();
    let raw = dcim.join("LXF_0001.DNG").canonicalize().unwrap();
    // The JPEG the camera wrote beside it, at the same second.
    let jpeg = photo(&dcim.join("LXF_0001.JPG"), &Shot::at("2026:06:21 20:15:30"));
    let card = card(&mount.canonicalize().unwrap());
    list_card(&harness, &card, &[raw.clone(), jpeg.clone()]);
    let card_before = listing(&card.mount_point);
    harness.pick(&[&raw], "pick-pair");
    let job = develop(
        &harness,
        "pair",
        &[&raw],
        json!({"copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let dated = originals(&harness).join("2026").join("2026-06-21");
    assert_eq!(
        row(report, "LXF_0001.DNG")["copied_to"],
        json!(dated.join("LXF_0001.DNG"))
    );
    assert_eq!(report["developed"].as_array().unwrap().len(), 1);
    assert_eq!(
        listing(&dated),
        [
            (dated.join("LXF_0001.DNG"), sha(&raw)),
            (dated.join("LXF_0001.JPG"), sha(&jpeg)),
        ],
        "both files of the pair are copied"
    );
    assert_eq!(harness.photographs(), 1);
    assert_eq!(listing(&card.mount_point), card_before);
}

/// `use_copies` wins for the picks a verified copy in an indexed folder covers, which are not
/// copied; `copy_to_originals` copies the rest, winning over `confirm_removable`; and
/// `confirm_removable` alone develops from the card, which the photograph then names.
#[test]
#[slow]
fn copy_on_develop_yields_to_use_copies_and_confirm_removable_alone_stays_on_the_card() {
    let harness = Harness::configured("copy-precedence");
    let (card, paths) = card_with(
        &harness,
        &[
            ("DSC_0001.JPG", Shot::at("2026:09:12 10:00:00")),
            ("DSC_0002.JPG", Shot::at("2026:09:12 10:05:00")),
            ("DSC_0003.JPG", Shot::at("2026:09:12 10:10:00")),
            ("DSC_0004.JPG", Shot::at("2026:09:12 10:15:00")),
        ],
    );
    let card_before = listing(&card.mount_point);
    // The first file's copy in an indexed folder on a fixed volume.
    let dump = harness.dir.join("dump");
    fs::create_dir_all(&dump).unwrap();
    fs::copy(&paths[0], dump.join("DSC_0001.JPG")).unwrap();
    let dumped = dump.join("DSC_0001.JPG").canonicalize().unwrap();
    let fixed = volume_of(&dump, 0).unwrap();
    harness.index(vec![record(&dumped, &fixed.id)]);
    let indexed = IndexedFolder {
        path: dump.clone(),
        volume_id: fixed.id.clone(),
        added_ms: 1,
        actor: "develop-client".into(),
    };
    harness.arrange(move |tx| {
        upsert_volume(tx, &fixed)?;
        insert_indexed_folder(tx, &indexed)
    });
    let refs: Vec<&PathBuf> = paths.iter().collect();
    harness.pick(&refs, "pick-precedence");
    let dated = originals(&harness).join("2026").join("2026-09-12");

    let job = develop(
        &harness,
        "copies",
        &[&paths[0], &paths[1]],
        json!({"use_copies": true, "copy_to_originals": true}),
    );
    let report = &job["result"];
    assert_eq!(report["failed"], json!([]), "{report}");
    let first = row(report, "DSC_0001.JPG");
    assert_eq!(first["used"], json!(dumped));
    assert!(first.get("copied_to").is_none(), "{first}");
    assert_eq!(
        row(report, "DSC_0002.JPG")["copied_to"],
        json!(dated.join("DSC_0002.JPG"))
    );

    let job = develop(
        &harness,
        "both",
        &[&paths[2]],
        json!({"copy_to_originals": true, "confirm_removable": true}),
    );
    assert_eq!(
        row(&job["result"], "DSC_0003.JPG")["copied_to"],
        json!(dated.join("DSC_0003.JPG")),
        "copying wins over confirm_removable"
    );

    let job = develop(
        &harness,
        "confirmed",
        &[&paths[3]],
        json!({"confirm_removable": true}),
    );
    let report = &job["result"];
    let fourth = row(report, "DSC_0004.JPG");
    assert!(fourth.get("copied_to").is_none(), "{fourth}");
    assert_eq!(
        harness.state(&fourth["asset_id"])["asset"]["locator"],
        json!(paths[3]),
        "the photograph is on the card"
    );
    assert_eq!(
        listing(&dated)
            .into_iter()
            .map(|(path, _)| path)
            .collect::<Vec<_>>(),
        [dated.join("DSC_0002.JPG"), dated.join("DSC_0003.JPG")]
    );
    assert_eq!(listing(&card.mount_point), card_before);
    assert!(harness.picks().is_empty());
}
