//! The Presets section against a real owner and catalog: the requests its messages build are the
//! ones an independent JSON client sends, and the library it shows is the one the owner holds after
//! each of this desktop's calls and after another client's. Tasks are run here as the plain
//! functions they wrap, so the answers reach the editor as the same messages the runtime delivers.
use super::{
    Boot, Editor,
    message::{
        Message, action::ActionMessage, control::ControlMessage, draft::DraftMessage,
        palette::PaletteMessage, preset::PresetMessage, sync::SyncMessage, view::ViewMessage,
    },
    tasks::{self, call},
};
use crate::state::MenuTarget;
use crate::state::palette::PaletteAction;
use crate::{
    Config,
    app::testing::{descriptors, import_and_adopt},
    state::presets::{PresetRow, PresetsModel},
};
use luxforge_core::{AssetId, ClientId, MAX_PRESET_BYTES, OwnerHandle};
use luxforge_testbase::paths::temp_catalog;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(1);

fn fixture(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "luxforge-presets-{}-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// An editor with every built-in discovered, one real photograph open and the library listed, plus
/// a second client of the same owner standing in for an agent.
struct Library {
    editor: Editor,
    catalog: PathBuf,
    asset: AssetId,
    agent: ClientId,
}

impl Library {
    fn opened() -> Self {
        Self::at(temp_catalog("desktop-presets"))
    }

    fn at(catalog: PathBuf) -> Self {
        let (owner, join) = OwnerHandle::start(&catalog).unwrap();
        let agent = owner.register();
        let asset = import_and_adopt(&owner, agent, &fixture("fixtures/s0/orientation-1.jpg"));
        let (mut editor, _) = Editor::new(Boot {
            owner: owner.clone(),
            join,
            live_server: None,
            config: Config::default(),
            client: None,
            initial_import: None,
            window: (1440.0, 900.0),
        });
        let _ = editor.update(Message::Sync(SyncMessage::ModulesLoaded(Ok(descriptors()))));
        // The section starts collapsed and builds its rows only while open: a person opens it.
        let _ = editor.update(Message::Control(ControlMessage::ToggleSection(
            "luxforge.presets".into(),
        )));
        let mut library = Self {
            editor,
            catalog,
            asset,
            agent,
        };
        library.refresh();
        let listed = tasks::list_presets(&owner, library.editor.client);
        let _ = library
            .editor
            .update(Message::Preset(PresetMessage::Listed(listed)));
        assert_eq!(
            library
                .editor
                .gesture_refusal(crate::app::gesture::Starting::Action),
            None,
            "{}",
            library.editor.status.text
        );
        library
    }

    fn owner(&self) -> OwnerHandle {
        self.editor.owner.clone()
    }

    /// The photograph on screen and the revision the editor holds of it, as the event sync polls.
    fn held(&self) -> (AssetId, u64) {
        let revision = self
            .editor
            .document
            .state
            .as_ref()
            .expect("a photo")
            .revision;
        (self.asset.clone(), revision)
    }

    /// Read the asset back into the editor, as a command's completion does.
    fn refresh(&mut self) {
        let refreshed = tasks::refresh(
            &self.owner(),
            self.editor.client,
            self.asset.clone(),
            tasks::Scope::Open,
            None,
        )
        .unwrap();
        let _ = self
            .editor
            .update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(
                refreshed,
            )))));
    }

    /// Import one fixture through the section's own import path, answered by the task's function.
    fn import(&mut self, path: &str) -> Result<tasks::PresetChange, String> {
        let path = fixture(path);
        let _ = self
            .editor
            .update(Message::Preset(PresetMessage::ImportPicked(Some(
                path.clone(),
            ))));
        assert!(
            self.editor.presets.library.pending,
            "the import task was started"
        );
        let result = tasks::preset_import_now(&self.owner(), self.editor.client, &path);
        let _ = self.editor.update(Message::Preset(PresetMessage::Imported(
            result.clone().map(Box::new),
        )));
        result
    }

    fn presets(&self) -> &PresetsModel {
        self.editor
            .workspace
            .tools
            .all()
            .find_map(|section| section.presets())
            .expect("the presets section")
    }

    fn row(&self, name: &str) -> PresetRow {
        self.presets()
            .rows()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("no row {name}"))
            .clone()
    }

    fn names(&self) -> Vec<(String, String)> {
        self.presets()
            .rows()
            .map(|row| (row.name.clone(), row.group.clone()))
            .collect()
    }

    fn finish(mut self) {
        self.editor.owner.stop();
        self.editor.owner_join.take().unwrap().join().unwrap();
        let catalog = self.catalog.clone();
        drop(self);
        std::fs::remove_file(catalog).unwrap();
    }
}

