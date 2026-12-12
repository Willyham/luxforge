//! The confirmation and the filmstrip as plain data: what the confirmation proposes and says, the
//! `pick.develop` it sends for each choice — a place, an existing folder with or without its day
//! folders, a card's copies used or not — the strip's steps, window and folder reads, and the model
//! the views draw.
use super::*;
use luxforge_core::catalog_types::{
    CatalogFolder, DevelopOutcome, DevelopedPick, EventId, ItemFailure, LibraryChangeSeq,
    RemovablePicks, VolumeId,
};
use std::path::{Path, PathBuf};

fn event(
    name: &str,
    count: u32,
    folder: FolderChoice,
    removable: Vec<RemovablePicks>,
) -> PlannedEvent {
    PlannedEvent {
        event_id: Some(EventId::of(Path::new(&format!("/photos/{name}")), 1_000)),
        name: name.into(),
        count,
        folder,
        folder_name: None,
        removable,
        days: vec![day(2026, 9, 12), day(2026, 9, 13)],
        undated: 0,
    }
}

fn day(year: i32, month: u32, day: u32) -> LocalDay {
    LocalDay::from_ymd(year, month, day).unwrap()
}

fn place(name: &str) -> FolderChoice {
    FolderChoice::Place { name: name.into() }
}

fn card(count: u32, with_copy: u32) -> RemovablePicks {
    RemovablePicks {
        volume_id: VolumeId::parse("volume-0123456789").unwrap(),
        label: "NIKON Z 8".into(),
        kind: luxforge_core::catalog_types::RemovableKind::Card,
        count,
        with_copy,
        bytes: 0,
        copy_to: Vec::new(),
    }
}

fn folder(name: &str, parent: Option<&CatalogFolderId>) -> CatalogFolder {
    CatalogFolder {
        id: CatalogFolderId::new(),
        name: name.into(),
        parent_id: parent.cloned(),
        created_ms: 1,
        event: None,
        count: 3,
        year: Some(2026),
    }
}

fn confirmation(events: Vec<PlannedEvent>, folders: Vec<CatalogFolder>) -> Confirmation {
    let count = events.iter().map(|event| event.count).sum();
    Confirmation::new(
        DevelopPlan {
            events,
            count,
            offline: 0,
        },
        CatalogFolders { folders },
        "Konstanz".into(),
    )
}

fn mutation() -> MutationRequest {
    MutationRequest {
        request_id: "desktop-1".into(),
        actor: "desktop".into(),
    }
}

/// One event proposing its place: the place's name is the field's, the folders it will make are
/// shown beneath, and Develop sends exactly the plan's place by the event's identity, the request
/// an agent writes for the same choice.
#[test]
fn filmstrip_confirmation_proposes_the_plans_place() {
    let plan_event = event("Konstanz", 18, place("Konstanz"), vec![]);
    let event_id = plan_event.event_id.clone();
    let confirm = confirmation(vec![plan_event], vec![]);
    let model = confirm_model(&confirm);
    assert_eq!(model.title, "Develop 18 picks");
    assert_eq!(model.from, "from Konstanz");
    assert_eq!(model.heading, "Into the catalog folder");
    assert_eq!(model.events.len(), 1);
    let row = &model.events[0];
    assert_eq!(row.label, None, "one event needs no label");
    assert_eq!(row.field, "Konstanz");
    assert_eq!(row.tag, "place");
    assert_eq!(
        row.folders,
        ["2026 \u{203a} Konstanz \u{203a} 12 Sep, 13 Sep"]
    );
    assert_eq!((row.existing.as_ref(), row.menu.as_ref()), (None, None));
    assert_eq!(model.notes, Vec::<String>::new());
    assert_eq!(model.copies, None);
    assert_eq!(model.refusal, None);
    assert_eq!(
        develop_params(&confirm, &mutation()),
        json!({
            "into": [{"event_id": event_id, "folder": {"kind": "place", "name": "Konstanz"}}],
            "mutation": {"request_id": "desktop-1", "actor": "desktop"},
        })
    );
}

/// An event across a new year shows a line per year, and its undated picks under Undated.
#[test]
fn filmstrip_confirmation_shows_the_folders_a_place_makes() {
    let mut across = event("Alps", 9, place("Alps"), vec![]);
    across.days = vec![day(2025, 12, 31), day(2026, 1, 1), day(2026, 1, 2)];
    across.undated = 2;
    let model = confirm_model(&confirmation(vec![across.clone()], vec![]));
    assert_eq!(
        model.events[0].folders,
        [
            "2025 \u{203a} Alps \u{203a} 31 Dec",
            "2026 \u{203a} Alps \u{203a} 1 Jan, 2 Jan",
            "Undated \u{203a} Alps",
        ]
    );
    across.days.clear();
    let model = confirm_model(&confirmation(vec![across], vec![]));
    assert_eq!(model.events[0].folders, ["Undated \u{203a} Alps"]);
}

