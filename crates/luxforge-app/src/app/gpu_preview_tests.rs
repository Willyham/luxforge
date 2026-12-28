//! A gesture drawn on the GPU, end to end against a real owner and preview worker: the boundary
//! derived from the source the surface holds, by the photograph's own job or the first tick that
//! needs another, and no preview job per tick once the surface has evaluated it; CPU frames until
//! then and whenever the surface cannot draw; the boundary released at a key change and kept
//! resident at commit and cancel; the source's pixels let go once the surface holds them; at Fit,
//! below 100% over the displayed-size proxy, and at 100% and above over the visible region.
use super::{
    gpu_preview::SurfaceReport,
    message::{draft::DraftMessage, preview::PreviewMessage, sync::SyncMessage, view::ViewMessage},
    testing::{attach_log, events, finish, let_go, logged, real_photo, run_commit, slide},
    *,
};
use luxforge_gpu::GpuFallback as SurfaceFallback;
use luxforge_testbase::wait_until;

const ACTION: &str = "set-basic";
const PRESENCE: &str = "set-presence";
const FIELD: &str = "exposure";

pub(super) fn catalog(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "luxforge-gpu-preview-{name}-{}.sqlite",
        std::process::id()
    ))
}

/// Take up the preview worker's results, as the worker's wake does, until `done`.
pub(super) fn deliver_until(
    editor: &mut Editor,
    what: &str,
    mut done: impl FnMut(&Editor) -> bool,
) {
    wait_until(what, || {
        let _ = editor.update(Message::Preview(PreviewMessage::Poll));
        done(editor)
    });
}

/// The surface reports, as it does once its pipeline is ready and its slot holds the boundary,
/// that it evaluated the held boundary's plan with no fallback.
pub(super) fn surface_ready(editor: &mut Editor) {
    let version = editor.gpu.held_version().expect("a held boundary");
    editor.gpu.surface = Some(SurfaceReport {
        ready_boundary: Some(version),
        fallback: None,
        drawn: None,
        evaluated: None,
        pass: None,
    });
}

/// How many jobs went to the preview worker.
fn jobs(records: &[Value]) -> usize {
    events(records, "preview_job_requested").len()
}

/// A Fit drag of Basic's exposure. The photograph's own job held its source and derived from it on
/// the GPU the boundary every gesture over this source and view starts from, so the drag derives
/// none and no job carries one: until the surface reports it evaluated the plan
/// (`surface-pending`) its ticks hold the frame on screen, with no job; from then on every tick is
/// drawn on the GPU with no preview job, each GPU frame tagged with its tick's draft revision. The release
/// commits, and once the committed frame is presented the boundary stays resident behind it, so
/// the next drag's first tick is drawn on the GPU with no job.
#[test]
fn gpu_preview_a_fit_drag_derives_its_boundary_and_makes_no_job_per_tick() {
    let catalog = catalog("drag");
    let (mut editor, _, _) = real_photo(&catalog);
    // The surface has not drawn anything yet.
    editor.gpu.surface = Some(SurfaceReport::default());
    let summary = editor.gpu.summary();
    assert!(
        summary["resident"]["version"].is_u64() && summary["resident"]["proxy"].is_null(),
        "the photo's job derived the resident boundary, at the exact stage at Fit: {summary}"
    );
    assert_eq!(
        summary["source"]["pixels_held"], true,
        "the source's pixels are held until the surface holds them"
    );
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    let _ = slide(&mut editor, ACTION, FIELD, 0.15);
    assert_eq!(
        editor.gpu.ticks(),
        (0, 2, 0),
        "the drag derives no boundary"
    );
    let records = logged(&mut editor, &log);
    assert_eq!(
        jobs(&records),
        0,
        "a tick the surface has not evaluated holds the frame, with no job"
    );
    let ticks = events(&records, "gpu_preview_tick");
    assert!(ticks.iter().all(|tick| tick["path"] == "held"));
    assert!(
        ticks.iter().all(|tick| tick["reason"] == "surface-pending"),
        "{ticks:?}"
    );
    assert!(editor.drag_frame_waiting(), "the newest tick waits");
    assert!(
        events(&records, "gpu_boundary").is_empty(),
        "no boundary is derived or rendered"
    );
    let boundary = &editor.gpu.summary()["drag"]["boundary"];
    assert_eq!(boundary["derived"], "cut", "the source at full scale");
    assert_eq!(
        (&boundary["width"], &boundary["height"]),
        (&json!(480), &json!(320))
    );
    // The plan is drawn at once, under the newest tick's revision; a tick waits for the surface's
    // report that it evaluated it.
    let revision = editor.session.draft.as_ref().unwrap().draft_revision;
    assert_eq!(editor.surfaces().gpu_tag, Some(revision));
    assert!(
        editor.surfaces().gpu_source.is_some(),
        "the surface is handed the source the boundary is derived from"
    );
    surface_ready(&mut editor);
    let log = attach_log(&mut editor);
    for value in [0.2, 0.3, 0.45, 0.6] {
        let _ = slide(&mut editor, ACTION, FIELD, value);
        let revision = editor.session.draft.as_ref().unwrap().draft_revision;
        let surfaces = editor.surfaces();
        assert!(surfaces.gpu.is_some(), "the plan is drawn");
        assert_eq!(surfaces.gpu_tag, Some(revision), "tagged with its tick");
        assert!(!surfaces.gpu_hold);
    }
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "no preview job per tick");
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks.len(), 4);
    assert!(ticks.iter().all(|tick| tick["path"] == "gpu"));
    assert_eq!(editor.gpu.ticks(), (4, 2, 0), "and derives none");
    // The release commits; the boundary is held until the committed frame replaces the drafted
    // one, then released.
    let log = attach_log(&mut editor);
    let _ = let_go(&mut editor, ACTION, FIELD);
    assert!(run_commit(&mut editor));
    assert!(
        editor.gpu.has_drag(),
        "held until the committed frame is presented"
    );
    deliver_until(&mut editor, "the committed frame", |editor| {
        !editor.gpu.has_drag()
    });
    let records = logged(&mut editor, &log);
    assert!(
        events(&records, "gpu_boundary_released").is_empty(),
        "the boundary is not let go"
    );
    let resident = events(&records, "gpu_boundary_resident");
    assert_eq!(resident.len(), 1);
    assert_eq!(resident[0]["why"], "draft-ended");
    // At rest the committed stack's own view plan is drawn in place of the CPU frame, over the
    // boundary the drag held, which keeps the surface's slot for the next draft.
    let surfaces = editor.surfaces();
    assert!(
        surfaces.gpu.is_some() && !surfaces.gpu_hold && surfaces.gpu_tag.is_none(),
        "the committed stack's view plan drawn at rest"
    );
    assert_eq!(
        surfaces.gpu.map(|plan| plan.boundary.version()),
        editor.gpu.held_version(),
        "over the boundary the drag held"
    );
    // The next drag starts from the resident boundary: its first tick is drawn on the GPU.
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "the first tick needs no job");
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0]["path"], "gpu");
    assert_eq!(editor.gpu.ticks(), (1, 0, 0), "and asks for no boundary");
    let _ = let_go(&mut editor, ACTION, FIELD);
    assert!(run_commit(&mut editor));
    finish(editor, catalog);
}

/// A drag that starts from the resident boundary is drawn on the GPU from its first tick, so no
/// CPU frame of it is presented on the way; a pause in it settles nothing on the CPU, whatever
/// frame is on screen behind it: no whole frame is rendered on a pause (`docs/design/gpu-first.md`,
/// stage 2).
#[test]
fn gpu_preview_a_pause_in_a_drag_drawn_on_the_gpu_settles_nothing() {
    let catalog = catalog("quiet");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    deliver_until(&mut editor, "the boundary", |editor| {
        editor.gpu.holds_boundary()
    });
    surface_ready(&mut editor);
    let _ = let_go(&mut editor, ACTION, FIELD);
    assert!(run_commit(&mut editor));
    deliver_until(&mut editor, "the committed frame", |editor| {
        !editor.gpu.has_drag()
            && !editor.presentation.queue.is_busy()
            && !editor.presentation.queue.ready()
    });
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    let revision = editor.session.draft.as_ref().unwrap().draft_revision;
    assert_eq!(
        editor.gpu.ticks(),
        (1, 0, 0),
        "drawn on the GPU from its first tick"
    );
    assert_ne!(editor.presentation.displayed_draft_revision, Some(revision));
    // The pause: the desktop wakes, and nothing is asked for.
    let _ = editor.update(Message::Preview(PreviewMessage::Poll));
    assert!(!editor.view_plan.in_flight, "no settlement starts");
    assert!(
        !editor.presentation.queue.is_busy(),
        "no job renders on the pause"
    );
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0);
    let _ = let_go(&mut editor, ACTION, FIELD);
    assert!(run_commit(&mut editor));
    finish(editor, catalog);
}

