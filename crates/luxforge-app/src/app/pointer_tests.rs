//! The pointer over the photograph: canvas picks, located through the core and answered by the mode
//! on screen.
use super::{
    message::{control::ControlMessage, pointer::PointerMessage},
    testing::{
        attach_log, descriptors, events, finish, logged, opened_with_modules, patch_control,
        pick_fields, pick_mode, picking, sample_mode,
    },
    *,
};
use crate::state::tools;
use luxforge_core::{ContentPoint, EntryId};
use serde_json::Map;

/// A `sample-apply` mode's pick is the chain the declaration describes: locate the content
/// pixel, ask that module's own query about it, and submit the fields it answers with — the
/// ones the action declares, and only those — as one command.
#[test]
fn a_sample_apply_pick_queries_the_located_pixel_and_submits_the_answer_once() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    let (mode, query, action) = sample_mode(&editor);
    editor.session.workspace.mode = mode.clone();
    let entry_id = editor.displayed_entry().expect("a displayed entry");
    let log = attach_log(&mut editor);

    let _ = editor.update(Message::Pointer(PointerMessage::Located {
        entry: entry_id.clone(),
        target: editor.field_target(),
        mode: mode.clone(),
        view: (7, 9),
        result: Ok(ContentPoint {
            content_x: 100,
            content_y: 42,
            width: 480,
            height: 320,
        }),
    }));
    assert_eq!(editor.status.text, "Sampling (100, 42)…");
    assert!(!editor.busy, "the query committed before it answered");
    assert_eq!(
        events(&logged(&mut editor, &log), "canvas_pick"),
        vec![&json!({"query":query,"action":action,"view_x":7,"view_y":9,"x":100,"y":42})]
    );

    // The query's answer: two fields the action declares and one it does not.
    let log = attach_log(&mut editor);
    let declared = tools::declared_action(&editor.modules, &action)
        .expect("the declared action")
        .clone();
    let named: Vec<&str> = declared
        .parameters
        .iter()
        .take(2)
        .map(|parameter| parameter.name.as_str())
        .collect();
    let mut answer = Map::new();
    answer.insert(named[0].into(), json!(-12.0));
    answer.insert(named[1].into(), json!(5.0));
    answer.insert("patch".into(), json!({"x": 98, "y": 40}));
    let _ = editor.update(Message::Pointer(PointerMessage::SampleQueried {
        entry: entry_id,
        target: editor.field_target(),
        action: action.clone(),
        point: (100, 42),
        result: Ok(Value::Object(answer)),
    }));
    assert!(
        editor.busy,
        "the answer was not submitted: {}",
        editor.status.text
    );
    assert!(
        crate::app::sync::last_command().starts_with(&format!("edit.{action}")),
        "{}",
        editor.status.text
    );
    let records = logged(&mut editor, &log);
    let sampled: Vec<&Value> = records
        .iter()
        .filter(|record| record["event"] == json!("canvas_sample"))
        .map(|record| &record["detail"])
        .collect();
    assert_eq!(sampled.len(), 1, "{sampled:?}");
    assert_eq!(
        sampled[0]["fields"],
        json!({ named[0]: -12.0, named[1]: 5.0 }),
        "the metadata the action does not declare was submitted"
    );
    finish(editor, catalog);
}

