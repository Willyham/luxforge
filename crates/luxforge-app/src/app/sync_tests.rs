//! Owner answers: which the desktop adopts, what a commit reads back, and answers overtaken by a
//! newer selection or revision dropped on arrival.
use super::{
    message::sync::SyncMessage,
    testing::{boot, entry, finish, opened, refresh_for},
    *,
};
use luxforge_core::{AssetId, HistoryRow, HistorySelection, Zoom};
use std::{path::PathBuf, sync::atomic::Ordering};

#[test]
fn initial_open_keeps_its_prequeue_clock_and_normal_generation() {
    let (mut editor, catalog) = boot();
    let started = Instant::now() - std::time::Duration::from_millis(25);
    let _ = editor.open_queued(
        PathBuf::from("missing-startup-photo.jpg"),
        Some(tasks::StartupImport {
            started,
            result: Err("read-error: missing source".into()),
        }),
    );
    assert_eq!(editor.activity.request_started, started);
    assert_eq!(editor.activity.requested, 1);
    assert_eq!(editor.open_generation.load(Ordering::Acquire), 1);
    assert!(editor.activity.pending && editor.busy);
    assert_eq!(editor.activity.importing, Some(1));
    finish(editor, catalog);
}

#[test]
fn a_late_open_result_cannot_replace_the_newer_selected_asset() {
    let (mut editor, catalog, current_asset, _) = opened(Vec::new(), 2);
    let displayed = editor.document.display_entry.clone();
    let preview_generation = editor.presentation.preview_generation;
    let session = editor.session.clone();
    editor.activity.requested = 5;
    editor.open_generation.store(5, Ordering::Release);
    let old_asset = AssetId::new();
    let old_entry = entry(&old_asset, 0, None);
    let stale = refresh_for(
        &old_asset,
        &old_entry,
        vec![old_entry.clone()],
        &[&old_entry],
        false,
    );
    let _ = editor.update(Message::Sync(SyncMessage::ImportRefreshed(
        4,
        Ok(Box::new(stale)),
    )));
    assert_eq!(
        editor.document.state.as_ref().unwrap().asset.id,
        current_asset
    );
    assert_eq!(editor.document.display_entry, displayed);
    assert_eq!(editor.presentation.preview_generation, preview_generation);
    assert_eq!(editor.session, session);
    finish(editor, catalog);
}

#[test]
fn a_late_recipe_read_cannot_replace_a_newer_entry_or_photograph() {
    for another_photo in [false, true] {
        let (mut editor, catalog, asset, previous) = opened(Vec::new(), 2);
        let late = tasks::RecipeRead {
            recipe: editor.document.recipe.clone().unwrap(),
            masks: editor.document.masks.clone().unwrap(),
        };
        let next_asset = if another_photo { AssetId::new() } else { asset };
        let next = entry(&next_asset, 3, None);
        let refresh = refresh_for(&next_asset, &next, vec![next.clone()], &[&next], false);
        let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(refresh)))));
        let fields = editor.controls.fields.clone();
        let _ = editor.update(Message::Sync(SyncMessage::RecipeDescribed(
            previous,
            Ok(Box::new(late)),
        )));
        assert_eq!(editor.document.recipe.as_ref().unwrap().entry_id, next.id);
        assert_eq!(editor.document.masks.as_ref().unwrap().entry_id, next.id);
        assert_eq!(
            editor.document.current_recipe.as_ref().unwrap().entry_id,
            next.id
        );
        assert_eq!(editor.controls.fields, fields);
        finish(editor, catalog);
    }
}

#[test]
fn a_late_recipe_failure_cannot_mark_the_displayed_entry_unavailable() {
    let (mut editor, catalog, asset, previous) = opened(Vec::new(), 2);
    let next = entry(&asset, 3, None);
    let refresh = refresh_for(&asset, &next, vec![next.clone()], &[&next], false);
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(refresh)))));
    let status = editor.status.text.clone();
    let _ = editor.update(Message::Sync(SyncMessage::RecipeDescribed(
        previous,
        Err("late read failed".into()),
    )));
    assert!(!editor.document.recipe_failed);
    assert_eq!(editor.status.text, status);
    finish(editor, catalog);
}