/// The request without its fresh request id, which is new on every build.
fn without_request_id(mut request: Value) -> Value {
    request["params"]["mutation"]
        .as_object_mut()
        .expect("a mutation envelope")
        .remove("request_id");
    request
}

fn finish_preset_draft(library: &mut Library) {
    let open = library.editor.core_gesture().unwrap().clone();
    let result = tasks::draft_commit_now(
        &library.owner(),
        library.editor.client,
        &open.draft.draft_id,
        library.asset.clone(),
        tasks::mutation(open.draft.base_revision),
        library.editor.drawn(),
    )
    .unwrap();
    let _ = library.editor.update(Message::Draft(
        super::message::draft::DraftMessage::Committed {
            gesture: open.draft.gesture,
            draft: open.draft.draft_id,
            result: Ok(result.map(Box::new)),
        },
    ));
}

#[test]
fn preset_hover_leave_escape_and_other_edits_write_no_preset_history() {
    let mut library = Library::opened();
    library
        .import("fixtures/presets/soft-film.lfpreset")
        .unwrap();
    let id = library.row("Soft film").id;
    let before = library.held();
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Amount(50.0)));
    for end in [
        Message::Preset(PresetMessage::Leave(id.clone())),
        Message::Draft(super::message::draft::DraftMessage::Cancel),
        Message::Control(ControlMessage::ToggleSection("luxforge.basic".into())),
    ] {
        let _ = library
            .editor
            .update(Message::Preset(PresetMessage::Hover(id.clone())));
        assert!(library.editor.preset_drafting());
        assert_eq!(
            library.editor.core_gesture().unwrap().draft.sent().unwrap()["amount"],
            json!(50.0)
        );
        assert!(
            library.row("Soft film").enabled,
            "hover keeps its row clickable"
        );
        let _ = library.editor.update(end);
        assert!(!library.editor.preset_drafting());
        assert!(library.editor.presets.library.interaction.hovered.is_none());
        assert_eq!(
            library.editor.presets.library.interaction.amount, 50.0,
            "hover leaves the chosen Amount alone"
        );
        assert_eq!(library.held(), before);
        let (state, _) = call(
            &library.owner(),
            library.agent,
            "asset.state",
            json!({"asset_id":library.asset}),
        )
        .unwrap();
        assert_eq!(state["revision"], json!(before.1));
    }
    library.finish();
}

/// The first hover of a profile after a restart reads its table off the interface thread, and is
/// previewed when the read answers.
#[test]
fn preset_hover_waits_for_a_profiles_table_and_then_previews() {
    let catalog = temp_catalog("desktop-presets");
    let cube = scratch("Negative.cube");
    std::fs::write(
        &cube,
        "LUT_3D_SIZE 2\n1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n",
    )
    .unwrap();
    let (owner, join) = OwnerHandle::start(&catalog).unwrap();
    call(
        &owner,
        owner.register(),
        "preset.import-lut",
        json!({"path": cube, "name": "Negative", "mutation": {"request_id": "lut", "actor": "test"}}),
    )
    .unwrap();
    owner.stop();
    join.join().unwrap();
    std::fs::remove_file(cube).unwrap();

    let mut library = Library::at(catalog);
    let id = library.row("Negative").id;
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Hover(id)));
    assert_eq!(library.editor.reads_waiting.sets.len(), 1);
    let answer = library.editor.reads_waiting.sets.remove(0).run();
    let Message::Draft(DraftMessage::Set { result, .. }) = &answer else {
        panic!("{answer:?}")
    };
    assert!(
        result.as_ref().is_ok_and(|answer| answer.1.is_some()),
        "the set answers with its preview"
    );
    let _ = library.editor.update(answer);
    let draft = &library.editor.core_gesture().unwrap().draft;
    assert!(draft.sent().is_some());
    library.finish();
}