/// Typing names the place (trimmed when sent); an empty name refuses Develop with its reason;
/// choosing an existing folder sends it by identity, with no day folders, listed and shown by its
/// path; typing over it makes it a place again.
#[test]
fn filmstrip_confirmation_renames_or_chooses_an_existing_folder() {
    let travel = folder("Travel", None);
    let alps = folder("Alps", Some(&travel.id));
    let mut confirm = confirmation(
        vec![event("Lake", 2, place("Lake"), vec![])],
        vec![travel.clone(), alps.clone()],
    );
    confirm.events[0].name = "  Lake trip ".into();
    assert_eq!(
        develop_params(&confirm, &mutation())["into"][0]["folder"],
        json!({"kind": "place", "name": "Lake trip"})
    );
    assert_eq!(
        confirm_model(&confirm).events[0].folders,
        ["2026 \u{203a} Lake trip \u{203a} 12 Sep, 13 Sep"]
    );
    confirm.events[0].name = "   ".into();
    assert_eq!(
        confirm_model(&confirm).refusal.as_deref(),
        Some("Name the place")
    );
    confirm.events[0].name = "x".repeat(MAX_LIBRARY_NAME + 1);
    assert!(confirm.refusal().is_some());
    confirm.menu = Some(0);
    let menu = confirm_model(&confirm).events[0]
        .menu
        .clone()
        .expect("open");
    assert_eq!(
        menu.iter()
            .map(|(_, label)| label.as_str())
            .collect::<Vec<_>>(),
        ["Travel", "Travel \u{203a} Alps"]
    );
    confirm.events[0].existing = Some(alps.id.clone());
    confirm.menu = None;
    let model = confirm_model(&confirm);
    let row = &model.events[0];
    assert_eq!(row.field, "Alps");
    assert_eq!(row.existing.as_deref(), Some("Travel \u{203a} Alps"));
    assert_eq!(row.folders, ["Travel \u{203a} Alps"]);
    assert_eq!(row.tag, "existing folder");
    assert_eq!(model.refusal, None, "an existing folder needs no name");
    assert_eq!(
        develop_params(&confirm, &mutation())["into"][0]["folder"],
        json!({"kind": "existing", "folder_id": alps.id})
    );
}

/// Picks from an event that already has a folder default to it with its day folders; several
/// events are listed with their counts, each into its own folder.
#[test]
fn filmstrip_confirmation_lists_several_events_and_an_earlier_folder() {
    let year = folder("2026", None);
    let earlier = folder("Konstanz", Some(&year.id));
    let mut proposed = event(
        "Konstanz",
        12,
        FolderChoice::Existing {
            folder_id: earlier.id.clone(),
            days: true,
        },
        vec![],
    );
    proposed.folder_name = Some(earlier.name.clone());
    let confirm = confirmation(
        vec![proposed, event("Brighton", 1, place("Brighton"), vec![])],
        vec![year.clone(), earlier.clone()],
    );
    let model = confirm_model(&confirm);
    assert_eq!(model.title, "Develop 13 picks");
    assert_eq!(model.heading, "Into catalog folders");
    let labels: Vec<_> = model
        .events
        .iter()
        .map(|row| row.label.clone().unwrap())
        .collect();
    assert_eq!(
        labels,
        ["Konstanz \u{b7} 12 picks", "Brighton \u{b7} 1 pick"]
    );
    assert_eq!(
        model.events[0].existing.as_deref(),
        Some("2026 \u{203a} Konstanz")
    );
    assert_eq!(model.events[0].field, "Konstanz");
    assert_eq!(
        model.events[0].folders,
        ["2026 \u{203a} Konstanz \u{203a} 12 Sep, 13 Sep"]
    );
    assert_eq!(model.events[1].field, "Brighton");
    let into = &develop_params(&confirm, &mutation())["into"];
    assert_eq!(
        into[0]["folder"],
        json!({"kind": "existing", "folder_id": earlier.id, "days": true})
    );
    assert_eq!(into[1]["folder"]["kind"], "place");
    assert_ne!(into[0]["event_id"], into[1]["event_id"]);
}