/// A tick the surface cannot draw names the reason: its sequence still compiling holds the frame
/// on screen, and any other fallback has the reference draw the tick's frame.
#[test]
fn gpu_preview_a_tick_the_surface_cannot_draw_takes_the_cpu_path() {
    let catalog = catalog("fallback");
    let (mut editor, _, _) = real_photo(&catalog);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    deliver_until(&mut editor, "the boundary", |editor| {
        editor.gpu.holds_boundary()
    });
    // A compile a moment long holds the frame; a fallback that lasts has the reference draw it.
    for (fallback, value, held) in [
        (SurfaceFallback::Compiling, 0.25, true),
        (SurfaceFallback::DeviceLost, 0.35, false),
        // A plan the surface finds over the GPU-preview budget once its boundary is held.
        (
            SurfaceFallback::BudgetExceeded {
                requested: 2,
                in_use: 0,
                budget: 1,
            },
            0.45,
            false,
        ),
    ] {
        editor.gpu.surface = Some(SurfaceReport {
            ready_boundary: None,
            fallback: Some(fallback),
            drawn: None,
            evaluated: None,
            pass: None,
        });
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, ACTION, FIELD, value);
        let records = logged(&mut editor, &log);
        assert_eq!(jobs(&records), usize::from(!held), "{fallback:?}");
        let ticks = events(&records, "gpu_preview_tick");
        assert_eq!(ticks[0]["path"], if held { "held" } else { "cpu" });
        assert_eq!(ticks[0]["reason"], fallback.as_str());
        // The plan is still handed over, so the surface draws it once it can.
        assert!(editor.surfaces().gpu.is_some());
        deliver_until(&mut editor, "the tick's frame", |editor| {
            !editor.presentation.queue.is_busy() && !editor.presentation.queue.ready()
        });
    }
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// Cancel keeps the boundary resident once the frame read back after the cancel is presented, and
/// a changed key — a smaller window gives the drag a proxy, and so another boundary — releases the
/// held one and derives the new one.
#[test]
fn gpu_preview_the_boundary_is_released_at_cancel_and_on_a_key_change() {
    let catalog = catalog("release");
    let (mut editor, _, _) = real_photo(&catalog);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    assert!(editor.gpu.holds_boundary(), "the resident boundary");
    surface_ready(&mut editor);
    let first = editor.gpu.held_version();
    // A window too small for the photograph at its own size: the Fit frame becomes a proxy.
    let _ = editor.update(Message::View(ViewMessage::Resized(900.0, 600.0)));
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    let records = logged(&mut editor, &log);
    let released = events(&records, "gpu_boundary_released");
    assert_eq!(released.len(), 1, "the old boundary goes");
    assert_eq!(released[0]["why"], "key-changed");
    assert_eq!(
        jobs(&records),
        0,
        "the tick holds the frame until the surface evaluates the new plan"
    );
    assert_eq!(editor.gpu.ticks().2, 1, "the tick derives the new one");
    assert_ne!(editor.gpu.held_version(), first);
    let log = attach_log(&mut editor);
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    deliver_until(&mut editor, "the frame read back", |editor| {
        !editor.gpu.has_drag()
    });
    let records = logged(&mut editor, &log);
    assert_eq!(
        events(&records, "gpu_boundary_resident")[0]["why"],
        "draft-ended"
    );
    assert!(
        editor
            .gpu
            .held_version()
            .is_some_and(|version| Some(version) != first),
        "the new key's boundary is the one kept"
    );
    finish(editor, catalog);
}

/// The photograph at `value`%, below 100%, once its first frame is on screen: the session's zoom
/// on the owner, as the zoom field sets it, and as the desktop adopts it. Answers the bounds the
/// desktop's jobs carry there, the displayed size of the whole stage.
pub(super) fn zoomed_out(editor: &mut Editor, value: f32) -> luxforge_core::ProxyBounds {
    deliver_until(editor, "the first frame", |editor| {
        editor.presentation.dimensions.is_some() && !editor.presentation.queue.is_busy()
    });
    luxforge_testkit::client::call(
        &editor.owner,
        editor.client,
        "view.set",
        json!({"zoom": {"mode": "percent", "value": value}}),
    )
    .expect("the zoom");
    editor.session.preview.view.zoom = luxforge_core::Zoom::Percent { value };
    editor
        .proxy_bounds()
        .expect("a view below 100% is bounded by its displayed size")
}

/// Below 100% the view draws the displayed-size proxy of the whole stage, and a drag there is
/// planned as at Fit, at the job's bounds, which are that displayed size: its first tick derives
/// the boundary from the source, reduced to that proxy, and holds the frame on screen until the
/// surface has evaluated it; from then on every tick is drawn on the GPU from a
/// whole frame's plan with no preview job, and the status bar says nothing of the zoom. A pan
/// leaves the proxy as it is, and keeps the boundary. The release commits; the committed stack's
/// job, planned at the view's bounds, keeps the drag's boundary as the resident one and plans its
/// warm list at the same proxy, so the next drag at that zoom is drawn on the GPU from its first
/// tick.
#[test]
fn gpu_preview_a_drag_below_100_percent_draws_its_proxy_with_no_job_per_tick() {
    for value in [50.0, 33.0] {
        let catalog = catalog(&format!("below-{value}"));
        let (mut editor, asset, _) = real_photo(&catalog);
        editor.gpu.surface = Some(SurfaceReport::default());
        let bounds = zoomed_out(&mut editor, value);
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, ACTION, FIELD, 0.1);
        let records = logged(&mut editor, &log);
        assert_eq!(jobs(&records), 0, "{value}%");
        let ticks = events(&records, "gpu_preview_tick");
        assert_eq!(ticks[0]["path"], "held", "{value}%");
        assert_eq!(ticks[0]["reason"], "surface-pending", "{value}%");
        let derived = events(&records, "gpu_boundary");
        assert_eq!(derived.len(), 1, "{value}%: one boundary derived");
        assert_eq!(derived[0]["derived"], "reduce", "{value}%");
        assert_eq!(
            editor.workspace.status.fallback, None,
            "{value}%: it passes"
        );
        // The boundary is the view's proxy, whole, within the view's bounds.
        let drag = editor.gpu.summary()["drag"].clone();
        let boundary = &drag["boundary"];
        assert_eq!(
            boundary["proxy"]["bounds"],
            json!([bounds.width, bounds.height]),
            "{value}%: the view's proxy"
        );
        let (width, height) = (
            boundary["proxy"]["width"].as_u64().expect("its width"),
            boundary["proxy"]["height"].as_u64().expect("its height"),
        );
        assert!(
            width <= u64::from(bounds.width) && height <= u64::from(bounds.height),
            "{value}%: {boundary}"
        );
        assert_eq!(
            (&boundary["width"], &boundary["height"], &boundary["region"]),
            (&json!(width), &json!(height), &Value::Null),
            "{value}%: the whole proxy stage"
        );
        assert_eq!(drag["zoom"], json!(value));
        surface_ready(&mut editor);
        let version = editor.gpu.held_version();
        let log = attach_log(&mut editor);
        for tick in [0.2, 0.3, 0.45] {
            let _ = slide(&mut editor, ACTION, FIELD, tick);
            let revision = editor.session.draft.as_ref().unwrap().draft_revision;
            let surfaces = editor.surfaces();
            let plan = surfaces.gpu.expect("the plan is drawn");
            assert_eq!(plan.region, None, "{value}%: a whole frame's plan");
            assert_eq!(Some(plan.boundary.version()), version);
            assert_eq!(surfaces.gpu_tag, Some(revision), "tagged with its tick");
            assert!(!surfaces.gpu_hold);
            assert_eq!(editor.gpu_plan_fallback(), None);
            assert_eq!(
                editor.workspace.status.fallback, None,
                "{value}%: nothing is said of the zoom"
            );
        }
        let records = logged(&mut editor, &log);
        assert_eq!(jobs(&records), 0, "{value}%: no preview job per tick");
        let ticks = events(&records, "gpu_preview_tick");
        assert_eq!(ticks.len(), 3);
        assert!(ticks.iter().all(|tick| tick["path"] == "gpu"), "{value}%");
        assert_eq!(editor.gpu.ticks(), (3, 1, 1), "{value}%");
        // A pan moves the view over the proxy, which stays as it is: the next tick draws from the
        // same boundary and asks for nothing.
        let (x, y) = editor.view_state.local_pan;
        let _ = editor.update(Message::View(ViewMessage::Panned(x + 120.0, y + 40.0)));
        assert_eq!(editor.proxy_bounds(), Some(bounds), "{value}%");
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, ACTION, FIELD, 0.5);
        let records = logged(&mut editor, &log);
        assert!(
            events(&records, "gpu_boundary_released").is_empty(),
            "{value}%: the pan keeps the boundary"
        );
        assert_eq!(jobs(&records), 0, "{value}%");
        assert_eq!(editor.gpu.ticks(), (4, 1, 1), "{value}%");
        assert_eq!(editor.gpu.held_version(), version);
        // The release commits, and the committed frame is the view's proxy again.
        let log = attach_log(&mut editor);
        let _ = let_go(&mut editor, ACTION, FIELD);
        assert!(run_commit(&mut editor));
        deliver_until(&mut editor, "the committed frame", |editor| {
            !editor.gpu.has_drag() && !editor.presentation.queue.is_busy()
        });
        let records = logged(&mut editor, &log);
        assert!(events(&records, "gpu_boundary_released").is_empty());
        assert!(
            events(&records, "gpu_boundary").is_empty(),
            "{value}%: the committed stack's job asks for no other boundary"
        );
        assert!(
            events(&records, "gpu_boundary_resident")
                .iter()
                .any(|event| event["why"] == "draft-ended" && event["version"] == json!(version)),
            "{value}%: {records:?}"
        );
        let resident = &editor.gpu.summary()["resident"];
        assert_eq!(resident["version"], json!(version));
        assert_eq!(
            resident["proxy"]["bounds"],
            json!([bounds.width, bounds.height])
        );
        // At rest the committed stack's own view plan is drawn in place of the CPU frame, over
        // the boundary the drag held.
        let surfaces = editor.surfaces();
        assert!(
            surfaces.gpu.is_some() && !surfaces.gpu_hold,
            "{value}%: the committed stack's view plan drawn at rest"
        );
        assert_eq!(surfaces.gpu.map(|plan| plan.boundary.version()), version);
        // The committed stack's job at the view's bounds: its resident plan is the proxy's, and so
        // is every plan of its warm list.
        let refreshed = crate::app::tasks::refresh(
            &editor.owner,
            editor.client,
            asset.clone(),
            crate::app::tasks::Scope::Open,
            Some(bounds),
        )
        .unwrap();
        let key = refreshed
            .job
            .gpu_rest
            .as_ref()
            .and_then(|rest| rest.view.boundary.as_ref())
            .map(|request| request.key.clone())
            .expect("the resident boundary's request");
        let proxy = key.plan().expect("a proxy");
        assert_eq!(proxy.bounds, bounds, "{value}%");
        assert_eq!(
            (u64::from(proxy.width), u64::from(proxy.height)),
            (width, height),
            "{value}%"
        );
        let warm = refreshed.job.gpu_warm.expect("a warm list");
        assert!(
            !warm.plans.is_empty()
                && warm.plans.iter().all(|plan| plan.boundary.stage
                    == luxforge_core::Stage {
                        width: proxy.width,
                        height: proxy.height
                    }),
            "{value}%: every warmed plan addresses the view's proxy"
        );
        // The next drag at this zoom starts from the resident boundary.
        surface_ready(&mut editor);
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, ACTION, FIELD, 0.3);
        let records = logged(&mut editor, &log);
        assert_eq!(jobs(&records), 0, "{value}%: the first tick needs no job");
        assert_eq!(
            editor.gpu.ticks(),
            (1, 0, 0),
            "{value}%: and asks for nothing"
        );
        let _ = editor.update(Message::Draft(DraftMessage::Cancel));
        finish(editor, catalog);
    }
}