/// Basic's Neutral picker pressed on a mask stays on that mask: the pick mode is entered with the
/// sections still bound to it, its query asks about that mask's input and the answer lands on that
/// mask's Basic layer; leaving the pick returns to the Masks panel. Entered from the global
/// sections, the same pick is global, whatever mask the panel last had open.
#[test]
fn a_neutral_pick_on_a_mask_asks_about_that_mask_and_sets_its_white_balance() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    let (mode, query, action) = sample_mode(&editor);
    let mask = luxforge_core::MaskId::new();
    // The panel holds that mask, as `mask.list` reported it.
    editor.document.masks = Some(luxforge_core::mask::commands::MaskListing {
        entry_id: editor.displayed_entry().expect("a displayed entry"),
        masks: vec![luxforge_core::mask::commands::MaskReport {
            id: mask.clone(),
            index: 0,
            name: "Sky".into(),
            amount: 100.0,
            invert: false,
            components: Vec::new(),
            layers: Vec::new(),
        }],
    });
    editor.mask_panel.selected_mask = Some(mask.clone());
    editor.session.workspace.mode = luxforge_core::MASK_MODE.into();
    assert_eq!(editor.section_target(), Some(&mask));
    let _ = editor.update(Message::View(super::message::view::ViewMessage::SetMode(
        mode.clone(),
    )));
    assert!(
        editor.mask_panel.pick_on_mask,
        "entered with the sections bound to a mask"
    );
    // The session follows the mode the desktop asked for.
    editor.session.workspace.mode = mode.clone();
    assert_eq!(
        editor.section_target(),
        Some(&mask),
        "the pick stays on the mask"
    );
    assert_eq!(
        editor.key_context().leave_to.as_deref(),
        Some(luxforge_core::MASK_MODE),
        "Escape returns to the Masks panel"
    );
    assert_eq!(editor.mode_target(&mode), luxforge_core::MASK_MODE);

    let entry_id = editor.displayed_entry().expect("a displayed entry");
    let log = attach_log(&mut editor);
    let _ = editor.update(Message::Pointer(PointerMessage::Located {
        entry: entry_id.clone(),
        target: editor.field_target(),
        mode: mode.clone(),
        view: (7, 9),
        result: Ok(ContentPoint {
            content_x: 100,
            content_y: 42,
            width: 480,
            height: 320,
        }),
    }));
    assert_eq!(
        events(&logged(&mut editor, &log), "canvas_pick"),
        vec![
            &json!({"query":query,"action":action,"mask":mask.as_str(),"view_x":7,"view_y":9,"x":100,"y":42})
        ],
        "the query carries the mask"
    );
    let fields = Map::from_iter([("temperature".to_owned(), json!(-12.0))]);
    let (_, request) = editor.request(&action, &fields).expect("a request");
    assert_eq!(
        request["mask"],
        json!(mask.as_str()),
        "the answer lands on the mask"
    );

    // Entered from the global sections: global, with the same mask still open in the panel.
    editor.session.workspace.mode = luxforge_core::POINTER_MODE.into();
    let _ = editor.update(Message::View(super::message::view::ViewMessage::SetMode(
        mode.clone(),
    )));
    editor.session.workspace.mode = mode.clone();
    assert!(!editor.mask_panel.pick_on_mask);
    assert_eq!(editor.section_target(), None);
    assert_eq!(editor.key_context().leave_to, None);
    let (_, request) = editor.request(&action, &fields).expect("a request");
    assert!(request.get("mask").is_none(), "{request}");
    finish(editor, catalog);
}

/// A module's pick is one-shot: once its answer is committed the pick mode is left the way Escape
/// leaves it, so a pick made on a mask goes back to the Masks panel rather than staying armed.
#[test]
fn a_committed_module_pick_puts_itself_away() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    let (mode, _, action) = sample_mode(&editor);
    let mask = luxforge_core::MaskId::new();
    editor.document.masks = Some(luxforge_core::mask::commands::MaskListing {
        entry_id: editor.displayed_entry().expect("a displayed entry"),
        masks: vec![luxforge_core::mask::commands::MaskReport {
            id: mask.clone(),
            index: 0,
            name: "Sky".into(),
            amount: 100.0,
            invert: false,
            components: Vec::new(),
            layers: Vec::new(),
        }],
    });
    editor.mask_panel.selected_mask = Some(mask);
    editor.session.workspace.mode = luxforge_core::MASK_MODE.into();
    let _ = editor.update(Message::View(super::message::view::ViewMessage::SetMode(
        mode.clone(),
    )));
    editor.session.workspace.mode = mode;
    assert!(editor.mask_panel.pick_on_mask);
    assert_eq!(editor.leave_to().as_deref(), Some(luxforge_core::MASK_MODE));

    let declared = tools::declared_action(&editor.modules, &action)
        .expect("the declared action")
        .clone();
    let field = declared.parameters[0].name.clone();
    // An answer sampled for a mask the selection has since left is dropped, not applied here.
    let _ = editor.update(Message::Pointer(PointerMessage::SampleQueried {
        entry: editor.displayed_entry().expect("a displayed entry"),
        target: (Some(luxforge_core::MaskId::new()), None),
        action: action.clone(),
        point: (100, 42),
        result: Ok(json!({ field.clone(): -12.0 })),
    }));
    assert!(!editor.busy, "a retargeted answer was submitted");
    assert!(editor.status.text.contains("selection changed"));
    let _ = editor.update(Message::Pointer(PointerMessage::SampleQueried {
        entry: editor.displayed_entry().expect("a displayed entry"),
        target: editor.field_target(),
        action,
        point: (100, 42),
        result: Ok(json!({ field: -12.0 })),
    }));
    assert!(
        editor.busy,
        "the answer was not submitted: {}",
        editor.status.text
    );
    assert!(
        !editor.mask_panel.pick_on_mask,
        "the pick is still armed after committing its answer"
    );
    finish(editor, catalog);
}