#[test]
fn preset_hover_click_and_amount_reapply_use_one_draft_and_library_values() {
    let mut library = Library::opened();
    library
        .import("fixtures/presets/soft-film.lfpreset")
        .unwrap();
    let row = library.row("Soft film");
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Hover(row.id.clone())));
    let draft_id = library
        .editor
        .core_gesture()
        .unwrap()
        .draft
        .draft_id
        .clone();
    let _ = library.editor.update(Message::Action(ActionMessage::Run {
        action: "apply-settings".into(),
        preset: row.apply.unwrap(),
    }));
    assert_eq!(
        library.editor.core_gesture().unwrap().draft.draft_id,
        draft_id,
        "click commits its hover"
    );
    finish_preset_draft(&mut library);
    assert!(library.row("Soft film").selected);
    assert!(library.presets().amount_enabled);
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::AmountEdit));
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::AmountText("201".into())));
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::AmountSubmit));
    assert!(library.presets().amount_invalid.is_some());
    assert!(!library.editor.preset_drafting());
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::AmountCancel));
    assert_eq!(
        library.presets().amount_edit,
        crate::state::tools::ValueEdit::None
    );
    assert!(library.presets().amount_invalid.is_none());
    let original_settings = library
        .editor
        .presets
        .library
        .find(&row.id)
        .unwrap()
        .settings
        .clone();
    for amount in [50.0, 150.0, 100.0] {
        let _ = library
            .editor
            .update(Message::Preset(PresetMessage::Amount(amount)));
        let sent = library.editor.core_gesture().unwrap().draft.sent().unwrap();
        assert_eq!(
            sent["settings"],
            Value::Object(original_settings.clone()),
            "amount never compounds the previous result"
        );
        assert_eq!(sent["amount"], json!(amount));
        let _ = library
            .editor
            .update(Message::Preset(PresetMessage::AmountReleased));
        finish_preset_draft(&mut library);
        assert_eq!(library.presets().amount, amount);
        let _ = library
            .editor
            .update(Message::Palette(PaletteMessage::Open));
        let palette = library
            .editor
            .workspace
            .palette
            .entries
            .iter()
            .find(|entry| entry.label == "Apply preset: Soft film")
            .unwrap();
        assert_eq!(
            palette.action,
            PaletteAction::Run {
                action: "apply-settings".into(),
                preset: library.row("Soft film").apply.unwrap()
            }
        );
        let _ = library
            .editor
            .update(Message::Palette(PaletteMessage::Close));
    }
    // A double-click reset can arrive before the first click's asynchronous commit answers.
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Amount(50.0)));
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::AmountReleased));
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::AmountReset));
    finish_preset_draft(&mut library);
    assert_eq!(
        library.editor.core_gesture().unwrap().draft.sent().unwrap()["amount"],
        json!(100.0)
    );
    finish_preset_draft(&mut library);
    assert_eq!(library.presets().amount, 100.0);

    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Amount(75.0)));
    let _ = library
        .editor
        .update(Message::Draft(super::message::draft::DraftMessage::Cancel));
    assert_eq!(
        library.presets().amount,
        100.0,
        "Escape restores the committed amount"
    );
    library.finish();
}

#[test]
fn preset_hover_old_leave_does_not_cancel_a_newer_row() {
    let mut library = Library::opened();
    library
        .import("fixtures/presets/soft-film.lfpreset")
        .unwrap();
    library.import("fixtures/presets/develop.xmp").unwrap();
    let first = library.row("Soft film").id;
    let second = library.row("Soft Film").id;
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Hover(first.clone())));
    let draft = library
        .editor
        .core_gesture()
        .unwrap()
        .draft
        .draft_id
        .clone();
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Hover(second.clone())));
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Leave(first)));
    assert_eq!(library.editor.core_gesture().unwrap().draft.draft_id, draft);
    assert_eq!(
        library.editor.presets.library.interaction.hovered,
        Some(second.clone())
    );
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Leave(second)));
    assert!(!library.editor.preset_drafting());
    library.finish();
}