/// A zoom from one percentage below 100% to another changes the proxy, so the next drag derives
/// that proxy's boundary once, letting the other go, and then draws on the GPU.
#[test]
fn gpu_preview_each_view_below_100_percent_holds_its_own_proxys_boundary() {
    let catalog = catalog("below-zooms");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let mut held = Vec::new();
    for value in [50.0, 33.0] {
        let bounds = zoomed_out(&mut editor, value);
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, ACTION, FIELD, 0.1);
        assert!(editor.gpu.holds_boundary(), "derived at the tick");
        surface_ready(&mut editor);
        let _ = slide(&mut editor, ACTION, FIELD, 0.2);
        let records = logged(&mut editor, &log);
        assert_eq!(
            editor.gpu.ticks(),
            (1, 1, 1),
            "{value}%: one boundary derived, then the GPU"
        );
        let released: Vec<&Value> = events(&records, "gpu_boundary_released")
            .into_iter()
            .filter(|event| event["why"] == "key-changed")
            .collect();
        assert_eq!(
            released.len(),
            1,
            "{value}%: the other view's boundary goes, Fit's resident one first"
        );
        assert_eq!(
            editor.gpu.summary()["drag"]["boundary"]["proxy"]["bounds"],
            json!([bounds.width, bounds.height])
        );
        held.push(editor.gpu.held_version());
        let _ = editor.update(Message::Draft(DraftMessage::Cancel));
        deliver_until(&mut editor, "the frame read back", |editor| {
            !editor.gpu.has_drag() && !editor.presentation.queue.is_busy()
        });
    }
    assert_ne!(held[0], held[1], "each proxy its own boundary");
    finish(editor, catalog);
}

/// A tick drawn on the GPU puts the gesture's newest frame on screen as a CPU frame would: an
/// evidence step waiting for the drained slider's frame settles on it, and the capture then waits
/// for the surface's draw of that tick.
#[test]
fn gpu_preview_a_gpu_tick_settles_the_slider_step_waiting_for_it() {
    let catalog = catalog("settle");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    deliver_until(&mut editor, "the boundary", |editor| {
        editor.gpu.holds_boundary()
    });
    surface_ready(&mut editor);
    editor.evidence = Some(crate::app::testing::scripted_evidence("[]"));
    editor.await_step(evidence::Settle::SliderDraft);
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "the tick was drawn on the GPU");
    assert_eq!(editor.gpu.ticks().0, 1);
    assert!(
        editor.evidence.as_ref().unwrap().awaiting.is_none(),
        "the step settled on the GPU tick"
    );
    let settled = events(&records, "script_step_settled");
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0]["waited_for"], "slider_draft");
    editor.evidence = None;
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// A first tick that leaves the photograph's pixels as they are reuses the frame on screen and
/// asks the worker for nothing, and needs nothing: the committed stack's own job derived the
/// boundary every gesture over this source and view starts from, which is held before the drag
/// begins, so the drag draws on the GPU as soon as the surface has evaluated it.
#[test]
fn gpu_preview_a_tick_that_changes_no_pixel_starts_from_the_resident_boundary() {
    let catalog = catalog("unchanged");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    let _ = let_go(&mut editor, ACTION, FIELD);
    assert!(run_commit(&mut editor));
    deliver_until(&mut editor, "the committed frame", |editor| {
        !editor.gpu.has_drag() && !editor.presentation.queue.is_busy()
    });
    assert!(
        editor.gpu.holds_boundary(),
        "the committed stack's job derived the resident boundary"
    );
    // A new drag whose first value is the one committed: the same pixels.
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "the frame on screen answers it");
    assert_eq!(editor.gpu.ticks().2, 0, "no boundary is derived");
    surface_ready(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.2);
    assert_eq!(editor.gpu.ticks().0, 1, "the next tick is drawn on the GPU");
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// Commit `field` at `value` with a released slider, and wait for the committed frame.
pub(super) fn commit(editor: &mut Editor, action: &str, field: &str, value: f64) {
    let _ = slide(editor, action, field, value);
    let _ = let_go(editor, action, field);
    assert!(run_commit(editor));
    deliver_until(editor, "the committed frame", |editor| {
        !editor.gpu.has_drag() && !editor.presentation.queue.is_busy()
    });
}

/// A Presence drag, and a Basic drag under Presence, at Fit: each opens with one CPU tick, until
/// the surface has evaluated its plan, then draws every tick on the GPU from a plan holding
/// Presence's spatial step, with no preview job. Each reads Dehaze's light from its light link over
/// the source: the Presence drag the light at rest, the Basic drag, which changes the light's
/// input, one computed every tick through its drafted exposure.
#[test]
fn gpu_preview_presence_drags_draw_on_the_gpu_with_no_job_per_tick() {
    let catalog = catalog("presence");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    commit(&mut editor, PRESENCE, "dehaze", 40.0);
    gpu_drag(
        &mut editor,
        PRESENCE,
        "clarity",
        &[20.0, 30.0, 45.0, 60.0, 75.0],
        &["source"],
    );
    gpu_drag(
        &mut editor,
        ACTION,
        FIELD,
        &[0.1, 0.2, 0.3, 0.45, 0.6],
        &["source"],
    );
    finish(editor, catalog);
}

/// One drag drawn on the GPU through a plan holding Presence's spatial step, then committed: its
/// first tick holds the boundary and the frame on screen, with no job, and once the surface has
/// evaluated the plan every later tick is drawn on the GPU with no preview job, each light the
/// plan reads computed as `lights` says, in order: from the source, or by its stand-in with the
/// spatial layers before it left out. Answers the last tick's plan.
fn gpu_drag(
    editor: &mut Editor,
    action: &str,
    field: &str,
    values: &[f64],
    lights: &[&str],
) -> luxforge_gpu::GpuPlan {
    editor.gpu.surface = Some(SurfaceReport::default());
    let log = attach_log(editor);
    let _ = slide(editor, action, field, values[0]);
    assert!(editor.gpu.holds_boundary(), "{field}: the boundary is held");
    let records = logged(editor, &log);
    assert_eq!(
        jobs(&records),
        0,
        "{field}: the first tick holds the frame until the surface evaluates the plan"
    );
    surface_ready(editor);
    let log = attach_log(editor);
    for value in &values[1..] {
        let _ = slide(editor, action, field, *value);
        let revision = editor.session.draft.as_ref().unwrap().draft_revision;
        let surfaces = editor.surfaces();
        assert!(surfaces.gpu.is_some(), "{field}: the plan is drawn");
        assert_eq!(
            surfaces.gpu_tag,
            Some(revision),
            "{field}: tagged with its tick"
        );
    }
    let records = logged(editor, &log);
    assert_eq!(jobs(&records), 0, "{field}: no preview job per tick");
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks.len(), values.len() - 1, "{field}");
    assert!(ticks.iter().all(|tick| tick["path"] == "gpu"), "{field}");
    let (plan, _) = editor.gpu.surface_plan().expect("a plan");
    let plan = plan.clone();
    assert!(
        plan.steps
            .iter()
            .any(|step| matches!(step, luxforge_gpu::GpuStep::Spatial(_))),
        "{field}: Presence is in the plan"
    );
    let computed: Vec<Value> = editor.gpu.summary()["drag"]["lights"]
        .as_array()
        .expect("the plan's lights")
        .iter()
        .map(|light| light["computed"].clone())
        .collect();
    assert_eq!(
        computed,
        json!(lights).as_array().unwrap().clone(),
        "{field}: the lights"
    );
    let _ = let_go(editor, action, field);
    assert!(run_commit(editor));
    deliver_until(editor, "the committed frame", |editor| {
        !editor.gpu.has_drag() && !editor.presentation.queue.is_busy()
    });
    plan
}