#[test]
fn opening_a_file_requires_the_open_draft_to_be_finished() {
    use super::testing::{hold_slider, open_crop};
    use super::{gesture::Starting, message::crop::CropMessage};

    for slider in [false, true] {
        let (mut editor, catalog, asset, previous) = opened(Vec::new(), 2);
        if slider {
            hold_slider(&mut editor, "set-basic", "exposure");
        } else {
            let _ = editor.update(Message::Crop(CropMessage::Start));
            open_crop(&mut editor);
        }
        let draft = editor.core_gesture().unwrap().draft.draft_id.clone();
        let refusal = editor.gesture_refusal(Starting::Photograph).unwrap();
        let generation = editor.activity.requested;
        let _ = editor.update(Message::Sync(SyncMessage::Open));
        assert!(!editor.view_state.picker_open);
        assert!(!editor.workspace.title.can_open);
        assert_eq!(editor.status.text, refusal);
        let _ = editor.update(Message::Sync(SyncMessage::Picked(Some(PathBuf::from(
            "next-photo.jpg",
        )))));
        assert_eq!(editor.status.text, refusal);
        assert_eq!(editor.activity.requested, generation);
        assert_eq!(editor.document.state.as_ref().unwrap().asset.id, asset);
        assert_eq!(editor.displayed_entry(), Some(previous));
        assert_eq!(editor.core_gesture().unwrap().draft.draft_id, draft);
        finish(editor, catalog);
    }
}

#[test]
fn a_frame_of_the_photograph_on_screen_does_not_end_an_open_still_in_flight() {
    let (mut editor, catalog, _, _) = opened(Vec::new(), 2);
    let _ = editor.open(PathBuf::from("invalid.jpg"));
    let generation = editor.activity.requested;
    assert!(editor.activity.pending && editor.busy);
    // Before the import answers, a refit of the canvas the open resized reuses the pixels of the
    // photograph still on screen.
    let state = editor.document.state.as_ref().expect("an open asset");
    editor.presentation.reused = Some(luxforge_core::analysis::AnalysisIdentity {
        asset_id: state.asset.id.clone(),
        source_fingerprint: state.asset.fingerprint.clone(),
        entry_id: state.current_entry.id.clone(),
        snapshot_id: state.current_entry.snapshot.id.clone(),
        recipe_hash: "hash".into(),
        draft: None,
        width: 4,
        height: 4,
        domain: luxforge_core::analysis::AnalysisDomain,
    });
    editor.settle_reused_pixels();
    assert!(
        editor.activity.pending,
        "the open ended on another photograph's frame"
    );
    assert_eq!(editor.activity.phase, "loading");
    // The import's refusal is then the open's outcome.
    let _ = editor.update(Message::Sync(SyncMessage::ImportRefreshed(
        generation,
        Err("invalid-input: not an image".into()),
    )));
    assert!(!editor.activity.pending && !editor.busy);
    assert_eq!(editor.activity.phase, "error");
    assert_eq!(editor.activity.error_code.as_deref(), Some("invalid-input"));
    finish(editor, catalog);
}

#[test]
fn stale_session_responses_are_not_adopted() {
    let (mut editor, catalog) = boot();
    let mut newer = ClientSession {
        revision: 5,
        ..ClientSession::default()
    };
    newer
        .preview
        .view
        .set_zoom(Zoom::Percent { value: 200.0 })
        .unwrap();
    let older = ClientSession {
        revision: 3,
        ..ClientSession::default()
    };
    let _ = editor.update(Message::View(ViewMessage::SessionUpdated(
        Ok(newer.clone()),
    )));
    let _ = editor.update(Message::View(ViewMessage::PanSynced(Ok(older))));
    assert_eq!(editor.session, newer);
    let mut same = newer.clone();
    same.preview.view.pan_to(4.0, 5.0).unwrap();
    let _ = editor.update(Message::View(ViewMessage::SessionUpdated(Ok(same.clone()))));
    assert_eq!(
        editor.session, same,
        "an equal revision may replace the copy"
    );
    finish(editor, catalog);
}

#[test]
fn refresh_replaces_or_merges_history_and_marks_abandoned_branches() {
    let (mut editor, catalog) = boot();
    let asset = AssetId::new();
    let original = entry(&asset, 0, None);
    let a = entry(&asset, 1, Some(&original.id));
    let b = entry(&asset, 2, Some(&a.id));
    let c = entry(&asset, 3, Some(&a.id));
    editor.busy = true;
    let full = refresh_for(
        &asset,
        &c,
        vec![c.clone(), b.clone(), a.clone(), original.clone()],
        &[&c, &a, &original],
        false,
    );
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(full)))));
    assert!(!editor.busy);
    assert_eq!(
        editor.sync.sequence, 0,
        "only a poll moves the event cursor"
    );
    assert_eq!(editor.document.history.entries.len(), 4);
    assert_eq!(editor.document.display_entry, Some(c.id.clone()));
    fn branch(editor: &Editor, id: &luxforge_core::EntryId) -> Option<bool> {
        editor
            .workspace
            .panel
            .history
            .iter()
            .find(|row| &row.entry_id == id)
            .map(|row| row.branch)
    }
    assert_eq!(branch(&editor, &c.id), Some(false));
    assert_eq!(branch(&editor, &original.id), Some(false));
    assert_eq!(
        branch(&editor, &b.id),
        Some(true),
        "b was undone and is a branch"
    );
    let d = entry(&asset, 4, Some(&c.id));
    let merged = refresh_for(&asset, &d, Vec::new(), &[&d, &c], true);
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(merged)))));
    assert_eq!(editor.document.history.entries.len(), 5);
    assert_eq!(editor.document.history.entries[0].id, d.id);
    assert_eq!(branch(&editor, &d.id), Some(false));
    assert_eq!(
        branch(&editor, &b.id),
        Some(false),
        "below a truncated lineage nothing is marked as a branch"
    );
    finish(editor, catalog);
}