#[test]
fn a_rows_click_sends_exactly_the_apply_request_and_commits_one_entry() {
    let mut library = Library::opened();
    library
        .import("fixtures/presets/soft-film.lfpreset")
        .unwrap();
    let row = library.row("Soft film");
    assert!(row.enabled);
    let action = library.presets().action.clone();
    let fields = row.apply.clone().expect("the row applies");
    let settings = library
        .editor
        .presets
        .library
        .find(&row.id)
        .expect("the listed preset")
        .settings
        .clone();
    let revision = library.editor.document.state.as_ref().unwrap().revision;
    let request = library
        .editor
        .request_for_preset(&action, None, Some(&fields))
        .expect("a request");
    assert_eq!(
        without_request_id(request.clone()),
        json!({
            "method": "edit.apply-settings",
            "params": {
                "asset_id": library.asset,
                "mutation": {"expected_revision": revision, "actor": "desktop"},
                "settings": settings,
                "origin": {"kind": "preset", "name": "Soft film", "preset_id": row.id},
            }
        }),
        "the settings and their origin, the name and the library identity, and nothing else"
    );
    // The palette entry runs the very message the row's click sends.
    let _ = library
        .editor
        .update(Message::Palette(PaletteMessage::Open));
    let entry = library
        .editor
        .workspace
        .palette
        .entries
        .iter()
        .find(|entry| entry.label == "Apply preset: Soft film")
        .cloned()
        .expect("a palette entry");
    let _ = library
        .editor
        .update(Message::Palette(PaletteMessage::Close));
    assert_eq!(
        entry.action,
        PaletteAction::Run {
            action: action.clone(),
            preset: fields.clone(),
        }
    );
    // The click takes the ordinary action path: one command, with its refresh and preview.
    let _ = library.editor.update(Message::Action(ActionMessage::Run {
        action,
        preset: fields,
    }));
    assert!(library.editor.busy, "the command was sent");
    assert_eq!(crate::app::sync::last_command(), "edit.apply-settings");
    // The same request, sent as the task sends it, commits one entry labelled by the preset.
    let (outcome, _) = call(
        &library.owner(),
        library.editor.client,
        "edit.apply-settings",
        request["params"].clone(),
    )
    .unwrap();
    assert_eq!(outcome["outcome"], json!("applied"));
    let (state, _) = call(
        &library.owner(),
        library.agent,
        "asset.state",
        json!({"asset_id": library.asset}),
    )
    .unwrap();
    assert_eq!(state["revision"], json!(revision + 1));
    assert_eq!(state["current_entry"]["label"], json!("Preset: Soft film"));
    library.finish();
}

/// A preset may hold settings for another kind of photo. The owner skips them and lists them in
/// its answer, and the status bar says so beside what happened: applied with one setting left out,
/// or, when nothing applies, that nothing was applied.
#[test]
fn a_preset_that_skips_settings_says_so_in_the_status_bar() {
    let mut library = Library::opened();
    let action = library.presets().action.clone();
    fn apply(library: &mut Library, action: &str, settings: Value, name: &str) {
        let fields = json!({"settings": settings, "origin": {"kind": "preset", "name": name}})
            .as_object()
            .cloned()
            .expect("an object");
        let request = library
            .editor
            .request_for_preset(action, None, Some(&fields))
            .expect("a request");
        let refresh = tasks::command_now(
            &library.owner(),
            library.editor.client,
            library.asset.clone(),
            request["method"].as_str().expect("a method"),
            request["params"].clone(),
            None,
        )
        .expect("the preset is answered");
        let _ = library
            .editor
            .update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(refresh)))));
    }
    // The RAW development's white balance is skipped on this JPEG; Basic's exposure applies.
    apply(
        &mut library,
        &action,
        json!({"set-raw": {"white-balance": "as-shot"}, "set-basic": {"exposure": 0.5}}),
        "Both kinds",
    );
    assert_eq!(
        library.editor.status.skipped.as_deref(),
        Some("1 setting does not apply to a JPEG photo")
    );
    assert!(matches!(
        library.editor.status.happened,
        Some(crate::state::status::Happened::Applied { .. })
    ));
    // Nothing applies: no entry, and the status says so rather than repeating the last one.
    apply(
        &mut library,
        &action,
        json!({"set-raw": {"temperature": 5000.0, "tint": 5.0}}),
        "RAW only",
    );
    assert_eq!(
        library.editor.status.happened,
        Some(crate::state::status::Happened::NothingApplied)
    );
    assert_eq!(
        library.editor.status.skipped.as_deref(),
        Some("1 setting does not apply to a JPEG photo")
    );
    // Any other change reads back no skip.
    library.refresh();
    assert_eq!(library.editor.status.skipped, None);
    library.finish();
}