/// While a clipping overlay is shown, which is derived from the CPU's frames, a drag is still drawn
/// on the GPU, its plan marking its own clipped pixels in the overlay's colours by the quantizer's
/// thresholds; the marks follow the overlay's classes, and its warm sequences carry them.
#[test]
fn gpu_preview_a_drag_with_clipping_shown_draws_its_own_marks() {
    use luxforge_gpu::GpuStep;
    let catalog = catalog("clipping");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.session.workspace.clip_highlights = true;
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    deliver_until(&mut editor, "the boundary", |editor| {
        editor.gpu.holds_boundary()
    });
    surface_ready(&mut editor);
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "drawn on the GPU");
    assert_eq!(editor.gpu_plan_fallback(), None);
    let marks = |editor: &Editor| match editor.surfaces().gpu.and_then(|plan| plan.steps.last()) {
        Some(GpuStep::Clipping(marks)) => Some(*marks),
        _ => None,
    };
    let shown = marks(&editor).expect("the plan's last step marks clipping");
    assert_eq!((shown.shadows, shown.highlights), (false, true));
    let palette = super::overlay::palette();
    assert_eq!(shown.palette, [palette[1], palette[2], palette[3]]);
    // Both classes, then none: the next tick's plan follows.
    editor.session.workspace.clip_shadows = true;
    let _ = slide(&mut editor, ACTION, FIELD, 0.35);
    let shown = marks(&editor).expect("marks");
    assert_eq!((shown.shadows, shown.highlights), (true, true));
    editor.session.workspace.clip_shadows = false;
    editor.session.workspace.clip_highlights = false;
    let _ = slide(&mut editor, ACTION, FIELD, 0.4);
    assert!(marks(&editor).is_none(), "no overlay, no marks");
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// Another client's commit during a GPU-drawn drag conflicts the draft, and the photograph is then
/// the new entry's CPU frame: the plans the drag drew were planned over the entry before, so none
/// is handed to the surface until a tick plans over the current entry, as Reapply's does.
#[test]
fn gpu_preview_a_commit_elsewhere_withdraws_the_drags_plan_until_it_plans_again() {
    use luxforge_testkit::client::{call, mutation, request_id};
    let catalog = catalog("elsewhere");
    let (mut editor, asset, client) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    deliver_until(&mut editor, "the boundary", |editor| {
        editor.gpu.holds_boundary()
    });
    surface_ready(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.5);
    assert!(
        editor.surfaces().gpu.is_some(),
        "the drag is drawn on the GPU"
    );

    // Another client turns the photograph, which this desktop's poll reads back.
    let agent = editor.owner.register();
    let revision = editor.document.state.as_ref().unwrap().revision;
    call(
        &editor.owner,
        agent,
        "edit.transform",
        json!({
            "asset_id": asset,
            "transform": "rotate-right",
            "mutation": mutation(revision, &request_id("agent"), "agent"),
        }),
    )
    .expect("the agent's commit");
    let own = editor.sync.own_requests.iter().cloned().collect::<Vec<_>>();
    let polled = tasks::sync_now(
        &editor.owner,
        client,
        Some((asset.clone(), revision)),
        editor.sync.sequence,
        &own,
        editor.proxy_bounds(),
    )
    .expect("the poll answers");
    let _ = editor.update(Message::Sync(SyncMessage::Synced(Ok(polled))));
    assert!(
        editor
            .core_gesture()
            .expect("the draft is kept")
            .draft
            .conflicted,
        "the commit conflicts the draft"
    );
    assert!(
        editor.surfaces().gpu.is_none(),
        "a plan made over the entry before is not drawn over the new one"
    );

    // Reapply plans over the new entry, and its tick is drawn on the GPU again.
    let _ = editor.update(Message::Draft(DraftMessage::Reapply));
    let draft = &editor.core_gesture().expect("the rebased draft").draft;
    assert!(!draft.conflicted);
    deliver_until(&mut editor, "the reapplied tick's plan", |editor| {
        editor.surfaces().gpu.is_some() || !editor.presentation.queue.is_busy()
    });
    if !editor.gpu.holds_boundary() {
        deliver_until(&mut editor, "the boundary", |editor| {
            editor.gpu.holds_boundary()
        });
        surface_ready(&mut editor);
        let _ = slide(&mut editor, ACTION, FIELD, 0.6);
    }
    let surfaces = editor.surfaces();
    let revision = editor.session.draft.as_ref().unwrap().draft_revision;
    assert!(surfaces.gpu.is_some(), "the rebased draft is drawn again");
    assert_eq!(surfaces.gpu_tag, Some(revision));
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// The compile cost of each program sequence a Fit drag of the colour modules draws, measured on
/// this host's adapter through the stage's own compile (`naga` checks, backend translation and the
/// driver's pipeline). A functional measurement for the design's choice of one pipeline per
/// sequence, not a timing gate: run it on purpose, with `--ignored --nocapture`, and record the
/// build profile and host beside its figures. Each sequence is compiled first in a new process's
/// order, then again, which the driver's own shader cache may serve.
#[test]
#[ignore = "a measurement, run on purpose"]
fn gpu_preview_compile_cost_per_sequence() {
    use luxforge_core::{GpuPlanRequest, Layer, ModuleRegistry, Recipe, Stage, gpu_plan};
    let test = "gpu_preview_compile_cost_per_sequence";
    let Some(qualifier) = super::gpu_qualification::headless(test) else {
        return;
    };
    let registry = ModuleRegistry::builtin();
    let basic = || Layer::new(luxforge_core::BASIC_EFFECT, json!({"exposure": 0.5}));
    let curve = || {
        Layer::new(
            "luxforge.curve.tone",
            json!({"luminance": [[0.0, 0.0], [0.4, 0.5], [1.0, 1.0]]}),
        )
    };
    let mixer = || Layer::new(luxforge_core::MIXER_EFFECT, json!({"red-hue": 20.0}));
    let vignette = || Layer::new(luxforge_core::VIGNETTE_EFFECT, json!({"amount": -30.0}));
    let stage = Stage {
        width: 1600,
        height: 1067,
    };
    let full = Stage {
        width: 6000,
        height: 4000,
    };
    let cases: [(&str, Vec<Layer>, usize); 6] = [
        ("Basic", vec![basic()], 0),
        ("Tone curve", vec![basic(), curve()], 1),
        ("Mixer", vec![basic(), curve(), mixer()], 2),
        ("Vignette", vec![basic(), vignette()], 1),
        (
            "Basic under a curve and a mixer",
            vec![basic(), curve(), mixer()],
            0,
        ),
        (
            "Basic under every colour module",
            vec![basic(), curve(), mixer(), vignette()],
            0,
        ),
    ];
    eprintln!("{test}: adapter {}", qualifier.adapter());
    for (what, layers, boundary) in cases {
        let recipe = Recipe {
            format: luxforge_core::RECIPE_FORMAT,
            layers,
            ..Recipe::default()
        };
        let request = GpuPlanRequest::fit(boundary, stage, full).drafted(boundary);
        let plan = match gpu_plan(&registry, &recipe, request).unwrap() {
            luxforge_core::GpuAnswer::Plan(plan) => plan,
            luxforge_core::GpuAnswer::Fallback(reason) => panic!("{what}: {reason}"),
        };
        let steps = super::gpu_plan::plan_steps(&plan).expect("a sequence the surface runs");
        let first = qualifier.compile_time(&steps).expect("it compiles");
        let again = qualifier.compile_time(&steps).expect("it compiles");
        eprintln!(
            "{test}: {what}: {} steps, first {:.2} ms, again {:.2} ms",
            steps.len(),
            first.as_secs_f64() * 1000.0,
            again.as_secs_f64() * 1000.0
        );
    }
}

/// The compile cost of the spatial sequences the editor compiles around a Presence layer, on a
/// cold shader cache: a Presence drag's own first, then drags of the layers before it and a Detail
/// drag with Presence after it, in one process, as the editor's warm lists compile them, so a
/// sequence finds the pass pipelines an earlier one created. Every kernel and apply of the spatial
/// programs opens with a test of its words against this process's own constant, which no word
/// holds: the code the driver compiles is new to its shader cache in every process, where a comment
/// would not reach it at all. `LUXFORGE_COMPILE_CONSTANT` names the constant instead, so a second
/// run with an earlier run's constant measures the same sequences on a warm cache. A functional
/// measurement, not a timing gate: run it on purpose, with `--ignored --nocapture`, and record the
/// build profile, host and load beside its figures.
#[test]
#[ignore = "a measurement, run on purpose"]
fn gpu_preview_spatial_compile_cost_on_a_cold_cache() {
    use luxforge_core::{
        DETAIL_EFFECT, GpuPlanRequest, Layer, ModuleRegistry, PRESENCE_EFFECT, Recipe, Stage,
        gpu_plan,
    };
    use luxforge_gpu::GpuStep;
    let test = "gpu_preview_spatial_compile_cost_on_a_cold_cache";
    let Some(qualifier) = super::gpu_qualification::headless(test) else {
        return;
    };
    let registry = ModuleRegistry::builtin();
    let clock = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after the epoch")
        .as_nanos() as u32;
    let nonce = std::env::var("LUXFORGE_COMPILE_CONSTANT")
        .ok()
        .and_then(|constant| constant.parse::<u32>().ok())
        .unwrap_or((clock ^ std::process::id().rotate_left(16)) | 0x8000_0000);
    let cold = |source: &str| {
        source
            .replace(
                "words: u32, block: u32) {",
                &format!("words: u32, block: u32) {{\n    if words == {nonce}u {{ return; }}"),
            )
            .replace(
                "planes: u32) -> vec3<f32> {",
                &format!(
                    "planes: u32) -> vec3<f32> {{\n    if words == {nonce}u {{ return rgb; }}"
                ),
            )
    };
    let basic = || Layer::new(luxforge_core::BASIC_EFFECT, json!({"exposure": 0.5}));
    let curve = || {
        Layer::new(
            "luxforge.curve.tone",
            json!({"luminance": [[0.0, 0.0], [0.4, 0.5], [1.0, 1.0]]}),
        )
    };
    let mixer = || Layer::new(luxforge_core::MIXER_EFFECT, json!({"red-hue": 20.0}));
    let dehaze = || Layer::new(PRESENCE_EFFECT, json!({"dehaze": 25}));
    let presence = || {
        Layer::new(
            PRESENCE_EFFECT,
            json!({"texture": 40, "clarity": 30, "dehaze": 25}),
        )
    };
    let detail = || {
        Layer::new(
            DETAIL_EFFECT,
            json!({"luminance": 40, "colour": 40, "sharpening": 50, "radius": 1.0}),
        )
    };
    let stage = Stage {
        width: 1600,
        height: 1067,
    };
    let full = Stage {
        width: 6000,
        height: 4000,
    };
    let cases: [(&str, Vec<Layer>, usize); 7] = [
        ("A Presence drag", vec![presence()], 0),
        (
            "Basic under Presence, Dehaze alone",
            vec![basic(), dehaze()],
            0,
        ),
        (
            "Basic under Presence, all three",
            vec![basic(), presence()],
            0,
        ),
        (
            "The curve under Presence, all three",
            vec![basic(), curve(), presence()],
            1,
        ),
        (
            "The mixer under Presence, all three",
            vec![basic(), curve(), mixer(), presence()],
            2,
        ),
        (
            "A Detail drag, Presence after it",
            vec![detail(), presence()],
            0,
        ),
        (
            "Basic under Detail and Presence",
            vec![basic(), detail(), presence()],
            0,
        ),
    ];
    eprintln!("{test}: adapter {}, constant {nonce}", qualifier.adapter());
    let mut total = std::time::Duration::ZERO;
    for (what, layers, drafted) in cases {
        let recipe = Recipe {
            format: luxforge_core::RECIPE_FORMAT,
            layers,
            ..Recipe::default()
        };
        let request = GpuPlanRequest::fit(drafted, stage, full).drafted(drafted);
        let plan = match gpu_plan(&registry, &recipe, request).unwrap() {
            luxforge_core::GpuAnswer::Plan(plan) => plan,
            luxforge_core::GpuAnswer::Fallback(reason) => panic!("{what}: {reason}"),
        };
        let mut steps = super::gpu_plan::plan_steps(&plan).expect("a sequence the surface runs");
        let mut passes = 0;
        for step in &mut steps {
            if let GpuStep::Spatial(spatial) = step {
                spatial.program.source = std::borrow::Cow::Owned(cold(&spatial.program.source));
                passes += spatial.passes.len();
            }
        }
        let before = qualifier.pass_pipelines_created();
        let time = qualifier.compile_time(&steps).expect("it compiles");
        total += time;
        eprintln!(
            "{test}: {what}: {} steps, {passes} passes, {} new pass pipelines, {:.1} ms",
            steps.len(),
            qualifier.pass_pipelines_created() - before,
            time.as_secs_f64() * 1000.0
        );
    }
    eprintln!(
        "{test}: every sequence: {} pass pipelines, {:.1} ms",
        qualifier.pass_pipelines_created(),
        total.as_secs_f64() * 1000.0
    );
}

/// The visible region of the 480 × 320 photograph at 400%, which the window shows only part of.
pub(super) fn zoomed(editor: &mut Editor) -> luxforge_core::Region {
    deliver_until(editor, "the first frame", |editor| {
        editor.presentation.dimensions.is_some() && !editor.presentation.queue.is_busy()
    });
    editor.session.preview.view.zoom = luxforge_core::Zoom::Percent { value: 400.0 };
    let stage = editor.presentation.dimensions.expect("the photo's stage");
    let wanted = editor.desired_view_for(stage).expect("a visible region");
    assert!(
        wanted.width < stage.0 && wanted.height < stage.1,
        "the view shows part of the photo: {wanted:?} of {stage:?}"
    );
    wanted
}

/// The held boundary's region, as the drag's evidence names it.
fn held_region(editor: &Editor) -> Value {
    editor.gpu.summary()["drag"]["boundary"]["region"].clone()
}

fn corners(rect: luxforge_core::Region) -> Value {
    json!([rect.x0, rect.y0, rect.width, rect.height])
}

/// A drag at a percentage zoom of 100% or more is drawn over the visible region at full scale: its
/// first tick derives the region's boundary, a window of the source cut at full scale, and holds
/// the frame on screen until the surface has evaluated it; from then on every tick is
/// drawn on the GPU with no preview job — no tick's, and no region job for the view, which the GPU
/// frame holds — and the plan handed to the surface draws that region of the stage.
#[test]
fn gpu_preview_a_percentage_drag_draws_its_region_with_no_job_per_tick() {
    let catalog = catalog("region");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let wanted = zoomed(&mut editor);
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0);
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks[0]["path"], "held");
    assert_eq!(ticks[0]["reason"], "surface-pending");
    assert!(!editor.view_plan.dirty, "the tick planned the view");
    let derived = events(&records, "gpu_boundary");
    assert_eq!(
        derived.len(),
        1,
        "the region's boundary derived at the tick"
    );
    assert_eq!(derived[0]["derived"], "cut");
    assert_eq!(held_region(&editor), corners(wanted));
    assert_eq!(editor.gpu.summary()["drag"]["zoom"], 400.0);
    surface_ready(&mut editor);
    let log = attach_log(&mut editor);
    for value in [0.2, 0.3, 0.45] {
        let _ = slide(&mut editor, ACTION, FIELD, value);
        let revision = editor.session.draft.as_ref().unwrap().draft_revision;
        let surfaces = editor.surfaces();
        let plan = surfaces.gpu.expect("the region's plan is drawn");
        let region = plan.region.expect("a region plan");
        assert_eq!(
            region.rect,
            [wanted.x0, wanted.y0, wanted.x1(), wanted.y1()]
        );
        assert_eq!(region.stage, editor.presentation.dimensions.unwrap());
        assert_eq!(surfaces.gpu_tag, Some(revision), "tagged with its tick");
        assert!(!surfaces.gpu_hold);
        assert!(
            editor.gpu_draws_view(wanted),
            "the GPU frame holds the view"
        );
        // The tick's view motion plans no region job: the GPU frame answers the view.
        assert!(!editor.view_plan.in_flight, "no region job for the view");
        assert!(!editor.view_plan.dirty);
    }
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "no preview job per tick");
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks.len(), 3);
    assert!(ticks.iter().all(|tick| tick["path"] == "gpu"));
    assert_eq!(editor.gpu.ticks(), (3, 1, 1));
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// A pan during a GPU-drawn drag at a percentage zoom to where the held region does not reach
/// withdraws the plan at once, so the surface draws the CPU's frames and never the GPU frame of one
/// region beside them; the next tick derives the new region's boundary and hands the surface its
/// plan, holding the frame on screen until the surface has evaluated it, and then draws the new
/// region on the GPU.
#[test]
fn gpu_preview_a_pan_past_the_held_region_draws_the_cpu_frame_until_the_new_boundary() {
    let catalog = catalog("pan");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let first = zoomed(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    assert!(editor.gpu.holds_boundary(), "derived at the tick");
    surface_ready(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.2);
    assert!(editor.surfaces().gpu.is_some(), "drawn on the GPU");
    let version = editor.gpu.held_version();
    // Pan to the photograph's far corner, which the held region does not reach.
    let _ = editor.update(Message::View(ViewMessage::Panned(1400.0, 900.0)));
    let stage = editor.presentation.dimensions.unwrap();
    let second = editor.desired_view_for(stage).expect("a visible region");
    assert!(!super::preview::contains_region(first, second));
    assert!(
        editor.surfaces().gpu.is_none(),
        "the plan is withdrawn the moment the view leaves its region"
    );
    assert!(!editor.gpu_draws_view(second));
    // The next tick plans the new region: the old boundary goes and the new one is derived.
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    let records = logged(&mut editor, &log);
    let released = events(&records, "gpu_boundary_released");
    assert_eq!(released.len(), 1);
    assert_eq!(released[0]["why"], "key-changed");
    assert_eq!(released[0]["version"], json!(version));
    assert_eq!(jobs(&records), 0, "the tick holds the frame on screen");
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks[0]["path"], "held");
    assert_eq!(ticks[0]["reason"], "surface-pending");
    assert_eq!(held_region(&editor), corners(second));
    let plan = editor
        .surfaces()
        .gpu
        .expect("the new region's plan, handed at once");
    assert_ne!(Some(plan.boundary.version()), version);
    assert!(
        !editor.gpu_draws_view(second),
        "the CPU's frames answer the view until the surface has evaluated it"
    );
    surface_ready(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.4);
    let plan = editor.surfaces().gpu.expect("the new region's plan");
    assert_eq!(
        plan.region.map(|region| region.rect),
        Some([second.x0, second.y0, second.x1(), second.y1()])
    );
    assert!(editor.gpu_draws_view(second));
    assert_eq!(editor.gpu.ticks().2, 2, "one boundary derived a region");
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// A region whose boundary and frame, beside the source the surface holds, would pass the
/// GPU-preview budget asks for no boundary: every tick has the reference draw its frame, one in
/// flight at a time and the newest tick's next, naming the budget, and the drag's evidence carries
/// the bytes and the budget they pass.
#[test]
fn gpu_preview_a_region_over_the_budget_keeps_the_cpu_path_and_names_it() {
    let catalog = catalog("budget");
    let (mut editor, _, _) = real_photo(&catalog);
    let wanted = zoomed(&mut editor);
    // A Basic layer's boundary is the region itself, with no tail and no plane: on a JPEG eight
    // bytes a texel. The frame takes four a texel of the bucket the CPU's region picture of it
    // reserves, the region and two more each way in steps of 64, and its 96-byte uniform.
    let bucket = |side: u32| u64::from((side + 2).next_multiple_of(64));
    let needed = u64::from(wanted.width) * u64::from(wanted.height) * 8
        + bucket(wanted.width) * bucket(wanted.height) * 4
        + 96;
    // The budget holds the source the surface holds too.
    let source = editor.gpu.source().map_or(0, |source| source.bytes());
    editor.gpu.budget = Some(source + needed - 1);
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    let _ = slide(&mut editor, ACTION, FIELD, 0.2);
    let records = logged(&mut editor, &log);
    assert_eq!(
        jobs(&records),
        1,
        "the first tick's reference frame; the second waits for it"
    );
    assert!(editor.drag_frame_waiting());
    let log = attach_log(&mut editor);
    deliver_until(&mut editor, "the newest tick's frame", |editor| {
        !editor.drag_frame_waiting()
            && !editor.presentation.queue.is_busy()
            && !editor.presentation.queue.ready()
    });
    let later = logged(&mut editor, &log);
    assert_eq!(jobs(&later), 1, "the newest tick's frame follows");
    let ticks: Vec<_> = events(&records, "gpu_preview_tick")
        .into_iter()
        .chain(events(&later, "gpu_preview_tick"))
        .collect();
    assert!(
        ticks
            .iter()
            .all(|tick| tick["path"] == "cpu" && tick["reason"] == "budget-exceeded"),
        "{ticks:?}"
    );
    assert_eq!(editor.gpu.ticks().2, 0, "no boundary is derived");
    assert_eq!(
        editor.gpu.summary()["drag"]["over_budget"],
        json!({"requested": needed, "budget": needed - 1})
    );
    assert_eq!(editor.gpu_plan_fallback(), Some("budget-exceeded".into()));
    assert!(editor.surfaces().gpu.is_none());
    // Within the budget the same region is drawn on the GPU.
    editor.gpu.budget = Some(source + needed);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    assert_eq!(editor.gpu.ticks().2, 1, "the boundary is asked for");
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// At a percentage zoom a Presence drag is drawn in its GPU shape, every unit, while that slot
/// fits the budget; when it does not but the CPU's shape does, in the CPU's shape, the units its
/// values need, from the same held boundary; and when neither fits it takes the CPU path naming the
/// budget with the least it would take, the CPU shape's.
#[test]
fn gpu_preview_a_percentage_spatial_drag_draws_the_shape_the_budget_holds() {
    let catalog = catalog("shape");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    zoomed(&mut editor);
    let shape = |editor: &Editor| editor.gpu.summary()["drag"]["shape"].clone();
    let applies = |editor: &Editor| {
        editor.surfaces().gpu.and_then(|plan| {
            plan.steps.iter().find_map(|step| match step {
                luxforge_gpu::GpuStep::Spatial(spatial) => Some(spatial.applies.len()),
                _ => None,
            })
        })
    };
    // Neither shape fits.
    editor.gpu.budget = Some(1);
    let _ = slide(&mut editor, PRESENCE, "clarity", 20.0);
    let (_, cpu) = editor.gpu.region_charge().expect("a region plan");
    let summary = editor.gpu.summary();
    assert_eq!(summary["drag"]["reason"], "budget-exceeded");
    assert_eq!(shape(&editor), "cpu");
    assert_eq!(summary["drag"]["over_budget"]["requested"], json!(cpu));
    assert_eq!(editor.gpu.ticks().2, 0, "no boundary is derived");
    // The budget holds the GPU shape.
    editor.gpu.budget = Some(u64::MAX);
    let _ = slide(&mut editor, PRESENCE, "clarity", 25.0);
    assert_eq!(shape(&editor), "gpu");
    let (_, gpu) = editor.gpu.region_charge().expect("a region plan");
    assert!(
        cpu < gpu,
        "the CPU shape takes {cpu} B, the GPU shape {gpu} B"
    );
    assert_eq!(editor.gpu.ticks().2, 1, "the boundary is asked for");
    deliver_until(&mut editor, "the region's boundary", |editor| {
        editor.gpu.holds_boundary()
    });
    surface_ready(&mut editor);
    let version = editor.gpu.held_version();
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, PRESENCE, "clarity", 30.0);
    assert_eq!(applies(&editor), Some(3), "Dehaze, Texture and Clarity");
    // Only the CPU's shape fits, beside the source: Clarity alone, over the same boundary.
    let source = editor.gpu.source().map_or(0, |source| source.bytes());
    editor.gpu.budget = Some(source + cpu);
    let _ = slide(&mut editor, PRESENCE, "clarity", 35.0);
    assert_eq!(shape(&editor), "cpu");
    assert_eq!(applies(&editor), Some(1), "Clarity alone");
    assert_eq!(editor.gpu.held_version(), version, "the same boundary");
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "no preview job per tick");
    let ticks = events(&records, "gpu_preview_tick");
    assert!(ticks.iter().all(|tick| tick["path"] == "gpu"), "{ticks:?}");
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// A Detail drag with Presence in the stack, at Fit: the plan chains Detail's operation and
/// Presence's from the Detail layer, and once the boundary is held every tick is drawn on the GPU
/// with no preview job, reading the light the stack it started from draws with, which no Detail
/// layer reads.
/// A colour drag over Detail with perspective and a straightened crop after it — every colour layer
/// the host places after Detail and before the geometry, which the CPU runs in Detail's own
/// segment between its operation and the tail's resample — is drawn on the GPU at Fit with no
/// preview job per tick: the colour runs on Detail's output at the source's stage, then the tail.
#[test]
fn gpu_preview_a_colour_drag_between_detail_and_a_resample_draws_on_the_gpu() {
    let catalog = catalog("detail-geometry");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/geometry/z6-24-70-35mm-grid.jpg");
    let (mut editor, asset, client) = super::testing::real_photo_at(&catalog, &fixture);
    editor.gpu.surface = Some(SurfaceReport::default());
    commit(&mut editor, "set-detail", "sharpening", 40.0);
    commit(&mut editor, "set-perspective", "horizontal", 25.0);
    let parameters = serde_json::Map::from_iter([
        ("aspect".to_owned(), json!("original")),
        ("angle".to_owned(), json!(3.0)),
    ]);
    let request = editor
        .request_for_preset("crop-fit", None, Some(&parameters))
        .expect("a crop request");
    super::tasks::call(
        &editor.owner,
        client,
        request["method"].as_str().unwrap(),
        request["params"].clone(),
    )
    .expect("the straightened crop commits");
    let refreshed = super::tasks::refresh(
        &editor.owner,
        editor.client,
        asset,
        super::tasks::Scope::Elsewhere,
        None,
    )
    .unwrap();
    let _ = editor.update(Message::Sync(SyncMessage::Refreshed(Ok(Box::new(
        refreshed,
    )))));
    deliver_until(&mut editor, "the cropped frame", |editor| {
        !editor.gpu.has_drag() && !editor.presentation.queue.is_busy()
    });
    let effects: Vec<String> = editor
        .document
        .state
        .as_ref()
        .unwrap()
        .current_entry
        .snapshot
        .recipe
        .layers
        .iter()
        .map(|layer| layer.effect_id.clone())
        .collect();
    assert_eq!(
        effects,
        [
            luxforge_core::DETAIL_EFFECT,
            luxforge_core::PERSPECTIVE_EFFECT,
            luxforge_core::CROP_EFFECT
        ],
        "Detail, then the geometry"
    );
    editor.gpu.surface = Some(SurfaceReport::default());
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "the first tick holds the frame");
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks[0]["reason"], "surface-pending", "{ticks:?}");
    surface_ready(&mut editor);
    let log = attach_log(&mut editor);
    for value in [0.2, 0.3, 0.45, 0.6] {
        let _ = slide(&mut editor, ACTION, FIELD, value);
        assert!(editor.surfaces().gpu.is_some(), "the plan is drawn");
    }
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0, "no preview job per tick");
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks.len(), 4);
    assert!(ticks.iter().all(|tick| tick["path"] == "gpu"), "{ticks:?}");
    let (plan, _) = editor.gpu.surface_plan().expect("a plan");
    let mut kinds: Vec<&str> = plan
        .steps
        .iter()
        .map(|step| match step {
            luxforge_gpu::GpuStep::Spatial(_) => "spatial",
            luxforge_gpu::GpuStep::Geometry(_) => "geometry",
            _ => "colour",
        })
        .collect();
    kinds.dedup();
    assert_eq!(
        kinds,
        ["spatial", "colour", "geometry"],
        "Detail's operation, Basic's units on its output, then the tail"
    );
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