/// A refused query commits nothing and shows the core's own reason, whose prefix names why.
#[test]
fn a_refused_sample_shows_its_reason_and_commits_nothing() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    let (mode, _, action) = sample_mode(&editor);
    editor.session.workspace.mode = mode;
    let entry_id = editor.displayed_entry().expect("a displayed entry");
    let revision = editor.document.state.as_ref().expect("open").revision;
    let log = attach_log(&mut editor);
    let _ = editor.update(Message::Pointer(PointerMessage::SampleQueried {
        entry: entry_id,
        target: editor.field_target(),
        action,
        point: (100, 42),
        result: Err(
            "validation: clipped: a sampled pixel is at code 0 or 255, so this patch carries no usable colour"
                .into(),
        ),
    }));
    assert!(
        editor.status.text.starts_with("clipped:"),
        "the reason's own prefix is not what the status leads with: {}",
        editor.status.text
    );
    assert!(!editor.busy, "a refused sample committed something");
    assert_eq!(
        editor.document.state.as_ref().expect("open").revision,
        revision
    );
    let records = logged(&mut editor, &log);
    assert!(
        records
            .iter()
            .any(|record| record["event"] == json!("canvas_sample")
                && record["detail"]["error"].is_string()),
        "the refusal is not in the evidence"
    );
    finish(editor, catalog);
}

/// A pick answers to the canvas mode that is on screen and to nothing else, and it is refused
/// while a draft is open rather than displacing it.
#[test]
fn a_pick_answers_only_to_the_mode_on_screen_and_is_refused_during_a_draft() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    let (sample_module, _, _) = sample_mode(&editor);
    let (pick_action, x, y) = pick_fields(&editor);
    let entry_id = editor.displayed_entry().expect("a displayed entry");

    // The pointer mode: a click reaches no module's pick at all.
    let before = editor.status.text.clone();
    let _ = editor.update(Message::Pointer(PointerMessage::Picked { x: 7, y: 9 }));
    assert_eq!(editor.status.text, before, "a pick ran in the pointer mode");

    // The sample-apply mode: the located point is not written into the point-pick module's
    // coordinate fields, because that module's canvas is not the one on screen.
    editor.session.workspace.mode = sample_module.clone();
    let _ = editor.update(Message::Pointer(PointerMessage::Located {
        entry: entry_id,
        target: editor.field_target(),
        mode: sample_module.clone(),
        view: (7, 9),
        result: Ok(ContentPoint {
            content_x: 100,
            content_y: 42,
            width: 480,
            height: 320,
        }),
    }));
    assert_eq!(editor.controls.fields.get(&pick_action, &x), Some("0"));
    assert_eq!(editor.controls.fields.get(&pick_action, &y), Some("0"));

    // A pick while a slider gesture is open is refused, and the gesture is untouched.
    let (action, parameter) = patch_control(&editor);
    let _ = testing::slide(&mut editor, &action, &parameter, 1.0);
    assert!(editor.slider_gesture().is_some());
    let _ = editor.update(Message::Pointer(PointerMessage::Picked { x: 7, y: 9 }));
    assert!(
        editor.status.text.contains("slider draft"),
        "{}",
        editor.status.text
    );
    assert!(
        editor.slider_gesture().is_some(),
        "the pick discarded a draft"
    );
    finish(editor, catalog);
}