/// A card's picks: their copies used once the fingerprints match when every one has a copy; the
/// card confirmed for those without one; and every one from the card when the copies are not used.
/// Offline picks are said to wait.
#[test]
fn filmstrip_confirmation_says_what_happens_to_card_picks() {
    let with = |removable: RemovablePicks, offline: u32| {
        let mut confirm = confirmation(
            vec![event("Konstanz", 18, place("Konstanz"), vec![removable])],
            vec![],
        );
        confirm.plan.offline = offline;
        confirm
    };
    let all_copied = with(card(12, 12), 0);
    let model = confirm_model(&all_copied);
    assert_eq!(
        model.notes,
        [
            "12 picks are on NIKON Z 8. Their copies in indexed folders will be used once the \
          fingerprints match."
        ]
    );
    assert_eq!(model.copies, Some(true));
    let params = develop_params(&all_copied, &mutation());
    assert_eq!(params["use_copies"], true);
    assert!(params.get("confirm_removable").is_none());

    let mut card_only = with(card(12, 12), 0);
    card_only.use_copies = false;
    assert_eq!(
        confirm_model(&card_only).notes,
        ["12 picks are on NIKON Z 8. They are developed from it, and the catalog points at it."]
    );
    let params = develop_params(&card_only, &mutation());
    assert!(params.get("use_copies").is_none());
    assert_eq!(params["confirm_removable"], true);

    let none_copied = with(card(3, 0), 2);
    let model = confirm_model(&none_copied);
    assert_eq!(model.copies, None, "nothing to use");
    assert_eq!(
        model.notes,
        [
            "3 picks are on NIKON Z 8. They are developed from it, and the catalog points at it.",
            "2 picks are offline: they stay picked until their volume is connected.",
        ]
    );
    let params = develop_params(&none_copied, &mutation());
    assert!(params.get("use_copies").is_none());
    assert_eq!(params["confirm_removable"], true);

    assert_eq!(
        confirm_model(&with(card(3, 2), 0)).notes,
        [
            "3 picks are on NIKON Z 8. 2 have copies in indexed folders, used once the fingerprints \
          match; the other is developed from it, and the catalog points at it."
        ]
    );
    assert_eq!(
        confirm_model(&with(card(3, 1), 0)).notes,
        [
            "3 picks are on NIKON Z 8. 1 has a copy in indexed folders, used once the fingerprints \
          match; the other 2 are developed from it, and the catalog points at it."
        ]
    );
    let mixed = with(card(12, 8), 0);
    assert_eq!(
        confirm_model(&mixed).notes,
        [
            "12 picks are on NIKON Z 8. 8 have copies in indexed folders, used once the \
          fingerprints match; the other 4 are developed from it, and the catalog points at it."
        ]
    );
    let params = develop_params(&mixed, &mutation());
    assert_eq!(params["use_copies"], true);
    assert_eq!(params["confirm_removable"], true);
}

fn developed(name: &str, asset: &AssetId, used: Option<&str>) -> DevelopedPick {
    DevelopedPick {
        path: PathBuf::from(format!("/Volumes/CARD/DCIM/{name}")).into(),
        used: used.map(PathBuf::from),
        copied_to: None,
        asset_id: asset.clone(),
        outcome: DevelopOutcome::Created,
        folder_id: CatalogFolderId::new(),
        chosen_folder_id: CatalogFolderId::new(),
    }
}

/// The photographs a Develop answers are its photographs in order, each once, named by the file
/// each was developed from; the sentence counts them and names the first failure.
#[test]
fn filmstrip_holds_what_the_develop_answered_until_its_folder_is_read() {
    let (a, b) = (AssetId::new(), AssetId::new());
    let report = DevelopReport {
        developed: vec![
            developed("DSC_0001.JPG", &a, Some("/Users/x/Card dumps/DSC_0001.JPG")),
            developed("DSC_0002.JPG", &b, None),
            developed("COPY_0002.JPG", &b, None),
        ],
        failed: vec![],
        changes: vec![LibraryChangeSeq(4)],
    };
    let photos = developed_photos(&report);
    assert_eq!(
        photos,
        [
            StripPhoto {
                kind: None,
                asset_id: a.clone(),
                name: "DSC_0001.JPG".into()
            },
            StripPhoto {
                kind: None,
                asset_id: b.clone(),
                name: "DSC_0002.JPG".into()
            },
        ]
    );
    assert_eq!(developed_sentence(&report, |_| None), "Developed 2");
    let failed = DevelopReport {
        failed: vec![ItemFailure {
            path: "/Volumes/CARD/DCIM/DSC_0003.JPG".into(),
            asset_id: None,
            code: "source-unavailable".into(),
            message: "the volume CARD is not connected".into(),
        }],
        ..report.clone()
    };
    assert_eq!(
        developed_sentence(&failed, |_| None),
        "Developed 2 \u{b7} 1 could not be developed \u{b7} DSC_0003.JPG: the volume CARD is not \
         connected"
    );
    let nothing = DevelopReport {
        developed: vec![],
        ..failed
    };
    assert_eq!(
        developed_sentence(&nothing, |_| None),
        "Could not develop the picks \u{b7} DSC_0003.JPG: the volume CARD is not connected"
    );
}

