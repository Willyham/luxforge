//! `card.sync` through the owner, over a scratch folder standing in the mount table as a card: its
//! answer, job and event, what its targets copy, its refusals, and the card, the catalog and the
//! index it leaves alone.
use super::*;

const FOLDER: &str = "DCIM/100NZ6_1";

/// A fixture with a card of a RAW+JPEG pair, a JPEG and a video, listed; its volume's id.
fn carded(name: &str) -> (Fixture, PathBuf, Value) {
    let fixture = Fixture::new(name);
    let (_, card, _) = mounts(&fixture);
    let folder = card.join(FOLDER);
    put(&folder.join("DSC_0001.NEF"), b"not a raw file");
    put(&folder.join("DSC_0002.jpg"), &camera_jpeg());
    put(&folder.join("MOV_0003.MOV"), b"a video");
    put(&folder.join("._DSC_0001.NEF"), b"hidden");
    let owner = fixture.owner();
    let client = owner.register();
    let id = ok(owner, client, "card.list", json!({}))["cards"][0]["volume"]["id"].clone();
    refresh(owner, client, json!({"kind": "card", "volume_id": id}));
    (fixture, card, id)
}

/// The names in the card's folder as it was copied under `folder`.
fn copied(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder.join(FOLDER))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Everything on the card is copied, what the index does not list too, and the card, the index and
/// the catalog are as they were; the job records one event.
#[test]
fn card_sync_copies_without_touching_the_card_the_catalog_or_the_index() {
    let (fixture, card, id) = carded("card-sync");
    let owner = fixture.owner();
    let client = owner.register();
    let state = || {
        (
            manifest(&card),
            fixture.rows(),
            fixture.revision(),
            ok(owner, client, "library.journal", json!({})),
            ok(owner, client, "pick.list", json!({})),
            ok(owner, client, "catalog.info", json!({})),
        )
    };
    let before = state();
    let folder = fixture.dir.join("Backup/Nikon");
    let request = json!({"volume_id": id, "folder": folder});
    let started = ok(owner, client, "card.sync", request.clone());
    let job = finished(owner, client, &started["job_id"]);
    let bytes = 2 * camera_jpeg().len()
        + std::fs::metadata(card.join("PRIVATE/clip.jpg"))
            .unwrap()
            .len() as usize
        + b"not a raw file".len()
        + b"a video".len();
    assert_eq!(
        (&job["status"], &job["kind"], &job["result"]),
        (
            &json!("ready"),
            &json!("card-sync"),
            &json!({
                "volume_id": id, "folder": folder, "files": 5, "copied": 5, "skipped": 0,
                "not_copied": 0, "conflict_count": 0, "conflicts": [], "failed_count": 0,
                "failed": [], "bytes": bytes,
            })
        )
    );
    assert_eq!(state(), before);
    let events = ok(owner, client, "events.since", json!({"after": 0}));
    let ended: Vec<&Value> = (events["events"].as_array().unwrap().iter())
        .filter(|event| event["job_id"] == started["job_id"])
        .collect();
    assert_eq!(ended.len(), 1, "{events}");
    assert_eq!(ended[0]["method"], "card.sync");

    let again = ok(owner, client, "card.sync", request);
    let job = finished(owner, client, &again["job_id"]);
    assert_eq!(
        (&job["result"]["copied"], &job["result"]["skipped"]),
        (&json!(0), &json!(5))
    );
}

/// With `targets` those files alone: a view of RAW files without their JPEGs, of JPEGs without
/// their RAW files, a selected RAW file with its pair's JPEG. Files of another folder are refused.
#[test]
fn card_sync_copies_what_its_targets_name() {
    let (fixture, _, id) = carded("card-sync-targets");
    let owner = fixture.owner();
    let client = owner.register();
    let sync = |folder: &Path, targets: Value| json!({"volume_id": id, "folder": folder, "targets": targets});
    let run = |name: &str, targets: Value| {
        let folder = fixture.dir.join(name);
        let started = ok(owner, client, "card.sync", sync(&folder, targets));
        let job = finished(owner, client, &started["job_id"]);
        assert_eq!(job["result"]["files"], job["result"]["copied"], "{job}");
        copied(&folder)
    };
    let view = |source: &Value, filter: Value| {
        ok(
            owner,
            client,
            "browse.view",
            json!({"source": source, "filter": filter}),
        );
        ok(
            owner,
            client,
            "browse.rows",
            json!({"from": 0, "count": 100}),
        )["rows"]
            .clone()
    };
    let card = json!({"kind": "card", "volume_id": id});
    view(&card, json!({"kinds": ["raw"]}));
    assert_eq!(run("raw", json!({"kind": "view"})), ["DSC_0001.NEF"]);
    view(&card, json!({"kinds": ["jpeg"]}));
    assert_eq!(
        run("jpeg", json!({"kind": "view"})),
        ["DSC_0001.jpg", "DSC_0002.jpg"]
    );
    let rows = view(&card, json!({}));
    let raw = (rows.as_array().unwrap().iter())
        .find(|row| row["file_name"] == "DSC_0001.NEF")
        .expect("the RAW file's row");
    ok(
        owner,
        client,
        "browse.select",
        json!({"range": {"start": raw["position"], "len": 1}}),
    );
    assert_eq!(
        run("selection", json!({"kind": "selection"})),
        ["DSC_0001.NEF", "DSC_0001.jpg"]
    );

    let drive = json!({"kind": "folder", "path": fixture.dir.join("Photos SSD/2026/trip")});
    refresh(owner, client, drive.clone());
    view(&drive, json!({}));
    let refusal = fixture.dir.join("Refused");
    let request = sync(&refusal, json!({"kind": "view"}));
    let (code, message) = refused(owner, client, "card.sync", request);
    assert_eq!(code, "validation");
    assert!(
        message.contains("a.jpg is not a file of NIKON Z 6"),
        "{message}"
    );
    assert!(!refusal.exists());
}

/// Refused, with nothing made: a folder on the card, a relative one, one with a `..` part, and a
/// volume that is not a mounted card.
#[test]
fn card_sync_refuses_a_folder_on_the_card_and_an_absent_card() {
    let (fixture, card, id) = carded("card-sync-refused");
    let owner = fixture.owner();
    let client = owner.register();
    let before = manifest(&card);
    let sync = |id: &Value, folder: &Path| {
        let params = json!({"volume_id": id, "folder": folder});
        refused(owner, client, "card.sync", params)
    };
    for folder in [card.clone(), card.join("DCIM"), card.join("Backup/new")] {
        let (code, message) = sync(&id, &folder);
        assert_eq!(code, "validation");
        assert!(message.contains("on NIKON Z 6 itself"), "{message}");
    }
    assert!(!card.join("Backup").exists());
    assert_eq!(manifest(&card), before);
    assert_eq!(sync(&id, Path::new("Backup")).0, "validation");
    let climbing = fixture.dir.join("missing/../NIKON Z 6/Backup");
    assert_eq!(sync(&id, &climbing).0, "validation");
    let absent = json!("volume-00000000000000000000000000000009");
    let folder = fixture.dir.join("Backup");
    assert_eq!(sync(&absent, &folder).0, "source-unavailable");
    assert!(!folder.exists());
}