#[test]
fn gpu_preview_a_detail_drag_under_presence_draws_on_the_gpu() {
    let catalog = catalog("detail-presence");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    commit(&mut editor, PRESENCE, "clarity", 30.0);
    commit(&mut editor, PRESENCE, "dehaze", 20.0);
    let plan = gpu_drag(
        &mut editor,
        "set-detail",
        "sharpening",
        &[20.0, 35.0, 50.0, 65.0],
        &["source"],
    );
    let spatial = plan
        .steps
        .iter()
        .filter(|step| matches!(step, luxforge_gpu::GpuStep::Spatial(_)))
        .count();
    assert_eq!(spatial, 2, "Detail's operation, then Presence's");
    finish(editor, catalog);
}

/// At 100% a Presence drag over a committed Dehaze reads the light at rest, computed from the whole
/// stage, so it is drawn on the GPU over the visible region with no preview job per tick. A Basic
/// drag under that Presence changes the light's input and computes it every tick from the whole
/// stage over the source, drawn on the GPU over the region too; with Dehaze back at neutral a Basic
/// drag under Presence reads no light.
#[test]
fn gpu_preview_presence_drags_at_100_percent() {
    let catalog = catalog("presence-100");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    deliver_until(&mut editor, "the first frame", |editor| {
        editor.presentation.dimensions.is_some() && !editor.presentation.queue.is_busy()
    });
    // The view the owner answers with is the session's: a commit's refresh answers it again, so
    // each gesture sets it, as the zoom control does.
    let at_100 = |editor: &mut Editor| {
        editor.session.preview.view.zoom = luxforge_core::Zoom::Percent { value: 100.0 };
        let stage = editor.presentation.dimensions.expect("the photo's stage");
        editor.desired_view_for(stage).expect("a visible region")
    };
    at_100(&mut editor);
    commit(&mut editor, PRESENCE, "dehaze", 40.0);
    let wanted = at_100(&mut editor);
    let plan = gpu_drag(
        &mut editor,
        PRESENCE,
        "clarity",
        &[20.0, 30.0, 45.0],
        &["source"],
    );
    let corners = Some([wanted.x0, wanted.y0, wanted.x1(), wanted.y1()]);
    assert_eq!(
        plan.region.map(|region| region.rect),
        corners,
        "the visible region"
    );
    // Under Presence with Dehaze: the light computed every tick, over the visible region too.
    at_100(&mut editor);
    let plan = gpu_drag(&mut editor, ACTION, FIELD, &[0.1, 0.2, 0.3], &["source"]);
    assert_eq!(plan.region.map(|region| region.rect), corners);
    // Dehaze at neutral: Presence holds no global estimate.
    at_100(&mut editor);
    commit(&mut editor, PRESENCE, "dehaze", 0.0);
    at_100(&mut editor);
    let plan = gpu_drag(&mut editor, ACTION, FIELD, &[0.4, 0.5, 0.6], &[]);
    assert!(plan.region.is_some(), "a region plan");
    finish(editor, catalog);
}