/// A camera disconnected while its picks were copied: the picks it could not give are said once,
/// by the camera's name, as not copied and still picked.
#[test]
fn connected_camera_disconnect_mid_copy_says_the_picks_stay_picked() {
    let camera = DeviceKey::parse(&"ab".repeat(16)).unwrap();
    let gone = |name: &str| ItemFailure {
        path: FilePlace::Device(
            luxforge_core::catalog_types::DeviceLocator::new(
                camera,
                &format!("DCIM/100_FUJI/{name}"),
            )
            .unwrap(),
        ),
        asset_id: None,
        code: "source-unavailable".into(),
        message: "X100VI was disconnected".into(),
    };
    let a = AssetId::new();
    let report = DevelopReport {
        developed: vec![developed("DSCF0001.JPG", &a, None)],
        failed: vec![
            gone("DSCF0002.JPG"),
            gone("DSCF0003.JPG"),
            gone("DSCF0004.JPG"),
        ],
        changes: vec![LibraryChangeSeq(4)],
    };
    let named = |device: DeviceKey| (device == camera).then(|| "X100VI".to_owned());
    assert_eq!(
        developed_sentence(&report, named),
        "Developed 1 \u{b7} X100VI was disconnected; 3 photographs were not copied and are still \
         picked"
    );
    let none = DevelopReport {
        developed: vec![],
        failed: vec![gone("DSCF0002.JPG")],
        ..report
    };
    assert_eq!(
        developed_sentence(&none, named),
        "X100VI was disconnected; 1 photograph was not copied and is still picked"
    );
}

fn photos(count: usize) -> Vec<StripPhoto> {
    (0..count)
        .map(|at| StripPhoto {
            kind: None,
            asset_id: AssetId::new(),
            name: format!("IMG_{at:04}.JPG"),
        })
        .collect()
}

fn read(
    folder: &CatalogFolderId,
    path: &[&str],
    photos: Vec<StripPhoto>,
    count: u32,
) -> FolderRead {
    FolderRead {
        folder: folder.clone(),
        path: path.iter().map(|name| (*name).to_owned()).collect(),
        photos,
        count,
        library_sequence: 7,
    }
}

/// `←` and `→` move one photograph and stop at either end; the strip's window moves as little as
/// keeps the active photograph in it, and never past the strip's end. From a photograph not in
/// the folder, `→` goes to its first and `←` to its last.
#[test]
fn filmstrip_steps_and_its_window_follow_the_active_photograph() {
    let mut strip = Filmstrip::new(1, photos(20), 0);
    assert_eq!(strip.step(-1), None);
    assert_eq!(strip.step(1), Some(1));
    strip.reveal(8);
    assert_eq!(strip.first, 0);
    strip.active = Some(9);
    strip.reveal(8);
    assert_eq!(strip.first, 2, "the active cell is the window's last");
    strip.active = Some(1);
    strip.reveal(8);
    assert_eq!(strip.first, 1, "the active cell is the window's first");
    strip.active = Some(19);
    assert_eq!(strip.step(1), None);
    strip.reveal(8);
    assert_eq!(strip.first, 12);
    strip.reveal(30);
    assert_eq!(
        strip.first, 0,
        "a window wider than the strip starts at its first"
    );
    let opened = Filmstrip::new(2, photos(3), 9);
    assert_eq!(opened.active, Some(2), "clamped to the strip");
    strip.active = None;
    assert_eq!(strip.step(1), Some(0));
    assert_eq!(strip.step(-1), Some(19));
    assert_eq!(Filmstrip::new(3, Vec::new(), 0).step(1), None);
}