#[test]
fn create_captures_exactly_the_checked_groups_of_the_displayed_entry() {
    let mut library = Library::opened();
    // An entry with a Basic layer to capture from.
    let revision = library.editor.document.state.as_ref().unwrap().revision;
    call(
        &library.owner(),
        library.agent,
        "edit.set-basic",
        json!({"asset_id": library.asset, "exposure": 0.5, "contrast": 20, "temperature": 30,
            "mutation": {"expected_revision": revision, "request_id": "agent-1", "actor": "agent"}}),
    )
    .unwrap();
    library.refresh();
    let entry = library.editor.displayed_entry().expect("a displayed entry");
    let ids: Vec<String> = library
        .presets()
        .form
        .checks
        .iter()
        .map(|check| check.id.clone())
        .collect();
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::ToggleForm));
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Name("Tone only".into())));
    for id in ids {
        let checked = id == "luxforge.basic/tone";
        let _ = library
            .editor
            .update(Message::Preset(PresetMessage::Check { id, checked }));
    }
    assert!(library.presets().form.open && library.presets().form.can_create);
    let (capture, create) = library.editor.preset_create_requests().unwrap();
    assert_eq!(
        capture,
        json!({
            "asset_id": library.asset,
            "entry_id": entry,
            "groups": ["luxforge.basic/tone"],
        }),
        "the Tone group, of the entry on screen"
    );
    assert_eq!(
        create["mutation"]["actor"],
        json!("desktop"),
        "the create carries a fresh request envelope"
    );
    assert!(create["mutation"]["request_id"].is_string());
    assert!(create["mutation"].get("expected_revision").is_none());
    let mut named = create.clone();
    named.as_object_mut().unwrap().remove("mutation");
    assert_eq!(named, json!({"name": "Tone only", "group": "User presets"}));
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Create));
    assert!(library.editor.presets.library.pending);
    let created = tasks::preset_create_now(
        &library.owner(),
        library.editor.client,
        capture.clone(),
        create.clone(),
    );
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Created(
            created.map(Box::new),
        )));
    assert!(!library.editor.presets.library.pending);
    assert_eq!(
        library.editor.status.text,
        "Saved preset \u{201c}Tone only\u{201d} in User presets"
    );
    assert!(
        !library.presets().form.open,
        "a created preset closes the form"
    );
    assert_eq!(
        library.names(),
        [("Tone only".to_owned(), "User presets".to_owned())]
    );
    let stored = library
        .editor
        .presets
        .library
        .find(&library.row("Tone only").id)
        .unwrap()
        .settings
        .clone();
    let basic = stored["set-basic"].as_object().expect("the Basic fields");
    assert_eq!(basic.len(), 6, "the six Tone fields and not temperature");
    assert_eq!(basic["exposure"].as_f64(), Some(0.5));
    assert_eq!(basic["contrast"].as_f64(), Some(20.0));
    assert_eq!(basic["shadows"].as_f64(), Some(0.0));
    // A second preset of the same name in the same group is the core's conflict, shown as it is.
    // It is a new press, so a new request; resending the first one would be answered as its retry.
    let mut again = create;
    again["mutation"] = json!(tasks::request());
    let duplicate =
        tasks::preset_create_now(&library.owner(), library.editor.client, capture, again);
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Created(
            duplicate.map(Box::new),
        )));
    let error = library.presets().form.error.clone().expect("the refusal");
    assert!(error.starts_with("conflict: "), "{error}");
    assert_eq!(library.editor.status.text, error);
    library.finish();
}