#[test]
fn a_canvas_pick_fills_the_located_content_coordinate_without_committing() {
    let (mut editor, catalog, entry_id) = picking();
    let (action, x, y) = pick_fields(&editor);
    let log = attach_log(&mut editor);
    // The click itself fills nothing: which content pixel it is is the core's answer.
    let _ = editor.update(Message::Pointer(PointerMessage::Picked { x: 7, y: 9 }));
    assert_eq!(editor.controls.fields.get(&action, &x), Some("0"));
    assert_eq!(editor.controls.fields.get(&action, &y), Some("0"));
    let _ = editor.update(Message::Pointer(PointerMessage::Located {
        entry: entry_id,
        target: editor.field_target(),
        mode: pick_mode(&editor),
        view: (7, 9),
        result: Ok(ContentPoint {
            content_x: 100,
            content_y: 42,
            width: 400,
            height: 300,
        }),
    }));
    assert_eq!(editor.controls.fields.get(&action, &x), Some("100"));
    assert_eq!(editor.controls.fields.get(&action, &y), Some("42"));
    assert_eq!(
        editor.status.text,
        format!("Picked (100, 42) from view (7, 9) into {action}")
    );
    // The evidence carries both pixels, so a capture can be read against the view and the stack.
    assert_eq!(
        events(&logged(&mut editor, &log), "canvas_pick"),
        vec![&json!({"action":action,"view_x":7,"view_y":9,"x":100,"y":42})]
    );
    // A pick commits nothing: the open stack and its revision are untouched.
    let state = editor.document.state.as_ref().expect("the open asset");
    assert_eq!(state.revision, 4);
    assert!(state.current_entry.snapshot.recipe.layers.is_empty());
    let _ = editor.update(Message::Control(ControlMessage::Field {
        action: action.clone(),
        parameter: x.clone(),
        text: "11".into(),
    }));
    assert_eq!(editor.controls.fields.get(&action, &x), Some("11"));
    assert_eq!(editor.controls.editing, Some((action.clone(), x.clone())));
    // The correlated state carries the module identities and what the controls hold.
    let snapshot = editor.snapshot();
    assert_eq!(snapshot["controls"][format!("{action}.{x}")], json!("11"));
    assert_eq!(
        snapshot["modules"].as_array().map(Vec::len),
        Some(editor.modules.len())
    );
    assert_eq!(snapshot["developer"], json!(false));
    // The pick answered to the mode it was made in, which the frame records.
    assert_eq!(snapshot["workspace"]["mode"], json!(pick_mode(&editor)));
    finish(editor, catalog);
}

#[test]
fn a_located_point_for_another_entry_is_dropped() {
    let (mut editor, catalog, _) = picking();
    let (action, x, y) = pick_fields(&editor);
    let log = attach_log(&mut editor);
    let before = editor.status.text.clone();
    // The canvas moved to another stack while the mapping was in flight.
    let _ = editor.update(Message::Pointer(PointerMessage::Located {
        entry: EntryId::new(),
        target: editor.field_target(),
        mode: pick_mode(&editor),
        view: (7, 9),
        result: Ok(ContentPoint {
            content_x: 100,
            content_y: 42,
            width: 400,
            height: 300,
        }),
    }));
    assert_eq!(editor.controls.fields.get(&action, &x), Some("0"));
    assert_eq!(editor.controls.fields.get(&action, &y), Some("0"));
    assert_eq!(editor.status.text, before);
    assert!(events(&logged(&mut editor, &log), "canvas_pick").is_empty());
    finish(editor, catalog);
}

#[test]
fn a_point_outside_the_content_stage_reports_and_fills_nothing() {
    let (mut editor, catalog, entry_id) = picking();
    let (action, x, y) = pick_fields(&editor);
    let _ = editor.update(Message::Control(ControlMessage::Field {
        action: action.clone(),
        parameter: x.clone(),
        text: "5".into(),
    }));
    let log = attach_log(&mut editor);
    let refusal = "validation: point (7, 9) is outside the 4x3 rendered image";
    let _ = editor.update(Message::Pointer(PointerMessage::Located {
        entry: entry_id,
        target: editor.field_target(),
        mode: pick_mode(&editor),
        view: (7, 9),
        result: Err(refusal.into()),
    }));
    assert_eq!(
        editor.controls.fields.get(&action, &x),
        Some("5"),
        "nothing is filled"
    );
    assert_eq!(editor.controls.fields.get(&action, &y), Some("0"));
    assert_eq!(editor.status.text, refusal);
    assert_eq!(
        events(&logged(&mut editor, &log), "canvas_pick"),
        vec![&json!({"mode":pick_mode(&editor),"view_x":7,"view_y":9,"error":refusal})]
    );
    finish(editor, catalog);
}