/// At a percentage zoom with Dehaze behind Detail, a Presence drag reads the light at rest, which
/// reads Detail's output, and is drawn on the GPU over the visible region with no preview job per
/// tick, its plan running Detail's operation, then Presence's, from the photograph — the boundary
/// every gesture over the view starts from — the slot computing the light by its stand-in, with
/// Detail left out, until it holds the picture at rest's; and a Detail drag reads the light of the
/// stack it started from and is drawn on the GPU too
/// (`behind_detail_a_region_plan_reads_the_light_at_rest_or_its_stand_in` in the core).
#[test]
fn gpu_preview_dehaze_behind_detail_draws_its_region_on_the_gpu() {
    let catalog = catalog("dehaze-detail");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    deliver_until(&mut editor, "the first frame", |editor| {
        editor.presentation.dimensions.is_some() && !editor.presentation.queue.is_busy()
    });
    let zoomed = |editor: &mut Editor| {
        editor.session.preview.view.zoom = luxforge_core::Zoom::Percent { value: 400.0 };
        let stage = editor.presentation.dimensions.expect("the photo's stage");
        editor.desired_view_for(stage).expect("a visible region")
    };
    zoomed(&mut editor);
    commit(&mut editor, "set-detail", "sharpening", 40.0);
    zoomed(&mut editor);
    commit(&mut editor, PRESENCE, "dehaze", 40.0);
    let wanted = zoomed(&mut editor);
    let region = |plan: &luxforge_gpu::GpuPlan| plan.region.map(|region| region.rect);
    let spatial = |plan: &luxforge_gpu::GpuPlan| {
        plan.steps
            .iter()
            .filter(|step| matches!(step, luxforge_gpu::GpuStep::Spatial(_)))
            .count()
    };
    let corners = Some([wanted.x0, wanted.y0, wanted.x1(), wanted.y1()]);
    let plan = gpu_drag(
        &mut editor,
        PRESENCE,
        "clarity",
        &[20.0, 30.0, 45.0],
        &["stand-in"],
    );
    assert_eq!(region(&plan), corners, "the visible region");
    assert_eq!(
        spatial(&plan),
        2,
        "Detail's operation, then Presence's, from the photo"
    );
    zoomed(&mut editor);
    let plan = gpu_drag(
        &mut editor,
        "set-detail",
        "sharpening",
        &[50.0, 60.0, 70.0],
        &["stand-in"],
    );
    assert_eq!(region(&plan), corners, "the visible region");
    assert_eq!(spatial(&plan), 2, "Detail's operation, then Presence's");
    finish(editor, catalog);
}