#[test]
fn another_clients_preset_event_refreshes_the_library_in_the_same_poll() {
    let mut library = Library::opened();
    // Catch up first: this desktop's own calls leave events behind too.
    let caught_up = tasks::sync_now(
        &library.owner(),
        library.editor.client,
        Some(library.held()),
        library.editor.sync.sequence,
        &[],
        None,
    )
    .unwrap();
    let _ = library
        .editor
        .update(Message::Sync(SyncMessage::Synced(Ok(caught_up))));
    let quiet = tasks::sync_now(
        &library.owner(),
        library.editor.client,
        Some(library.held()),
        library.editor.sync.sequence,
        &[],
        None,
    )
    .unwrap();
    assert!(
        quiet.refresh.is_none() && quiet.presets.is_none(),
        "a poll that saw nothing reads nothing"
    );
    // An agent imports a preset: the next poll lists the library and reads no asset state.
    let content = std::fs::read_to_string(fixture("fixtures/presets/soft-film.lfpreset")).unwrap();
    call(
        &library.owner(),
        library.agent,
        "preset.import",
        json!({"content": content, "mutation": {"request_id": "agent-import", "actor": "agent"}}),
    )
    .unwrap();
    let polled = tasks::sync_now(
        &library.owner(),
        library.editor.client,
        Some(library.held()),
        library.editor.sync.sequence,
        &[],
        None,
    )
    .unwrap();
    assert!(polled.presets.is_some(), "a preset event lists the library");
    assert!(polled.refresh.is_none(), "and costs no asset refresh");
    let _ = library
        .editor
        .update(Message::Sync(SyncMessage::Synced(Ok(polled))));
    assert_eq!(
        library.names(),
        [("Soft film".to_owned(), "Synthetic".to_owned())],
        "the agent's preset appears without a restart"
    );
    // An edit by the agent is still an asset refresh, and not a listing.
    let revision = library.editor.document.state.as_ref().unwrap().revision;
    call(
        &library.owner(),
        library.agent,
        "edit.set-basic",
        json!({"asset_id": library.asset, "exposure": 1.0,
            "mutation": {"expected_revision": revision, "request_id": "agent-2", "actor": "agent"}}),
    )
    .unwrap();
    let polled = tasks::sync_now(
        &library.owner(),
        library.editor.client,
        Some(library.held()),
        library.editor.sync.sequence,
        &[],
        None,
    )
    .unwrap();
    assert!(polled.refresh.is_some() && polled.presets.is_none());
    library.finish();
}

#[test]
fn a_preset_file_over_one_mebibyte_is_refused_before_it_is_read() {
    let mut library = Library::opened();
    let large = scratch("large.xmp");
    std::fs::write(&large, vec![b' '; MAX_PRESET_BYTES + 1]).unwrap();
    let error = tasks::read_preset_file(&large).unwrap_err();
    assert!(
        error.starts_with("resource-limit: ") && error.contains("at most 1 MiB"),
        "{error}"
    );
    // Exactly the limit is read; text that is not UTF-8 is refused rather than guessed at.
    let binary = scratch("binary.xmp");
    std::fs::write(&binary, vec![0xff; MAX_PRESET_BYTES]).unwrap();
    let error = tasks::read_preset_file(&binary).unwrap_err();
    assert!(error.starts_with("unsupported-input: "), "{error}");
    // Through the section, the refusal reaches the status bar and the owner never hears of it.
    let before = library.editor.sync.sequence;
    let (events, _) = call(
        &library.owner(),
        library.agent,
        "events.since",
        json!({"after": 0}),
    )
    .unwrap();
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::ImportPicked(Some(
            large.clone(),
        ))));
    let refused = tasks::preset_import_now(&library.owner(), library.editor.client, &large);
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Imported(
            refused.map(Box::new),
        )));
    assert!(library.editor.status.text.starts_with("resource-limit: "));
    assert!(!library.editor.presets.library.pending);
    let (after, _) = call(
        &library.owner(),
        library.agent,
        "events.since",
        json!({"after": 0}),
    )
    .unwrap();
    assert_eq!(events["events"], after["events"], "nothing was sent");
    assert_eq!(library.editor.sync.sequence, before);
    std::fs::remove_file(large).unwrap();
    std::fs::remove_file(binary).unwrap();
    library.finish();
}