/// A point pick commits exactly when its module declares `commit`: the two located coordinates are
/// the whole request, sent as one command through the one request builder. The desktop names no
/// action to decide it, so the same module with the declaration turned off fills its fields
/// instead.
#[test]
fn a_point_pick_commits_only_when_its_module_declares_it() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    let (mode, action) = editor
        .modules
        .iter()
        .find_map(|module| match module.canvas.as_ref()? {
            luxforge_core::CanvasInteraction::PointPick {
                action,
                commit: true,
                ..
            } => Some((module.id.clone(), action.clone())),
            _ => None,
        })
        .expect("a module whose point pick commits");
    editor.session.workspace.mode = mode.clone();
    let entry_id = editor.displayed_entry().expect("a displayed entry");
    let target = editor.field_target();
    let located = |entry: EntryId| {
        Message::Pointer(PointerMessage::Located {
            entry,
            mode: mode.clone(),
            target: target.clone(),
            view: (7, 9),
            result: Ok(ContentPoint {
                content_x: 100,
                content_y: 42,
                width: 480,
                height: 320,
            }),
        })
    };

    // The copied request of that pick is the one the pick sends: the envelope and the two fields.
    let fields = Map::from_iter([("x".to_owned(), json!(100)), ("y".to_owned(), json!(42))]);
    let (method, request) = editor.request(&action, &fields).expect("a request");
    assert_eq!(method, format!("edit.{action}"));
    assert_eq!(request["x"], json!(100));
    assert_eq!(request["y"], json!(42));
    assert_eq!(request["mutation"]["expected_revision"], json!(4));

    let _ = editor.update(located(entry_id.clone()));
    assert!(
        editor.busy,
        "the pick was not committed: {}",
        editor.status.text
    );
    assert_eq!(crate::app::sync::last_command(), format!("edit.{action}"));
    editor.busy = false;

    // Without the declaration the same pick fills the coordinates and commits nothing.
    for module in editor.modules.iter_mut() {
        if let Some(luxforge_core::CanvasInteraction::PointPick { commit, .. }) =
            module.canvas.as_mut()
            && module.id == mode
        {
            *commit = false;
        }
    }
    let _ = editor.update(located(entry_id));
    assert!(!editor.busy, "a filling pick committed");
    assert_eq!(editor.controls.fields.get(&action, "x"), Some("100"));
    assert_eq!(editor.controls.fields.get(&action, "y"), Some("42"));
    finish(editor, catalog);
}

/// A pick that fills a point on another tab shows that tab; a control outside any tab moves none.
#[test]
fn a_picks_fields_name_the_tab_that_holds_them() {
    let modules = descriptors();
    let tabs = |action, field| {
        tools::tabs_holding(&modules, action, field)
            .into_iter()
            .map(|tab| (tab.module, tab.group, tab.view))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        tabs("set-point-colour", "point-3-colour-hue"),
        [(
            "luxforge.point".to_owned(),
            Some("points".to_owned()),
            "point-3".to_owned()
        )]
    );
    assert!(tabs("set-basic", "temperature").is_empty());
}

/// A press on the photograph in the mixer's dragged pick, answered by the query with blue's
/// sliders.
fn press_on_blue(editor: &mut Editor) {
    let _ = editor.update(Message::Pointer(PointerMessage::Picked { x: 7, y: 9 }));
    answer_blue(editor);
}

fn answer_blue(editor: &mut Editor) {
    let answer = PointerMessage::SampleQueried {
        entry: editor.displayed_entry().expect("a displayed entry"),
        target: editor.field_target(),
        action: "set-mixer".into(),
        point: (100, 42),
        result: Ok(json!({
            "range": "blue",
            "share": 0.9,
            "fields": ["blue-saturation", "blue-hue", "blue-luminance", "blue-grey"],
        })),
    };
    let _ = editor.update(Message::Pointer(answer));
}

fn drag(editor: &mut Editor, up: f32) {
    let _ = editor.update(Message::Pointer(PointerMessage::Dragged { up }));
}