/// What the surface reports of the source the desktop hands it: `version`, every row uploaded.
fn source_held(editor: &Editor) -> luxforge_gpu::SourceFigures {
    let source = editor.gpu.source().expect("a source");
    luxforge_gpu::SourceFigures {
        version: source.version(),
        bytes: source.bytes(),
        uploaded: source.bytes(),
        ready: true,
    }
}

/// The desktop hands the surfaces the photograph's source with its pixels, the preview job's own,
/// until the surface reports it holds every row; the message that report wakes lets them go, and
/// from then on the surfaces are handed it without them, so the desktop keeps no reference to the
/// pixels. Should the pipeline let the source go — a frame no surface handed it, as a gallery page
/// draws — the next job hands its pixels again under the same version, which no boundary derived
/// from it changes.
#[test]
fn gpu_preview_the_sources_pixels_are_let_go_once_the_surface_holds_them() {
    let catalog = catalog("source");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let pixels_held = |editor: &Editor| editor.gpu.summary()["source"]["pixels_held"].clone();
    assert_eq!(
        pixels_held(&editor),
        json!(true),
        "until the surface holds them"
    );
    let version = editor.gpu.source().expect("the source").version();
    assert!(
        editor
            .surfaces()
            .gpu_source
            .is_some_and(|source| source.holds_pixels() && source.version() == version)
    );
    // The surface holds every row: the message its draw wakes lets the pixels go, with no tick.
    editor.gpu.source_figures = Some(source_held(&editor));
    let log = attach_log(&mut editor);
    let _ = editor.update(Message::Preview(PreviewMessage::Poll));
    assert_eq!(pixels_held(&editor), json!(false));
    let records = logged(&mut editor, &log);
    let resident = events(&records, "gpu_source_resident");
    assert_eq!(resident.len(), 1);
    assert_eq!(resident[0]["version"], json!(version));
    let handed = editor.surfaces().gpu_source.expect("still handed");
    assert!(!handed.holds_pixels() && handed.version() == version);
    // A tick over it changes nothing of the source.
    surface_ready(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.2);
    assert_eq!(pixels_held(&editor), json!(false));
    // The pipeline let it go: the next job hands the pixels again, under the same version.
    editor.gpu.source_figures = None;
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    let records = logged(&mut editor, &log);
    let again = events(&records, "gpu_source");
    assert_eq!(again.len(), 1, "{records:?}");
    assert_eq!(again[0]["why"], "surface-let-go");
    assert_eq!(again[0]["version"], json!(version));
    assert_eq!(pixels_held(&editor), json!(true));
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// While the surface still uploads the source, a frame's rows at a time, a tick holds the frame on
/// screen naming `source-uploading`, with no job, and the plan stays handed over with the boundary
/// it derives, which the surface draws from once every row is held; the reason passes, so nothing
/// is said of it.
#[test]
fn gpu_preview_a_tick_during_the_sources_upload_names_it() {
    let catalog = catalog("uploading");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport {
        pass: None,
        ready_boundary: None,
        fallback: Some(SurfaceFallback::SourceUploading {
            uploaded: 1,
            bytes: 2,
        }),
        drawn: None,
        evaluated: None,
    });
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.2);
    let records = logged(&mut editor, &log);
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks[0]["path"], "held");
    assert_eq!(ticks[0]["reason"], "source-uploading");
    assert_eq!(jobs(&records), 0, "the tick holds the frame on screen");
    assert_eq!(editor.workspace.status.fallback, None, "it passes");
    let version = editor.gpu.held_version().expect("the boundary");
    let plan = editor
        .surfaces()
        .gpu
        .expect("the plan is still handed over");
    assert_eq!(plan.boundary.version(), version);
    assert!(
        plan.boundary.derivation().is_some(),
        "derived from the source"
    );
    assert!(
        editor
            .surfaces()
            .gpu_source
            .is_some_and(luxforge_gpu::GpuSource::holds_pixels),
        "the frames still upload its pixels"
    );
    surface_ready(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    assert_eq!(editor.gpu.ticks().0, 1, "drawn on the GPU");
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// While the slot a drag's plan replaces still retires, the surface refuses the new slot naming
/// the budget (`a_larger_plan_waits_for_the_planes_it_replaces_then_holds_its_own`): each such
/// tick has the reference draw its frame naming `budget-exceeded`, and keeps the boundary and the
/// plan handed over, deriving nothing again; once the retirement has ended and
/// the surface holds the boundary, the next tick is drawn on the GPU. Nothing is derived, let go
/// or allocated twice: the drag falls back for those ticks and does not thrash.
#[test]
fn gpu_preview_a_tick_the_budget_refuses_while_a_slot_retires_keeps_its_boundary() {
    let catalog = catalog("retiring");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    let version = editor.gpu.held_version().unwrap();
    let refused = SurfaceReport {
        pass: None,
        ready_boundary: None,
        fallback: Some(SurfaceFallback::BudgetExceeded {
            requested: 600 << 20,
            in_use: 120 << 20,
            budget: 640 << 20,
        }),
        drawn: None,
        evaluated: None,
    };
    for (tick, value) in [0.2, 0.3].into_iter().enumerate() {
        editor.gpu.surface = Some(refused);
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, ACTION, FIELD, value);
        let records = logged(&mut editor, &log);
        let ticks = events(&records, "gpu_preview_tick");
        let last = ticks.last().expect("a tick");
        assert_eq!(last["path"], "cpu", "tick {tick}");
        assert_eq!(last["reason"], "budget-exceeded", "tick {tick}");
        assert_eq!(jobs(&records), 1, "tick {tick}: its reference frame");
        deliver_until(&mut editor, "the tick's frame", |editor| {
            !editor.presentation.queue.is_busy() && !editor.presentation.queue.ready()
        });
        assert!(
            events(&records, "gpu_boundary_released").is_empty(),
            "tick {tick}: the boundary is kept"
        );
        let plan = editor
            .surfaces()
            .gpu
            .expect("the plan is still handed over");
        assert_eq!(plan.boundary.version(), version);
    }
    assert_eq!(
        editor.gpu.ticks().2,
        0,
        "the resident boundary, derived once by the photo's job"
    );
    // The retirement ended and the next frame holds the slot.
    surface_ready(&mut editor);
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.4);
    let records = logged(&mut editor, &log);
    let ticks = events(&records, "gpu_preview_tick");
    assert_eq!(ticks.last().expect("a tick")["path"], "gpu");
    assert_eq!(jobs(&records), 0, "the drawn tick sends no job");
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// A pause in a drag the GPU draws settles nothing: the photograph is the GPU's frame of the
/// draft's newest settings, which stays on screen, no whole frame rendered on the CPU behind it.
/// Below 100% the next tick is drawn on the GPU too.
#[test]
fn gpu_preview_a_pause_in_a_drag_the_gpu_draws_settles_nothing() {
    let catalog = catalog("pause");
    let (mut editor, _, _) = real_photo(&catalog);
    editor.gpu.surface = Some(SurfaceReport::default());
    zoomed_out(&mut editor, 33.0);
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    surface_ready(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.2);
    assert_eq!(editor.gpu.ticks().0, 1, "drawn on the GPU");
    let draft = editor.session.draft.clone().expect("the open draft");
    let version = editor.gpu.held_version().expect("the boundary");
    // The surface's last frame drew that tick.
    editor.gpu.surface = Some(SurfaceReport {
        ready_boundary: Some(version),
        fallback: None,
        drawn: Some((version, draft.draft_revision)),
        evaluated: None,
        pass: None,
    });
    assert!(editor.gpu_shows_revision(draft.draft_revision));
    // A pause: the desktop wakes, and nothing is asked for.
    let log = attach_log(&mut editor);
    let _ = editor.update(Message::Preview(PreviewMessage::Poll));
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0);
    assert!(!editor.view_plan.in_flight, "no settlement is asked for");
    let surfaces = editor.surfaces();
    assert!(surfaces.gpu.is_some() && !surfaces.gpu_hold, "still drawn");
    // The next tick is drawn on the GPU, with no job.
    let log = attach_log(&mut editor);
    let _ = slide(&mut editor, ACTION, FIELD, 0.3);
    let records = logged(&mut editor, &log);
    assert_eq!(jobs(&records), 0);
    assert_eq!(editor.gpu.ticks().0, 2);
    let _ = editor.update(Message::Draft(DraftMessage::Cancel));
    finish(editor, catalog);
}