/// A folder read again replaces the strip's photographs: the open photograph keeps its place when
/// it is still in the folder and no cell is outlined when it left it; the selection is cleared;
/// a folder holding more than the strip says so.
#[test]
fn filmstrip_a_folder_read_again_keeps_the_open_photographs_place() {
    let folder = CatalogFolderId::new();
    let held = photos(5);
    let open = held[3].asset_id.clone();
    let mut strip = Filmstrip::new(1, vec![held[3].clone()], 0);
    strip.reading = true;
    assert_eq!(
        strip.caption().as_deref(),
        Some("Reading the folder\u{2026}")
    );
    strip.adopt(
        read(&folder, &["2026", "Konstanz"], held.clone(), 5),
        Some(&open),
    );
    assert_eq!(strip.folder.as_ref(), Some(&folder));
    assert_eq!(strip.active, Some(3));
    assert!(!strip.reading);
    assert_eq!(strip.caption(), None, "the widget says the place");
    strip.select(0, true, false);
    assert_eq!(strip.selected_count(), 2);
    assert_eq!(strip.caption().as_deref(), Some("2 of 5 selected"));

    // A photograph added before it: it keeps its place by identity.
    let mut more = photos(1);
    more.extend(held.iter().cloned());
    strip.adopt(read(&folder, &["2026", "Konstanz"], more, 6), Some(&open));
    assert_eq!(strip.active, Some(4));
    assert_eq!(strip.selected_count(), 1, "the selection is cleared");

    // The open photograph left the folder: no cell is outlined.
    let left: Vec<StripPhoto> = held
        .iter()
        .filter(|photo| photo.asset_id != open)
        .cloned()
        .collect();
    strip.adopt(read(&folder, &["2026", "Konstanz"], left, 4), Some(&open));
    assert_eq!(strip.active, None);
    assert_eq!(strip.selected_count(), 0);
    assert!(strip.selected_assets().is_empty());

    // A folder holding more than the strip.
    strip.adopt(read(&folder, &["2026"], photos(3), 120_000), None);
    assert_eq!(strip.truncated, Some(120_000));
    assert_eq!(strip.caption().as_deref(), Some("The first 3 of 120,000"));
}

/// The strip's title is the folder's path from the top level, shortened in the middle when deep.
#[test]
fn filmstrip_title_is_the_folders_path() {
    let path =
        |names: &[&str]| -> Vec<String> { names.iter().map(|name| (*name).to_owned()).collect() };
    assert_eq!(path_title(&path(&["2026"])), "2026");
    assert_eq!(
        path_title(&path(&["2026", "Konstanz"])),
        "2026 \u{203a} Konstanz"
    );
    assert_eq!(
        path_title(&path(&["2026", "Konstanz", "12 Sep"])),
        "2026 \u{203a} Konstanz \u{203a} 12 Sep"
    );
    assert_eq!(
        path_title(&path(&["2026", "Trips", "Konstanz", "12 Sep"])),
        "2026 \u{203a} \u{2026} \u{203a} Konstanz \u{203a} 12 Sep"
    );
    assert_eq!(path_title(&[]), "Catalog folder");
}