/// This desktop's own commit reads no page, lineage or versions: its entry's row merges into
/// the loaded page, the entry joins the loaded lineage beside the one it continues, the floor
/// below a truncated walk stays, and the versions stay as they were.
#[test]
fn a_commit_merges_its_row_and_lineage_without_reading_them() {
    let (mut editor, catalog) = boot();
    let asset = AssetId::new();
    let original = entry(&asset, 0, None);
    let a = entry(&asset, 1, Some(&original.id));
    let b = entry(&asset, 2, Some(&a.id));
    let c = entry(&asset, 3, Some(&a.id));
    let mut opened = refresh_for(
        &asset,
        &c,
        vec![c.clone(), b.clone(), a.clone(), original.clone()],
        &[&c, &a],
        true,
    );
    let version = luxforge_core::Version {
        asset_id: asset.clone(),
        name: "Keep".into(),
        entry_id: a.id.clone(),
        entry_sequence: 1,
        actor: "test".into(),
        created_ms: 0,
    };
    opened.versions = Some(vec![version.clone()]);
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(opened)))));
    let floor = editor.document.lineage_floor;
    assert_eq!(floor, Some(1));

    let d = entry(&asset, 4, Some(&c.id));
    let mut committed = refresh_for(&asset, &d, Vec::new(), &[], false);
    committed.lineage = None;
    committed.versions = None;
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(
        committed,
    )))));
    assert_eq!(editor.document.history.entries[0], HistoryRow::from(&d));
    assert_eq!(editor.document.history.entries.len(), 5);
    assert!(editor.document.lineage.contains(&d.id) && editor.document.lineage.contains(&c.id));
    assert!(!editor.document.lineage.contains(&b.id));
    assert_eq!(editor.document.lineage_floor, floor);
    assert_eq!(editor.document.versions, [version]);
    let branch = |id: &luxforge_core::EntryId| {
        editor
            .workspace
            .panel
            .history
            .iter()
            .find(|row| &row.entry_id == id)
            .map(|row| row.branch)
    };
    assert_eq!(branch(&d.id), Some(false));
    assert_eq!(branch(&b.id), Some(true), "b is still an abandoned branch");
    finish(editor, catalog);
}