/// A lens warp's plan needs its coordinate grid, computed once for its boundary's key off the
/// interface thread: until it arrives no boundary is derived and the resting stack names
/// `boundary-pending`; the message after asks for it on the runtime's blocking pool, once, and
/// once it is answered the boundary is derived and the plan drawn through the grid, nothing asked
/// for again.
#[test]
fn gpu_preview_a_lens_warps_grid_is_computed_once_off_the_interface_thread() {
    let catalog = catalog("lens");
    let (mut editor, asset, _) = real_photo(&catalog);
    let refreshed = crate::app::tasks::refresh(
        &editor.owner,
        editor.client,
        asset,
        crate::app::tasks::Scope::Open,
        editor.drawn(),
    )
    .unwrap();
    let stack = &refreshed.job.evaluation;
    // The same source under a lens warp.
    let lensed = luxforge_core::Evaluation::new(
        stack.registry().clone(),
        stack.context().clone(),
        stack.source().clone(),
        stack.entry().clone(),
        luxforge_core::Recipe {
            layers: vec![luxforge_core::qualification::lens_layer(-0.06, (480, 320))],
            ..stack.recipe().clone()
        },
        None,
    );
    let bounds = editor.proxy_bounds().expect("the view's bounds");
    let rest =
        luxforge_core::qualification::rest_plan(&lensed, luxforge_core::GpuView::Fit(bounds))
            .expect("a plan");
    let request = rest.view.boundary.clone().expect("a boundary");
    assert!(request.needs_grid(), "a lens warp's tail");
    let resident = |editor: &Editor| editor.gpu.summary()["resident"]["version"].clone();
    let before = resident(&editor);
    let log = attach_log(&mut editor);
    editor.gpu_resident_from(Some(Box::new(rest.clone())), false, true);
    let records = logged(&mut editor, &log);
    let refused = events(&records, "gpu_boundary");
    assert_eq!(refused.len(), 1, "{records:?}");
    assert_eq!(
        (&refused[0]["held"], &refused[0]["why"]),
        (&json!(false), &json!("boundary-pending"))
    );
    assert_eq!(
        resident(&editor),
        before,
        "nothing derived without the grid"
    );
    // The message after asks for the grid, once.
    let log = attach_log(&mut editor);
    let _ = editor.update(Message::Preview(PreviewMessage::Poll));
    let _ = editor.update(Message::Preview(PreviewMessage::Poll));
    let records = logged(&mut editor, &log);
    let asked = events(&records, "gpu_grid_requested");
    assert_eq!(asked.len(), 1, "{records:?}");
    assert_eq!(asked[0]["grids"], 1);
    // Answered as the blocking pool answers it: the boundary is derived with the grid.
    let grid = request
        .grid()
        .expect("a lens warp's grid")
        .map_err(|error| error.to_string());
    let log = attach_log(&mut editor);
    let _ = editor.update(Message::Preview(PreviewMessage::GridReady(Box::new(
        super::gpu_preview::GridAnswer {
            key: super::gpu_preview::GridKey::of(&request).expect("a lens warp's key"),
            grid,
        },
    ))));
    editor.gpu_resident_from(Some(Box::new(rest)), false, true);
    let _ = editor.update(Message::Preview(PreviewMessage::Poll));
    let records = logged(&mut editor, &log);
    let held = events(&records, "gpu_grid");
    assert_eq!(held.len(), 1);
    assert_eq!(held[0]["held"], true);
    let derived = events(&records, "gpu_boundary");
    assert_eq!(derived.len(), 1, "{records:?}");
    assert_eq!(
        (&derived[0]["held"], &derived[0]["resident"]),
        (&json!(true), &json!(true))
    );
    assert_ne!(resident(&editor), before);
    assert!(
        events(&records, "gpu_grid_requested").is_empty(),
        "nothing asked for again"
    );
    let (plan, _) = editor.gpu.surface_plan().expect("the resting stack's plan");
    assert!(
        plan.steps
            .iter()
            .any(|step| matches!(step, luxforge_gpu::GpuStep::Geometry(_))),
        "the warp's tail, drawn through the grid"
    );
    finish(editor, catalog);
}

/// A Fit drag whose passes the GPU takes too long over is drawn at half the view's size from its
/// next tick until it ends, with the notice saying so and its other work still at the view's; the
/// next drag starts at the view's size again, and one that keeps up never leaves it.
#[test]
fn gpu_preview_a_drag_that_falls_behind_is_drawn_coarser_until_it_ends() {
    use crate::app::gpu_preview::{BEHIND_REASON, GpuAsk};
    let catalog = catalog("behind");
    let (mut editor, _, _) = real_photo(&catalog);
    let _ = editor.update(Message::View(ViewMessage::Resized(700.0, 500.0)));
    let took = |editor: &mut Editor, pass: u64, us: u64| {
        surface_ready(editor);
        editor.gpu.surface.as_mut().unwrap().pass = Some((pass, us));
    };
    // The whole frame's size: a proxy's, or the photograph's own.
    let planned = |editor: &Editor| {
        let (_, boundary) = editor.gpu.planned().expect("a plan");
        let plan = boundary.key.plan();
        plan.map_or((480, 320), |plan| (plan.width, plan.height))
    };
    let _ = slide(&mut editor, ACTION, FIELD, 0.1);
    for (pass, value) in [(1, 0.2), (2, 0.3), (3, 0.35)] {
        took(&mut editor, pass, 15_000);
        let _ = slide(&mut editor, ACTION, FIELD, value);
    }
    assert_eq!(editor.gpu_tick_ask(), GpuAsk::Fit, "a drag that keeps up");
    let whole = planned(&editor);
    took(&mut editor, 4, 400_000);
    let _ = slide(&mut editor, ACTION, FIELD, 0.4);
    let _ = slide(&mut editor, ACTION, FIELD, 0.45);
    let bounds = editor.proxy_bounds().expect("the view's bounds");
    let GpuAsk::Coarser(coarser) = editor.gpu_tick_ask() else {
        panic!("a drag that has fallen behind asks for coarser bounds");
    };
    assert_eq!(
        (coarser.width, coarser.height),
        (bounds.width / 2, bounds.height / 2)
    );
    let small = planned(&editor);
    assert!(
        small.0 < whole.0 && small.1 < whole.1,
        "{small:?} of {whole:?}"
    );
    // Quick again, and still coarser: a drag changes its sharpness once.
    took(&mut editor, 5, 4_000);
    let _ = slide(&mut editor, ACTION, FIELD, 0.5);
    assert_eq!(editor.gpu_plan_fallback().as_deref(), Some(BEHIND_REASON));
    took(&mut editor, 6, 4_000);
    let _ = slide(&mut editor, ACTION, FIELD, 0.55);
    assert!(matches!(editor.gpu_tick_ask(), GpuAsk::Coarser(_)));
    let _ = let_go(&mut editor, ACTION, FIELD);
    assert!(run_commit(&mut editor));
    deliver_until(&mut editor, "the committed frame", |editor| {
        !editor.gpu.has_drag()
    });
    let _ = slide(&mut editor, ACTION, FIELD, 0.2);
    assert_eq!(
        editor.gpu_tick_ask(),
        GpuAsk::Fit,
        "the next drag starts sharp"
    );
}