/// The model: the strip's window of cells with its active photograph and buttons, nothing while
/// collapsed; Develop N busy with the Develop's progress; the render slot's words for a preview.
#[test]
fn filmstrip_model_draws_the_window_of_the_folder() {
    let mut strip = Filmstrip::new(3, Vec::new(), 0);
    strip.adopt(
        read(
            &CatalogFolderId::new(),
            &["2026", "Konstanz"],
            photos(12),
            12,
        ),
        None,
    );
    strip.active = Some(5);
    strip.first = 5;
    let mut state = DevelopState {
        strip: Some(strip.clone()),
        capacity: 4,
        ..DevelopState::default()
    };
    let model = derive(&state, JobProgress::default());
    assert!(model.can_enter);
    let drawn = model.strip.expect("a strip");
    assert_eq!(drawn.first, 5);
    assert_eq!(
        drawn.cells,
        strip.photos[5..9]
            .iter()
            .map(|photo| photo.asset_id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!((drawn.total, drawn.active), (12, Some(5)));
    assert!(drawn.can_previous && drawn.can_next);
    assert_eq!(drawn.title, "2026 \u{203a} Konstanz");
    assert_eq!(
        drawn.caption, None,
        "the widget says the place in the folder"
    );
    assert!(state.strip_shown());
    state.collapsed = true;
    assert!(derive(&state, JobProgress::default()).strip.is_none());
    assert!(!state.strip_shown());

    state.developing = Some(Developing {
        job: Some("job-1".into()),
        total: 18,
    });
    assert_eq!(
        derive(
            &state,
            JobProgress {
                fraction: Some(7.0 / 18.0),
                ..JobProgress::default()
            }
        )
        .busy,
        Some((7, 18))
    );
    assert_eq!(derive(&state, JobProgress::default()).busy, Some((0, 18)));

    let preview = ShownPreview {
        asset: strip.photos[5].asset_id.clone(),
        entry: None,
        name: "IMG_0005.JPG".into(),
        origin: PreviewOrigin::Rendered,
        approximate: true,
        size: (2048, 1365),
        version: 3,
        key: "photo:a:e:large:r1".into(),
    };
    assert_eq!(preview.render_text(), "Cached preview \u{b7} approximate");
    assert_eq!(
        preview.status_text(),
        "Showing IMG_0005.JPG \u{b7} cached preview while the original prepares"
    );
    let camera = ShownPreview {
        origin: PreviewOrigin::Embedded,
        approximate: false,
        ..preview.clone()
    };
    assert_eq!(camera.render_text(), "Camera preview");
    state.preview = Some(preview);
    assert_eq!(
        derive(&state, JobProgress::default()).render.as_deref(),
        Some("Cached preview \u{b7} approximate")
    );
    assert!(!derive(&DevelopState::default(), JobProgress::default()).can_enter);
}

#[test]
fn filmstrip_selection_keeps_the_open_photograph_and_ranges_from_it() {
    let mut strip = Filmstrip::new(1, photos(5), 2);
    assert_eq!(strip.selected_assets(), [strip.photos[2].asset_id.clone()]);
    strip.select(4, true, false);
    assert_eq!(strip.active, Some(2));
    assert!(strip.selected(4));
    strip.select(2, true, false);
    assert!(strip.selected(2));
    strip.select(4, true, false);
    assert!(!strip.selected(4));
    strip.select(0, false, true);
    assert_eq!(
        (0..5)
            .filter(|index| strip.selected(*index))
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );
    strip.select(99, true, false);
    assert_eq!(strip.selected_assets().len(), 3);
    strip.selected.clear();
    assert_eq!(strip.selected_assets().len(), 1);
    let replacement = Filmstrip::new(2, strip.photos, 4);
    assert_eq!(replacement.selected_assets().len(), 1);
}

/// The active photograph is always selected, whether or not it is among the others.
#[test]
fn the_selected_count_includes_the_active_photograph_once() {
    let mut strip = Filmstrip::new(1, photos(6), 2);
    assert_eq!(strip.selected_count(), 1);
    strip.select(4, true, false);
    assert_eq!(strip.selected_count(), 2);
    strip.select(2, false, true);
    assert_eq!(
        strip.selected_count(),
        1,
        "a shift range of the active alone"
    );
    strip.select(5, false, true);
    assert_eq!(
        strip.selected_count(),
        4,
        "the range 2 to 5 holds the active"
    );
    assert_eq!(strip.selected_count(), strip.selected_assets().len());
}

// -- Copying on Develop ---------------------------------------------------------------------------

/// The picks on a card as `pick.plan` answers them when the host has an originals folder: their
/// bytes and the dated folders their copies would fill.
fn copying(count: u32, with_copy: u32, bytes: u64) -> RemovablePicks {
    RemovablePicks {
        bytes,
        copy_to: vec![
            PathBuf::from("/Users/someone/Pictures/Luxforge/2026/2026-09-12"),
            PathBuf::from("/Users/someone/Pictures/Luxforge/Undated"),
        ],
        ..card(count, with_copy)
    }
}

fn device(count: u32, bytes: u64, copy_to: bool) -> RemovablePicks {
    RemovablePicks {
        volume_id: VolumeId::parse("volume-device-x100vi").unwrap(),
        label: "X100VI".into(),
        kind: luxforge_core::catalog_types::RemovableKind::Device,
        count,
        with_copy: 0,
        bytes,
        copy_to: if copy_to {
            vec![PathBuf::from(
                "/Users/someone/Pictures/Luxforge/2026/2026-09-12",
            )]
        } else {
            Vec::new()
        },
    }
}

fn picks_on(removable: Vec<RemovablePicks>) -> Confirmation {
    let count = removable.iter().map(|picks| picks.count).sum();
    confirmation(
        vec![event("Konstanz", count, place("Konstanz"), removable)],
        vec![],
    )
}

/// A card's picks are copied by default: one sentence with the count, the card, the originals
/// folder as a breadcrumb and the plan's bytes, Leave them on the card offered off, and Develop
/// sending `copy_to_originals`; Leave them on the card says today's sentence and sends
/// `confirm_removable` instead.
#[test]
fn develop_copy_confirmation_copies_a_cards_picks_unless_left() {
    let mut confirm = picks_on(vec![copying(18, 0, 1_400_000_000)]);
    let model = confirm_model(&confirm);
    assert_eq!(
        model.notes,
        ["18 photographs will be copied from NIKON Z 8 to Pictures \u{203a} Luxforge (1.4 GB)."]
    );
    assert_eq!(model.leave, Some(false));
    assert_eq!(model.leave_label, "Leave them on the card");
    assert_eq!(model.copies, None);
    assert_eq!(model.footnote, "Nothing on the card changes.");
    let params = develop_params(&confirm, &mutation());
    assert_eq!(params["copy_to_originals"], true);
    assert!(params.get("confirm_removable").is_none() && params.get("use_copies").is_none());

    confirm.leave = true;
    let model = confirm_model(&confirm);
    assert_eq!(
        model.notes,
        ["18 picks are on NIKON Z 8. They are developed from it, and the catalog points at it."]
    );
    assert_eq!(model.leave, Some(true));
    assert_eq!(model.footnote, "The files stay where they are.");
    let params = develop_params(&confirm, &mutation());
    assert_eq!(params["confirm_removable"], true);
    assert!(params.get("copy_to_originals").is_none());

    // One photograph, in the smallest unit.
    assert_eq!(
        confirm_model(&picks_on(vec![copying(1, 0, 24_300_000)])).notes,
        ["1 photograph will be copied from NIKON Z 8 to Pictures \u{203a} Luxforge (24 MB)."]
    );
}

/// With copies in indexed folders used, which they are by default, the sentence counts only the
/// picks that will be copied; the plan's bytes are every pick's, so they are said as the most. With
/// every pick covered, the copies are said and any mismatch is copied; the copies turned off copy
/// them all. `use_copies` and `copy_to_originals` are both sent.
#[test]
fn develop_copy_confirmation_counts_only_the_picks_copied_beside_used_copies() {
    let mut confirm = picks_on(vec![copying(18, 6, 1_400_000_000)]);
    let model = confirm_model(&confirm);
    assert_eq!(model.copies, Some(true), "used by default");
    assert_eq!(
        model.notes,
        [
            "12 photographs will be copied from NIKON Z 8 to Pictures \u{203a} Luxforge (up to 1.4 \
             GB, the size of all 18). The other 6 have copies in indexed folders, used once the \
             fingerprints match."
        ]
    );
    let params = develop_params(&confirm, &mutation());
    assert_eq!(
        (&params["use_copies"], &params["copy_to_originals"]),
        (&json!(true), &json!(true))
    );
    assert!(params.get("confirm_removable").is_none());

    confirm.use_copies = false;
    assert_eq!(
        confirm_model(&confirm).notes,
        ["18 photographs will be copied from NIKON Z 8 to Pictures \u{203a} Luxforge (1.4 GB)."]
    );
    assert!(
        develop_params(&confirm, &mutation())
            .get("use_copies")
            .is_none()
    );

    assert_eq!(
        confirm_model(&picks_on(vec![copying(3, 2, 30_000_000)])).notes,
        [
            "1 photograph will be copied from NIKON Z 8 to Pictures \u{203a} Luxforge (up to 30 MB, \
             the size of all 3). The other 2 have copies in indexed folders, used once the \
             fingerprints match."
        ]
    );
    assert_eq!(
        confirm_model(&picks_on(vec![copying(4, 4, 30_000_000)])).notes,
        [
            "4 picks are on NIKON Z 8. Their copies in indexed folders will be used once the \
             fingerprints match; any that does not match is copied to Pictures \u{203a} Luxforge."
        ]
    );
}

/// With no originals folder on the host the plan names no `copy_to`: today's sentence and request,
/// and no Leave them on the card.
#[test]
fn develop_copy_confirmation_without_an_originals_folder_is_unchanged() {
    let confirm = picks_on(vec![card(3, 0)]);
    let model = confirm_model(&confirm);
    assert_eq!(model.leave, None);
    assert_eq!(
        model.notes,
        ["3 picks are on NIKON Z 8. They are developed from it, and the catalog points at it."]
    );
    let params = develop_params(&confirm, &mutation());
    assert_eq!(params["confirm_removable"], true);
    assert!(params.get("copy_to_originals").is_none());
}

/// A device's picks are said as a card's, and there is no Leave them choice: nor with a card
/// beside it, as one request cannot leave the card's and copy the device's; choosing it changes
/// nothing. With no originals folder the sentence says where to choose one.
#[test]
fn develop_copy_a_device_offers_no_leave_them_choice() {
    let mut confirm = picks_on(vec![device(18, 1_400_000_000, true)]);
    let model = confirm_model(&confirm);
    assert_eq!(
        model.notes,
        ["18 photographs will be copied from X100VI to Pictures \u{203a} Luxforge (1.4 GB)."]
    );
    assert_eq!(model.leave, None);
    assert_eq!(model.footnote, "Nothing on the camera changes.");
    confirm.leave = true;
    let params = develop_params(&confirm, &mutation());
    assert_eq!(params["copy_to_originals"], true);
    assert!(params.get("confirm_removable").is_none());

    let mut mixed = picks_on(vec![copying(3, 0, 30_000_000), device(2, 50_000_000, true)]);
    assert_eq!(confirm_model(&mixed).leave, None);
    assert_eq!(confirm_model(&mixed).notes.len(), 2);
    mixed.leave = true;
    assert_eq!(
        develop_params(&mixed, &mutation())["copy_to_originals"],
        true
    );

    assert_eq!(
        confirm_model(&picks_on(vec![device(2, 0, false)])).notes,
        [
            "2 picks are on X100VI, which Luxforge copies from: choose a folder to copy to in \
             Settings \u{203a} General."
        ]
    );
}

/// Several cards: one sentence each, and Leave them on the cards for all of them.
#[test]
fn develop_copy_several_cards_each_have_a_sentence() {
    let other = RemovablePicks {
        volume_id: VolumeId::parse("volume-fedcba9876").unwrap(),
        label: "X-T5".into(),
        ..copying(2, 0, 50_000_000)
    };
    let model = confirm_model(&picks_on(vec![copying(3, 0, 30_000_000), other]));
    assert_eq!(
        model.notes,
        [
            "3 photographs will be copied from NIKON Z 8 to Pictures \u{203a} Luxforge (30 MB).",
            "2 photographs will be copied from X-T5 to Pictures \u{203a} Luxforge (50 MB).",
        ]
    );
    assert_eq!(model.leave_label, "Leave them on the cards");
}

/// Develop N and the progress it reads say "Copying k of n" only while the job's phase is copying,
/// from the job's own words; otherwise the fraction as before.
#[test]
fn develop_copy_progress_reads_the_jobs_copying_phase() {
    let state = DevelopState {
        developing: Some(Developing {
            job: Some("job-1".into()),
            total: 18,
        }),
        ..DevelopState::default()
    };
    let copying = JobProgress {
        fraction: Some(2.0 / 18.0),
        phase: Some("copying"),
        message: Some("Copying 3 of 18"),
    };
    let model = derive(&state, copying);
    assert_eq!(model.copying, Some((3, 18)));
    let developing = JobProgress {
        phase: Some("developing"),
        message: Some("3 of 18"),
        ..copying
    };
    assert_eq!(derive(&state, developing).copying, None);
    assert_eq!(derive(&state, developing).busy, Some((2, 18)));
    assert_eq!(derive(&DevelopState::default(), copying).copying, None);
}

/// A failed Develop says too little room and an unwritable originals folder in the error's own
/// figures and folder, and any other failure by its message.
#[test]
fn develop_copy_failures_say_the_errors_figures() {
    let home = Path::new("/Users/someone");
    let room = json!({"status": "failed", "error": {"code": "resource-limit",
        "message": "the copies need 1.4 GB",
        "data": {"copy_bytes": 1_400_000_000_u64, "available_bytes": 820_000_000_u64,
                 "folder": "/Users/someone/Pictures/Luxforge"}}});
    assert_eq!(
        failed_sentence(&room, Some(home)),
        "Develop failed: copying needs 1.4 GB and ~/Pictures/Luxforge has 820 MB free \u{b7} \
         nothing was copied"
    );
    let unwritable = json!({"status": "failed", "error": {"code": "read-error",
        "message": "cannot be written", "data": {"folder": "/Volumes/Photos/Originals"}}});
    assert_eq!(
        failed_sentence(&unwritable, Some(home)),
        "Develop failed: cannot write to /Volumes/Photos/Originals \u{b7} nothing was copied; \
         choose another folder in Settings \u{203a} General"
    );
    let other = json!({"status": "failed", "error": {"code": "internal", "message": "boom"}});
    assert_eq!(
        failed_sentence(&other, None),
        "Develop failed: boom \u{b7} what it committed stays in the catalog"
    );
}

#[test]
fn develop_copy_bytes_and_breadcrumbs_read_as_people_read_them() {
    assert_eq!(decimal_bytes(1_449_999_999), "1.4 GB");
    assert_eq!(decimal_bytes(820_400_000), "820 MB");
    assert_eq!(decimal_bytes(12_000), "12 KB");
    assert_eq!(decimal_bytes(5), "5 bytes");
    assert_eq!(
        breadcrumb(Path::new("/Users/someone/Pictures/Luxforge")),
        "Pictures \u{203a} Luxforge"
    );
    assert_eq!(breadcrumb(Path::new("/Originals")), "Originals");
}