/// With no currency request, an answer overtaken by what the desktop already holds is dropped
/// when it arrives: a refresh read before a newer selection or a newer revision of the asset,
/// and a selection's frame planned before a newer selection or showing a current entry that is
/// not the one held. Nothing of it is adopted and nothing is rendered; a poll whose state read
/// was overtaken leaves the event sequence where it was, so the next poll reads it again.
#[test]
fn answers_overtaken_by_a_newer_selection_or_revision_are_dropped() {
    let (mut editor, catalog, asset, _) = opened(Vec::new(), 4);
    let current = editor
        .document
        .state
        .as_ref()
        .unwrap()
        .current_entry
        .clone();
    let older = entry(&asset, 2, None);
    let mut selected = editor.session.clone();
    selected
        .preview
        .select(&asset, HistorySelection::Entry(older.id.clone()))
        .unwrap();
    selected.revision += 1;
    let _ = editor.update(Message::Preview(PreviewMessage::Loaded(Ok(Box::new(
        tasks::PreviewPayload {
            job: refresh_for(&asset, &older, Vec::new(), &[&older], false).job,
            session: selected.clone(),
        },
    )))));
    assert_eq!(editor.document.display_entry, Some(older.id.clone()));
    let held = (
        editor.document.display_entry.clone(),
        editor.presentation.preview_generation,
        editor.session.clone(),
        editor.sync.sequence,
    );
    let unchanged = |editor: &Editor, case: &str| {
        assert_eq!(
            (
                editor.document.display_entry.clone(),
                editor.presentation.preview_generation,
                editor.session.clone(),
                editor.sync.sequence,
            ),
            held,
            "{case}"
        );
        assert_eq!(
            editor.document.state.as_ref().unwrap().current_entry.id,
            current.id,
            "{case}"
        );
    };

    // A commit's refresh that read the session before the selection.
    let next = entry(&asset, 5, Some(&current.id));
    let before_selection = refresh_for(&asset, &next, Vec::new(), &[&next], false);
    editor.busy = true;
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(
        before_selection.clone(),
    )))));
    unchanged(&editor, "a refresh behind the selection");
    assert!(editor.busy, "the answer that overtook it ends the request");
    let mut polled = tasks::SyncResult::changed(before_selection);
    polled.sequence = 20;
    let _ = editor.update(Message::Sync(SyncMessage::Synced(Ok(polled))));
    unchanged(&editor, "a poll behind the selection");

    // A refresh of an older revision than the one held.
    let mut stale = refresh_for(&asset, &older, Vec::new(), &[&older], false);
    stale.state.revision = 3;
    stale.session = selected.clone();
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(stale)))));
    unchanged(&editor, "a refresh of an older revision");

    // A selection's frame planned before the newer selection.
    let mut earlier = editor.session.clone();
    earlier.preview.generation -= 1;
    earlier.preview.selections.clear();
    let _ = editor.update(Message::Preview(PreviewMessage::Loaded(Ok(Box::new(
        tasks::PreviewPayload {
            job: refresh_for(&asset, &current, Vec::new(), &[&current], false).job,
            session: earlier,
        },
    )))));
    unchanged(&editor, "a frame behind the selection");

    // Return to current whose frame shows a current entry this desktop does not hold.
    let mut returned = editor.session.clone();
    returned.preview.return_current();
    returned.revision += 1;
    let _ = editor.update(Message::Preview(PreviewMessage::Loaded(Ok(Box::new(
        tasks::PreviewPayload {
            job: refresh_for(&asset, &next, Vec::new(), &[&next], false).job,
            session: returned.clone(),
        },
    )))));
    unchanged(&editor, "a current frame of another entry");

    // The same return with the entry held is shown.
    let _ = editor.update(Message::Preview(PreviewMessage::Loaded(Ok(Box::new(
        tasks::PreviewPayload {
            job: refresh_for(&asset, &current, Vec::new(), &[&current], false).job,
            session: returned,
        },
    )))));
    assert_eq!(editor.document.display_entry, Some(current.id.clone()));
    finish(editor, catalog);
}

/// A poll that read nothing, as the tests hand it back.
fn nothing_new() -> tasks::SyncResult {
    tasks::SyncResult {
        sequence: 0,
        refresh: None,
        presets: None,
        capabilities: false,
        flags: false,
        preferences: false,
        themes: false,
        library: None,
        usage: false,
        updates: false,
        sessions: false,
        module_layout: false,
        index_watch: false,
        own: Vec::new(),
        moved: Default::default(),
    }
}

/// Nothing polls the event log on a timer. The owner's wake asks for one poll, which starts once
/// nothing is in flight: a request of the desktop's own is answered first, so the poll can skip
/// the event that request left, and a wake that lands during a poll is read right after it.
#[test]
fn the_event_sync_polls_only_when_woken_and_never_across_a_request_in_flight() {
    let (mut editor, catalog, _, _) = opened(Vec::new(), 2);
    assert!(!editor.sync.poll.in_flight() && editor.sync.poll.pending().is_none());
    let _ = editor.update(Message::Preview(PreviewMessage::Poll));
    assert!(
        !editor.sync.poll.in_flight(),
        "a message that is no wake starts no poll"
    );

    editor.busy = true;
    let _ = editor.update(Message::Sync(SyncMessage::Changed));
    assert!(
        !editor.sync.poll.in_flight() && editor.sync.poll.pending().is_some(),
        "a wake waits for the request in flight"
    );
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Err(
        "conflict: stale revision".into(),
    ))));
    assert!(
        editor.sync.poll.in_flight() && editor.sync.poll.pending().is_none(),
        "the poll starts as the request is answered"
    );

    let _ = editor.update(Message::Sync(SyncMessage::Changed));
    assert!(
        editor.sync.poll.in_flight() && editor.sync.poll.pending().is_some(),
        "one poll at a time"
    );
    let _ = editor.update(Message::Sync(SyncMessage::Synced(Ok(nothing_new()))));
    assert!(
        editor.sync.poll.in_flight() && editor.sync.poll.pending().is_none(),
        "the wake that landed during the poll is read right after it"
    );
    let _ = editor.update(Message::Sync(SyncMessage::Synced(Ok(nothing_new()))));
    assert!(
        !editor.sync.poll.in_flight() && editor.sync.poll.pending().is_none(),
        "and then nothing runs"
    );
    finish(editor, catalog);
}