#[test]
fn an_import_reports_its_counts_and_copy_takes_the_whole_report() {
    let mut library = Library::opened();
    let change = library.import("fixtures/presets/develop.xmp").unwrap();
    let report = &change.result["report"];
    let count = |list: &str| report[list].as_array().map(Vec::len).unwrap();
    assert_eq!(count("unsupported") + count("refused"), 1);
    assert_eq!(
        library.editor.status.text,
        "Imported \u{201c}Soft Film\u{201d} without 1 setting Luxforge doesn't support"
    );
    let (line, copied) = library
        .editor
        .status
        .copy
        .clone()
        .expect("a report to copy");
    assert_eq!(
        line, library.editor.status.text,
        "Copy follows the line on screen"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&copied).unwrap(),
        *report,
        "Copy takes the whole report, not the line"
    );
    let row = library.row("Soft Film");
    assert!(row.partial && row.imported);
    assert_eq!(row.group, "Synthetic Looks");
    // A second import of the same name and group is refused by the library, and shown as it is.
    let error = library.import("fixtures/presets/develop.xmp").unwrap_err();
    assert!(error.starts_with("conflict: "), "{error}");
    assert_eq!(library.editor.status.text, error);
    library.finish();
}

#[test]
fn delete_from_a_rows_menu_lists_the_library_again() {
    let mut library = Library::opened();
    library
        .import("fixtures/presets/soft-film.lfpreset")
        .unwrap();
    library.import("fixtures/presets/develop.xmp").unwrap();
    let id = library.row("Soft film").id;
    let _ = library
        .editor
        .update(Message::View(ViewMessage::OpenMenu(MenuTarget::Preset(
            id.clone(),
        ))));
    assert_eq!(
        library.editor.view_state.menu,
        Some(MenuTarget::Preset(id.clone()))
    );
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Delete(id.clone())));
    assert!(library.editor.view_state.menu.is_none() && library.editor.presets.library.pending);
    let deleted = tasks::preset_delete_now(&library.owner(), library.editor.client, &id);
    let _ = library
        .editor
        .update(Message::Preset(PresetMessage::Deleted(
            deleted.map(Box::new),
        )));
    assert_eq!(library.editor.status.text, "Deleted the preset");
    assert_eq!(
        library.names(),
        [("Soft Film".to_owned(), "Synthetic Looks".to_owned())]
    );
    library.finish();
}

#[test]
fn auto_tone_preset_form_clears_tone_and_colour_but_keeps_white_balance_optional() {
    let mut library = Library::opened();
    let editor = &mut library.editor;
    let _ = editor.update(Message::Preset(PresetMessage::ToggleForm));
    let _ = editor.update(Message::Preset(PresetMessage::Name("Auto".into())));
    let auto = |checked| {
        Message::Preset(PresetMessage::Analysis {
            id: "auto-tone".into(),
            checked,
        })
    };
    let _ = editor.update(auto(true));
    let (capture, _) = editor.preset_create_requests().unwrap();
    let groups = capture["groups"].as_array().unwrap();
    assert!(groups.contains(&json!("auto-tone")));
    assert!(!groups.contains(&json!("luxforge.basic/tone")));
    assert!(!groups.contains(&json!("luxforge.basic/colour")));
    // The capture by these groups holds no field Auto tone writes.
    let (captured, _) =
        call(&editor.owner, editor.client, "preset.capture", capture).expect("a capture");
    let fields = captured["settings"]["set-basic"].as_object();
    assert!(fields.is_none_or(|fields| {
        fields
            .keys()
            .all(|field| !luxforge_core::auto_tone::FIELDS.contains(&field.as_str()))
    }));
    assert_eq!(captured["settings"]["auto-tone"], json!({}));
    let form = editor.presets_model_now().unwrap().form;
    let step = &form.analysis[0];
    assert!(step.checked);
    assert_eq!(step.label, "Basic \u{00b7} Auto tone (per photo)");
    assert_eq!(step.before.as_deref(), Some("luxforge.basic/tone"));
    let disabled: Vec<&str> = form
        .checks
        .iter()
        .filter(|check| !check.enabled)
        .map(|check| check.id.as_str())
        .collect();
    assert_eq!(disabled, ["luxforge.basic/tone", "luxforge.basic/colour"]);
    assert!(
        form.checks
            .iter()
            .filter(|check| !check.enabled)
            .all(|check| !check.checked)
    );
    let _ = editor.update(auto(false));
    let (capture, _) = editor.preset_create_requests().unwrap();
    assert!(
        !capture["groups"]
            .as_array()
            .unwrap()
            .contains(&json!("auto-tone"))
    );
    assert!(
        editor
            .presets_model_now()
            .unwrap()
            .form
            .checks
            .iter()
            .all(|check| check.enabled)
    );
}