/// A drag on the photograph moves the slider of the colour under the press that the open tab
/// shows, through that slider's own draft, and commits it once on release; the mode stays on.
#[test]
fn a_photo_drag_moves_the_shown_slider_of_the_colour_and_commits_on_release() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    editor.session.workspace.mode = "luxforge.mixer".into();
    press_on_blue(&mut editor);
    assert!(
        editor.slider_gesture().is_none(),
        "a press alone moves nothing"
    );
    drag(&mut editor, 2.0);
    assert!(editor.slider_gesture().is_none(), "nor does a tremble");
    drag(&mut editor, 40.0);
    let gesture = editor.slider_gesture().expect("the slider's draft");
    // The mixer opens on HSL's Hue.
    assert_eq!(
        (gesture.action.as_str(), gesture.parameter.as_str()),
        ("set-mixer", "blue-hue")
    );
    let value = |editor: &Editor| editor.control_field_value("set-mixer", "blue-hue");
    assert_eq!(value(&editor).and_then(|value| value.as_f64()), Some(20.0));
    drag(&mut editor, -1000.0);
    assert_eq!(
        value(&editor).and_then(|value| value.as_f64()),
        Some(-100.0)
    );
    let _ = editor.update(Message::Pointer(PointerMessage::DragEnded));
    assert!(editor.controls.photo_drag.is_none());
    assert_eq!(editor.session.workspace.mode, "luxforge.mixer");
    finish(editor, catalog);
}

/// A click released before the answer moves nothing, a drag released before it commits once it
/// comes, and a drag whose draft Escape discarded does
/// not start another.
#[test]
fn a_photo_drag_ends_with_its_button_or_its_draft() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    editor.session.workspace.mode = "luxforge.mixer".into();
    let _ = editor.update(Message::Pointer(PointerMessage::Picked { x: 7, y: 9 }));
    let _ = editor.update(Message::Pointer(PointerMessage::DragEnded));
    answer_blue(&mut editor);
    drag(&mut editor, 60.0);
    assert!(editor.slider_gesture().is_none());

    press_on_blue(&mut editor);
    drag(&mut editor, 50.0);
    assert!(editor.slider_gesture().is_some());
    let _ = editor.update(Message::Draft(
        crate::app::message::draft::DraftMessage::Cancel,
    ));
    assert!(editor.slider_gesture().is_none());
    drag(&mut editor, 60.0);
    assert!(editor.slider_gesture().is_none());

    let _ = editor.update(Message::Pointer(PointerMessage::Picked { x: 7, y: 9 }));
    drag(&mut editor, 40.0);
    let _ = editor.update(Message::Pointer(PointerMessage::DragEnded));
    answer_blue(&mut editor);
    assert!(editor.controls.photo_drag.is_none());
    assert_eq!(
        editor.control_field_value("set-mixer", "blue-hue"),
        Some(json!(20.0))
    );
    finish(editor, catalog);
}

/// Drawn lines ask for nothing until there are enough, then each change sends them all once
/// nothing else is in flight; a fifth is refused, one can be moved or removed, and they go with
/// their mode.
#[test]
fn drawn_lines_are_sent_together_on_every_change_once_there_are_two() {
    let (mut editor, catalog) = opened_with_modules(descriptors(), 4);
    editor.session.workspace.mode = "luxforge.perspective".into();
    let _ = editor.update(Message::Pointer(PointerMessage::Moved(None)));
    let line = |x: f64| [[x, 0.1], [x, 0.9]];
    let draw = |editor: &mut Editor, replaces, ends| {
        let _ = editor.update(Message::Pointer(PointerMessage::LineDrawn {
            replaces,
            ends,
        }));
    };
    draw(&mut editor, None, line(0.2));
    assert_eq!(editor.status.text, "Draw 1 more line");
    assert!(!editor.busy);
    draw(&mut editor, None, line(0.8));
    assert_eq!(crate::app::sync::last_command(), "edit.guided-upright");
    assert!(editor.busy);
    draw(&mut editor, Some(0), line(0.3));
    assert_eq!(editor.drawn_lines(), [line(0.3), line(0.8)]);
    editor.busy = false;
    let _ = editor.update(Message::Pointer(PointerMessage::Moved(None)));
    assert!(editor.busy, "the change that waited is sent");
    for x in [0.4, 0.5, 0.6] {
        editor.busy = false;
        draw(&mut editor, None, line(x));
    }
    assert_eq!(editor.drawn_lines().len(), 4);
    assert!(!editor.busy, "a fifth line is refused");
    assert!(editor.status.text.starts_with("4 lines at most"));
    let _ = editor.update(Message::Pointer(PointerMessage::LineRemoved(0)));
    assert!(editor.busy);
    assert_eq!(editor.drawn_lines()[0], line(0.8));
    editor.session.workspace.mode = luxforge_core::POINTER_MODE.into();
    let _ = editor.update(Message::Pointer(PointerMessage::Moved(None)));
    assert!(editor.drawn_lines().is_empty());
    finish(editor, catalog);
}
