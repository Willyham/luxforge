//! The Iced application: the editor's own state, the update function and the effects it starts.
//! Every change to authoritative state goes through an owner call; after each message the view
//! models are derived again from the state it left ([`Workspace::derive`]), and the view renders
//! them.
//!
//! This file holds the [`Editor`] state and the Iced entry points only. [`Message`] has one variant
//! per seam, each carrying that seam's own message enum (declared in `message/<variant>.rs`), and
//! `update` routes it to the seam's own update function: owner answers and sync (`sync.rs`),
//! preview presentation (`preview.rs`), the overlays (`overlay.rs`), history and versions
//! (`history.rs`), per-client view state (`view_state.rs`), the palette (`palette.rs`), generated
//! controls (`controls.rs`), declared actions (`actions.rs`), the pointer and canvas picks
//! (`pointer.rs`), crop (`crop.rs`), masks (`masks.rs`), the core-draft lifecycle (`gesture.rs`),
//! presets (`presets.rs`), capabilities (`capabilities.rs`), the Performance section
//! (`performance.rs`), export (`export.rs`), the renderer the picture is drawn with
//! (`renderer.rs`) and evidence mode (`evidence.rs`). Routing is one match on the calling thread:
//! it adds no task and no runtime hop.
//!
//! Each seam holds its own state in one [`Editor`] field, most of them the seam's own struct; the
//! parts the view model reads are declared in the view-model layer and borrowed whole by
//! [`state::Inputs`]. What a seam does after every message is its `after_message` hook, listed once
//! in [`AFTER_MESSAGE`] (or its `after_derive` in [`AFTER_DERIVE`], when it reads the screen just
//! derived), and what it listens to is its `subscription`, listed once in [`SUBSCRIPTIONS`]. A new
//! panel adds its seam file and message file, one [`Message`] variant, one dispatch arm and its
//! entries in those lists. What happened in a seam that a script step may wait for — a frame on
//! the surface, an answer, a refusal — it reports as a typed [`outcome::Outcome`] through
//! [`Editor::outcome`]; only evidence mode reads it, and a seam never names what a step waits for.
mod actions;
#[cfg(test)]
mod actions_tests;
mod agents;
#[cfg(test)]
mod agents_tests;
#[cfg(test)]
mod auto_tone_measure;
pub(crate) mod capabilities;
#[cfg(test)]
mod capabilities_tests;
pub(crate) mod compare_after;
pub(crate) mod controls;
#[cfg(test)]
mod controls_tests;
pub(crate) mod cpu_proxy;
#[cfg(test)]
mod cpu_proxy_tests;
pub(crate) mod crop;
#[cfg(test)]
mod derived_source_tests;
pub(crate) mod develop;
mod develop_last;
#[cfg(test)]
mod develop_last_tests;
pub(crate) mod draft;
pub(crate) mod draw_lines;
mod drawn_frames;
pub(crate) mod evidence;
#[cfg(test)]
mod evidence_tests;
pub(crate) mod export;
#[cfg(test)]
mod export_tests;
pub(crate) mod gesture;
#[cfg(test)]
mod gesture_tests;
#[cfg(test)]
mod gpu_colour_tests;
pub(crate) mod gpu_counts;
#[cfg(test)]
mod gpu_dehaze_tests;
#[cfg(test)]
mod gpu_detail_tests;
#[cfg(test)]
mod gpu_drag_bench;
#[cfg(test)]
mod gpu_grain_tests;
pub(crate) mod gpu_identity;
#[cfg(test)]
mod gpu_lens_blur_tests;
#[cfg(test)]
mod gpu_light_tests;
#[cfg(test)]
mod gpu_mask_tests;
#[cfg(test)]
mod gpu_notice_tests;
pub(crate) mod gpu_paged;
#[cfg(test)]
mod gpu_presence_tests;
pub(crate) mod gpu_preview;
#[cfg(test)]
mod gpu_preview_tests;
pub(crate) mod gpu_probe;
#[cfg(test)]
mod gpu_probe_tests;
#[cfg(test)]
pub(crate) mod gpu_qualification;
#[cfg(test)]
mod gpu_repair_plan_tests;
#[cfg(test)]
mod gpu_repair_tests;
#[cfg(test)]
mod gpu_rest_overview_tests;
#[cfg(test)]
mod gpu_rest_tests;
#[cfg(test)]
mod gpu_source_tests;
pub(crate) mod gpu_tiles;
#[cfg(test)]
mod gpu_tiles_area_tests;
#[cfg(test)]
mod gpu_tiles_tests;
#[cfg(test)]
mod gpu_tiles_tier_tests;
#[cfg(test)]
mod gpu_tiles_worker_tests;
pub(crate) mod gpu_warm;
#[cfg(test)]
mod gpu_white_balance_tests;
#[cfg(test)]
mod gpu_window_tests;
pub(crate) mod minimap;
pub(crate) mod overview;
#[cfg(test)]
mod paged_source_render_tests;
// The shared lowering from core semantic plans to executable display and tile-worker plans.
pub(crate) mod copy_settings;
pub(crate) mod corrections;
#[cfg(test)]
mod corrections_tests;
mod decoded_handles;
pub(crate) mod gpu_plan;
pub(crate) mod gpu_settle;
#[cfg(test)]
mod gpu_settle_tests;
#[cfg(test)]
mod grain_section_tests;
#[cfg(test)]
mod hdr_merge_tests;
mod history;
#[cfg(test)]
mod history_tests;
pub(crate) mod job_reads;
#[cfg(test)]
mod job_reads_tests;
pub(crate) mod keymap;
#[cfg(test)]
mod launch_tests;
mod lifecycle;
#[cfg(test)]
mod lifecycle_tests;
pub(crate) mod long_work;
pub(crate) mod loupe;
pub(crate) mod loupe_frames;
pub(crate) mod loupe_region;
pub(crate) mod mask_coverage;
pub(crate) mod mask_object;
#[cfg(test)]
mod mask_object_tests;
pub(crate) mod mask_panel;
pub(crate) mod masks;
#[cfg(test)]
mod masks_tests;
pub(crate) mod message;
pub(crate) mod module_layout;
#[cfg(test)]
mod module_layout_tests;
pub(crate) mod motion;
#[cfg(test)]
mod motion_tests;
pub(crate) mod move_to_applications;
#[cfg(test)]
mod move_to_applications_tests;
pub(crate) mod object_pick;
mod object_remove;
#[cfg(test)]
mod object_remove_tests;
pub(crate) mod omarchy_current;
#[cfg(test)]
mod omarchy_current_tests;
pub(crate) mod outcome;
pub(crate) mod overlay;
#[cfg(test)]
mod overlay_tests;
mod palette;
#[cfg(test)]
mod palette_tests;
#[cfg(test)]
mod panorama_merge_tests;
pub(crate) mod performance;
mod pointer;
#[cfg(test)]
mod pointer_tests;
mod preferences;
#[cfg(test)]
mod preferences_tests;
pub(crate) mod presenter;
pub(crate) mod presets;
#[cfg(test)]
mod presets_tests;
pub(crate) mod preview;
#[cfg(test)]
mod preview_failure_tests;
mod preview_read;
#[cfg(test)]
mod preview_tests;
pub(crate) mod proof;
#[cfg(test)]
mod proof_controls_tests;
mod query_choice;
pub(crate) mod range_picker;
mod relaunch;
mod remembered;
#[cfg(test)]
mod remembered_tests;
pub(crate) mod remove;
#[cfg(test)]
mod remove_tests;
pub(crate) mod renderer;
#[cfg(test)]
mod renderer_tests;
pub(crate) mod residency;
#[cfg(test)]
mod residency_tests;
// Consumed by the usage statistics supervisor, which a later task adds.
pub(crate) mod device_fixture;
mod external_modules;
#[cfg(test)]
mod external_modules_tests;
#[cfg(test)]
mod models_tests;
mod module_settings;
#[cfg(test)]
mod module_settings_tests;
pub(crate) mod select;
pub(crate) mod select_catalog;
pub(crate) mod select_copy_all;
#[cfg(test)]
mod select_folders_tests;
pub(crate) mod select_introduction;
#[cfg(test)]
mod select_introduction_tests;
pub(crate) mod select_merge;
pub(crate) mod select_missing;
#[cfg(test)]
mod select_missing_tests;
#[cfg(test)]
mod select_owner_tests;
pub(crate) mod select_previews;
#[cfg(test)]
mod select_tests;
mod settings;
#[cfg(test)]
mod settings_tests;
pub(crate) mod slider;
#[cfg(test)]
mod slider_tests;
mod snapshot;
pub(crate) mod sparkle_port;
mod sync;
#[cfg(test)]
mod sync_tests;
pub(crate) mod tasks;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod theme_folder;
#[cfg(test)]
mod theme_folder_tests;
pub(crate) mod themes;
#[cfg(test)]
mod themes_tests;
pub(crate) mod thumbnails;
pub(crate) mod unsupported_catalog;
#[cfg(test)]
mod unsupported_catalog_tests;
pub(crate) mod update;
pub(crate) mod update_fixture;
pub(crate) mod update_port;
#[cfg(test)]
mod update_tests;
pub(crate) mod usage;
pub(crate) mod usage_device;
#[cfg(test)]
mod usage_device_tests;
mod usage_events;
#[cfg(test)]
mod usage_events_tests;
pub(crate) mod usage_supervisor;
#[cfg(test)]
mod usage_supervisor_tests;
#[cfg(test)]
mod usage_tests;
mod view_state;
#[cfg(test)]
mod view_state_tests;
mod view_zoom;
pub(crate) mod visibility;
pub(crate) mod waker;
#[cfg(test)]
mod wheel_tests;
mod window;

pub(crate) use lifecycle::{Boot, run};

use crate::state::MenuTarget;
use crate::{
    diagnostics::Diagnostics,
    state::{self, Workspace, capabilities::CapabilityStore},
    view,
};
use evidence::Evidence;
use gesture::{CoreGesture, Starting};
use iced::{Subscription, Task};
use luxforge_core::{
    ClientId, ClientSession, LocalServer, ModuleDescriptor, OwnerHandle, POINTER_MODE,
};
use luxforge_ui::Element;
use message::{
    Message, capability::CapabilityMessage, evidence::EvidenceMessage,
    performance::PerformanceMessage, preview::PreviewMessage, view::ViewMessage,
};
use serde_json::{Value, json};
use std::{sync::Arc, thread::JoinHandle, time::Instant};
use tasks::{modules_task, presets_task};

/// What the editor was last asked to show, correlated with logged events and captured frames.
pub(crate) struct Activity {
    /// Counts open requests; `displayed` is the request whose image is on screen.
    pub(crate) requested: u64,
    pub(crate) displayed: u64,
    /// An open request is in progress until its image is on screen or it fails.
    pub(crate) pending: bool,
    /// The file import in flight, by its request's generation, until the owner answers it. Until
    /// then the photograph on screen is the one before it, and its frames never end the request.
    pub(crate) importing: Option<u64>,
    pub(crate) phase: &'static str,
    pub(crate) error_code: Option<String>,
    pub(crate) source_dimensions: Option<(u32, u32)>,
    pub(crate) preview_dimensions: Option<(u32, u32)>,
    pub(crate) orientation: Option<u8>,
    pub(crate) backend: Option<Value>,
    /// When the newest open or commit-style request began. Only the events that measure a request
    /// end to end read it (`open_to_raster_ms`, `request_to_capture_ms`); a frame's own render time
    /// is [`Self::render`], because slider drafts, zoom hand-overs, refits and exact phases all
    /// present frames long after this was last reset.
    pub(crate) request_started: Instant,
    /// How long the frame on the photo surface took to render, as the preview worker measured that
    /// frame's own phase, for the status bar. Set by every presented frame, including a retained
    /// one a zoom hands back, which brings the time recorded with it.
    pub(crate) render: Option<state::status::RenderTime>,
    /// The bar over the photograph while a long render's exact phase runs, kept from one
    /// derivation to the next so it stays until that phase ends ([`state::canvas::render_bar`]).
    pub(crate) render_bar: Option<state::canvas::RenderBar>,
    /// When the comparison began waiting for a picture it needs, which shows the loading bar over
    /// the photograph once the wait outlasts its delay ([`state::canvas::CompareLoading`]).
    pub(crate) compare_loading: state::canvas::CompareLoading,
}

impl Activity {
    /// Nothing asked for yet.
    fn empty() -> Self {
        Self {
            requested: 0,
            displayed: 0,
            pending: false,
            importing: None,
            phase: "empty",
            error_code: None,
            source_dimensions: None,
            preview_dimensions: None,
            orientation: None,
            backend: None,
            request_started: Instant::now(),
            render: None,
            render_bar: None,
            compare_loading: state::canvas::CompareLoading::default(),
        }
    }
}

/// What the status bar says, and what it will say about the open photograph once the current
/// entry's frame is on screen.
pub(crate) struct StatusLine {
    pub(crate) text: String,
    /// What Copy in the status bar copies instead of the line itself, while the status still reads
    /// that line: an import's whole report behind its one-line summary.
    pub(crate) copy: Option<(String, String)>,
    /// What last happened to the open photograph, which the status bar says once the current
    /// entry's frame is on screen.
    pub(crate) happened: Option<state::status::Happened>,
    /// What the last composite action (a preset, Reset Basic) left out because it does not apply
    /// to the photo, said beside what happened once its frame is on screen.
    pub(crate) skipped: Option<String>,
}

impl Default for StatusLine {
    fn default() -> Self {
        Self {
            text: "Open a photo to begin".into(),
            copy: None,
            happened: None,
            skipped: None,
        }
    }
}

/// Where this run's events go and what they are stamped with, and where the main thread's time
/// goes; never read by the view.
pub(crate) struct EventLog {
    pub(crate) diagnostics: Option<Diagnostics>,
    pub(crate) run_id: String,
    /// Emit events to stderr when a log was requested but is unavailable.
    pub(crate) verbose: bool,
    pub(crate) started: Instant,
    pub(crate) loop_timing: std::cell::Cell<LoopTiming>,
}

impl EventLog {
    fn new(config: &crate::Config) -> Self {
        Self {
            diagnostics: config.diagnostics.clone(),
            run_id: config.run_id.clone(),
            verbose: config.wants_events(),
            started: Instant::now(),
            loop_timing: Default::default(),
        }
    }
}

/// Where the main thread's time went in its last update and view, so an evidence event can say
/// whether a message waited on the desktop's own work or on the runtime.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LoopTiming {
    /// How many times the view has been built, over the life of the process.
    pub(crate) views: u64,
    pub(crate) last_update_ms: f64,
    pub(crate) last_rederive_ms: f64,
    pub(crate) last_view_ms: f64,
    pub(crate) last_view_end: Option<Instant>,
    pub(crate) last_update_end: Option<Instant>,
    /// Every update's handling, for the evidence run's last event: how many, the longest, and how
    /// many took longer than a 120 Hz frame and than 50 ms.
    pub(crate) updates: u64,
    pub(crate) longest_update_ms: f64,
    pub(crate) updates_over_8ms: u64,
    pub(crate) updates_over_50ms: u64,
}

/// The desktop's state: the owner connection, and one field per seam, most of them the seam's own
/// struct. A seam's hooks after every message and its subscription are listed once, in
/// [`AFTER_MESSAGE`], [`AFTER_DERIVE`] and [`SUBSCRIPTIONS`].
pub(crate) struct Editor {
    pub(crate) owner: OwnerHandle,
    pub(crate) owner_join: Option<JoinHandle<()>>,
    pub(crate) live_server: Option<LocalServer>,
    /// The desktop is one registered client; the owner holds its session.
    pub(crate) client: ClientId,
    /// Local copy of the owner's session, replaced only by a response with a newer revision.
    pub(crate) session: ClientSession,
    /// A request of this client's is in flight.
    pub(crate) busy: bool,
    /// Cancels older source waits and rejects their late desktop results.
    pub(crate) open_generation: Arc<tasks::OpenGuard>,
    pub(crate) activity: Activity,
    /// Where this run's events go, and where the main thread's time goes.
    pub(crate) log: EventLog,
    pub(crate) evidence: Option<Evidence>,
    /// The open photograph as this desktop last read it: state, history, versions, lineage, the
    /// displayed entry's recipe rows and masks, and the Original.
    pub(crate) document: state::document::Document,
    /// What the photo surface shows and the bookkeeping that decides it.
    pub(crate) presentation: preview::Presentation,
    /// The one desired view admitted through the shared gate.
    pub(crate) view_plan: preview::ViewPlan,
    /// The pending backslash tap or temporary hold; its deadline exists only while pending.
    pub(crate) compare_key: keymap::CompareKey,
    /// The clipping overlays' worker and the request on screen.
    pub(crate) overlays: overlay::Overlays,
    /// This desktop's own view state: window, zoom and pan, menu, gallery page and file dialog.
    pub(crate) view_state: state::ViewState,
    /// What the status bar says.
    pub(crate) status: StatusLine,
    /// The event sync: its one poll, its cursor, this desktop's own requests and a mode to tell.
    pub(crate) sync: sync::EventSync,
    /// Descriptors fetched once through `module.list`; the only source of tool controls.
    pub(crate) modules: Vec<ModuleDescriptor>,
    /// Set once discovery answered, successfully or not, so evidence never captures an empty panel.
    pub(crate) modules_ready: bool,
    /// The person's module layout as `module.list` and `module.layout.read` last answered it, and
    /// what the panel, the strip, the palette and the keyboard derive from it.
    pub(crate) layout: state::module_layout::EffectiveLayout,
    /// Proof and diagnostic modules are listed only when the run asked for them.
    pub(crate) developer: bool,
    /// The generated controls' local state; authoritative values stay in the recipe.
    pub(crate) controls: controls::Controls,
    /// The curve sample queries: one in flight, the newest waiting, and what each curve asked.
    pub(crate) curve_sampling: controls::CurveSampling,
    /// This client's one draft: a slider, mask or crop gesture on the core lifecycle. One field, so
    /// two drafts cannot exist at once.
    pub(crate) gesture: Option<Box<CoreGesture>>,
    /// The last local gesture identity minted, so every owner answer names the gesture it is for.
    pub(crate) gesture_serial: u64,
    /// A test's stand-in for the owner's draft requests, for a photograph the owner does not hold.
    #[cfg(test)]
    pub(crate) stand_in: Option<testing::StandIn>,
    /// Every `draft.set` and `draft.reapply` that read a pixel, sent to the blocking pool, for a
    /// test to run as the runtime would.
    #[cfg(test)]
    pub(crate) reads_waiting: tasks::ReadsWaiting,
    /// The crop section's own options: the custom ratio's extents and the held modifiers.
    pub(crate) crop_section: state::CropSection,
    /// The Masks panel: selection, hover, hidden overlays, mode, brush, typing, drag, thumbnails.
    pub(crate) mask_panel: state::masks::MaskPanel,
    /// A brush in hand between strokes or an unplaced gradient: local state holding no core
    /// draft. Its first valid placement opens the core draft. It holds the gesture's
    /// identity and content map, which the view model may not name, so it is not in the panel's
    /// view-model state.
    pub(crate) armed: Option<masks::ArmedBrush>,
    /// Strokes painted while the one before them was still committing, oldest first. Each is drawn
    /// once the brush is back in hand, so painting quickly loses none.
    pub(crate) queued_strokes: std::collections::VecDeque<masks::QueuedStroke>,
    /// The selected gradient's handles, drawn while nothing is held so a committed gradient can be
    /// dragged again. Local view state holding no core draft: a press on a handle opens one.
    pub(crate) resting: Option<masks::RestingHandles>,
    /// The Corrections workspace's view state: selection, hover, hidden pins, the set source and
    /// the New correction settings, and the list read for the entry on screen.
    pub(crate) corrections: state::corrections::CorrectionsPanel,
    /// The Corrections workspace's pins' map, the press held before its draft opens and what it
    /// says next ([`corrections`]).
    pub(crate) correction_reads: corrections::Corrections,
    /// The Corrections band's Remove mode: the selection, the fill jobs this desktop started and
    /// their candidates ([`state::remove`]).
    pub(crate) remove: state::remove::RemovePanel,
    /// Remove's stroke in progress, its decoded candidate previews and its last request
    /// ([`remove`]).
    pub(crate) remove_reads: remove::Remove,
    /// The object-picking session a tool has armed ([`crate::object_pick`]).
    pub(crate) object_pick: Option<crate::object_pick::ObjectPick>,
    /// The `task.select-object` requests this desktop runs, one at a time.
    pub(crate) object_selects: crate::object_pick::ObjectSelects,
    /// One active and one replaceable pending job filling every mask's coverage thumbnail, and the
    /// settled stack it describes.
    pub(crate) thumbnailer: thumbnails::Thumbnailer,
    /// Independently evaluated, bounded coverage of the current mask or live candidate.
    pub(crate) coverage_worker: mask_coverage::CoverageWorker,
    /// The command palette.
    pub(crate) palette: state::palette::Palette,
    /// The Settings sheet: its tab, the flags it last read and the writes waiting.
    pub(crate) settings: state::settings::Settings,
    /// The person's preferences, read once at launch and held whether or not the sheet is open,
    /// and the one writer every `preferences.set` the desktop sends goes through.
    pub(crate) preferences: state::preferences::PreferenceWriter,
    /// The theme library as `theme.list` last answered it, and the identity of the theme on
    /// screen. The theme value itself is [`Self::theme`].
    pub(crate) themes: state::themes::Themes,
    /// The version chip row's naming form.
    pub(crate) version_form: state::VersionForm,
    /// The Presets section: the library and its create form.
    pub(crate) presets: presets::Presets,
    /// What the desktop knows about every capability-declaring module: its last settings and
    /// status reads, the jobs it follows, task runs and the open consent notice. The owner holds
    /// the authoritative state; this is what was last read back.
    pub(crate) capabilities: CapabilityStore,
    /// Every capability operation the update function started, in order, so a test can run
    /// exactly those through the owner and hand the answers back.
    #[cfg(test)]
    pub(crate) capability_started: Vec<(String, state::capabilities::Operation)>,
    /// Every layout write the update function started, with its method, parameters and status, in
    /// order, so a test can send exactly those to the owner and hand the answers back.
    #[cfg(test)]
    pub(crate) layout_started: Vec<(String, serde_json::Value, String)>,
    /// How many updates ran the whole route, hooks, derive and all, rather than a fast path, so a
    /// test or evidence observation can tell that a message skipped it.
    pub(crate) full_updates: u64,
    /// The state panel's Performance section: its flag, what it has read and its one read in
    /// flight. It samples only while expanded with the state panel shown.
    pub(crate) performance: performance::Sampler,
    /// What the open photograph keeps resident while nobody looks at it, and when it lets go.
    pub(crate) residency: residency::Residency,
    pub(crate) visibility: visibility::WindowVisibility,
    /// The one export this window runs, from the press to its last read.
    pub(crate) export: export::Exporting,
    /// The Select workspace: which workspace is shown, what Select last read, its grid and what is
    /// in flight.
    pub(crate) select: select::Select,
    /// Long-running work: the watch on the owner's activity board and what it last read.
    pub(crate) long_work: long_work::LongWork,
    /// Developing picks and the Develop folder: Develop N's confirmation, the filmstrip and moving
    /// through it, and the large previews a move draws first.
    pub(crate) develop: develop::Develop,
    /// GPU display/analysis resources for committed and drafted content, and the warm
    /// list of the committed stack.
    pub(crate) gpu: gpu_preview::GpuPreviews,
    /// The high-zoom minimap's overview of the stage the canvas navigates ([`overview`]).
    pub(crate) overviews: overview::Overviews,
    /// The minimap's navigation: its drag in progress and what its input did ([`minimap`]).
    pub(crate) minimap_nav: minimap::Navigation,
    /// The settle's hand-off from the GPU frame on screen to the CPU frame that replaces it.
    pub(crate) gpu_settle: gpu_settle::GpuSettle,
    /// The open draft's ticks the GPU does not draw: held, or waiting for their reference frame.
    pub(crate) motion: motion::Motion,
    /// The surface's drawn frames as evidence logs them ([`drawn_frames`]).
    drawn_frames: drawn_frames::DrawnFrames,
    /// Which renderer draws the picture, as the desktop last told the owner ([`renderer`]).
    pub(crate) renderer: renderer::RendererReport,
    /// The whole screen as plain data, derived again after every message.
    pub(crate) workspace: Workspace,
    /// The interface's theme, which Iced reads again after every update and hands to every style
    /// function and canvas draw. An Iced value, so it lives here rather than in the view model.
    pub(crate) theme: luxforge_ui::Theme,
    /// Usage statistics: the startup notice and the Privacy tab ([`usage`]).
    pub(crate) usage: state::usage::Usage,
    /// The open photograph's usage image ID, kept for the GUI-local events that act on it.
    pub(crate) usage_image: usage_events::UsageImage,
    /// The window visibility last reported to the usage statistics supervisor
    /// ([`usage_supervisor`]), once the native gate is ready.
    pub(crate) usage_reported_presented: Option<bool>,
    /// Automatic updates: the status as last read, the calls in flight and Later ([`update`]).
    pub(crate) updates: state::update::Updates,
    /// The question a macOS release build asks when it runs outside Applications
    /// ([`move_to_applications`]).
    pub(crate) move_question: state::move_to_applications::MoveQuestion,
    /// The Select introduction: who it is shown to, its first showing and the ?
    /// ([`select_introduction`]).
    pub(crate) introduction: state::select_introduction::Introduction,
}

/// What the hooks compare the state a message left behind with: the state before it was
/// dispatched.
pub(crate) struct Before {
    /// The session's zoom.
    pub(crate) zoom: luxforge_core::Zoom,
    /// Everything but the zoom that decides the view's geometry ([`Editor::view_geometry`]).
    pub(crate) geometry: ViewGeometry,
    /// The view plan's epoch, which a view motion noted inside the message has already moved.
    pub(crate) view_epoch: u64,
    /// Whether a worker had a job ([`Editor::workers_busy`]).
    pub(crate) workers_busy: bool,
    /// The entry the canvas was showing ([`Editor::displayed_entry`]).
    pub(crate) entry: Option<luxforge_core::EntryId>,
    /// The mask and component the generated fields addressed ([`Editor::field_target`]).
    pub(crate) field_target: masks::FieldTarget,
}

impl Before {
    fn of(editor: &Editor) -> Self {
        Self {
            zoom: editor.session.preview.view.zoom.clone(),
            geometry: editor.view_geometry(),
            view_epoch: editor.view_plan.epoch,
            workers_busy: editor.workers_busy(),
            entry: editor.displayed_entry(),
            field_target: editor.field_target(),
        }
    }
}

/// What the status bar says while a request of this desktop's is in flight.
pub(crate) const WORKING: &str = "Working\u{2026}";

/// The window, the display scale, the two side panels, the filmstrip and the local pan: what, with
/// the zoom, decides the view's geometry.
pub(crate) type ViewGeometry = ((f32, f32), f32, bool, bool, bool, (f32, f32));

/// One seam's work after every message, given the state before it.
type AfterMessage = fn(&mut Editor, &Before) -> Task<Message>;

/// Every seam's work after every message, before the screen is derived again, each listed once and
/// run in this order: whatever route changed what a seam follows — a button, a key, a script, an
/// owner answer or another client's change through an adopted session — is answered in one place.
/// The order is the dependency order: view motion is noted before the preview reconciles the view,
/// a waiting reset runs before a quiet step settles, the mask selection follows the stack before
/// the crop and the sync look at the draft, and the overlays and thumbnails refresh last, against
/// the view and the stack everything before them left.
const AFTER_MESSAGE: [AfterMessage; 36] = [
    view_state::after_message,
    performance::after_message,
    visibility::after_message,
    slider::after_message,
    presets::after_message,
    remove::after_message,
    evidence::after_message,
    controls::after_message,
    preview::after_message,
    gpu_preview::after_message,
    gpu_settle::after_message,
    gpu_counts::after_message,
    overview::after_message,
    minimap::after_message,
    motion::after_message,
    renderer::after_message,
    mask_panel::after_message,
    corrections::after_message,
    crop::after_message,
    sync::after_message,
    overlay::after_message,
    thumbnails::after_message,
    mask_coverage::after_message,
    select::after_message,
    select_missing::after_message,
    select_catalog::after_message,
    loupe::after_message,
    develop::after_message,
    long_work::after_message,
    drawn_frames::after_message,
    residency::after_message,
    themes::after_message,
    select_introduction::after_message,
    usage::after_message,
    update::after_message,
    move_to_applications::after_message,
];

/// The seams whose work reads the screen just derived: what a capability section or a curve shows
/// is the derived model's answer, so they run after [`Editor::rederive`], in this order.
const AFTER_DERIVE: [fn(&mut Editor) -> Task<Message>; 5] = [
    capabilities::after_derive,
    controls::after_derive,
    palette::after_derive,
    loupe::after_derive,
    remove::after_derive,
];

/// Every seam's subscription, each listed once. A seam with nothing to listen to returns
/// [`Subscription::none`], so no timer or stream exists that no seam gates.
const SUBSCRIPTIONS: [fn(&Editor) -> Subscription<Message>; 20] = [
    keymap::subscription,
    view_state::subscription,
    visibility::subscription,
    mask_panel::subscription,
    module_settings::subscription,
    preview::subscription,
    sync::subscription,
    performance::subscription,
    residency::subscription,
    evidence::subscription,
    capabilities::subscription,
    remove::subscription,
    export::subscription,
    select::subscription,
    loupe::subscription,
    develop::subscription,
    long_work::subscription,
    palette::subscription,
    update_port::subscription,
    relaunch::subscription,
];

/// The graphics backend and adapter, asked of the renderer only by an evidence run, which is the
/// only thing that reads them: its frames' `state.backend`, its capture gate and its `backend`
/// event. A normal launch asks for nothing, because iced answers the request with
/// `System::new_all()` and `refresh_all()` on a spawned thread, a walk of every process on the
/// host that returns two strings no one in a normal launch reads. The workspace keeps iced's
/// `sysinfo` feature for this call; without it the request never answers.
fn system_information(evidence: bool) -> Task<Message> {
    if !evidence {
        return Task::none();
    }
    iced::system::information().map(|value| Message::Evidence(EvidenceMessage::Info(value)))
}

impl Editor {
    pub(crate) fn new(boot: Boot) -> (Self, Task<Message>) {
        let Boot {
            owner,
            join,
            live_server,
            mut config,
            client,
            initial_import,
            window,
        } = boot;
        // The desktop's own client may grant module permissions: it does so only after the person
        // presses Allow in its consent notice.
        let client = client.unwrap_or_else(|| owner.register_desktop());
        // Decided once: a person-launched macOS release build asks to move into Applications, and
        // an evidence run asks only when told to, so the question can be captured.
        let asker = state::move_to_applications::Asker::of(
            option_env!("LUXFORGE_RELEASE_VERSION").is_some(),
            cfg!(target_os = "macos"),
            config.hidden,
            config.evidence.is_some(),
            config.evidence_move,
        );
        let evidence = config.evidence.take().map(|dir| {
            let queue = std::mem::take(&mut config.files);
            let mut evidence = Evidence::new(dir, queue, std::mem::take(&mut config.script));
            evidence.gpu_identity = config.gpu_identity.then(Default::default);
            evidence
        });
        let visibility = visibility::WindowVisibility::new(config.hidden, evidence.is_some());
        let presentation_visible = visibility.sampling_allowed();
        let initial = config.files.pop_front();
        // The whole answer is held from launch: the Performance section starts from it, and so
        // does anything else that applies a preference.
        let preferences = tasks::call(&owner, client, "preferences.read", json!({}))
            .and_then(|(value, _)| state::preferences::parse(value));
        // An evidence run starts with the section open, so its frames record the figures.
        let expanded = evidence.is_some()
            || preferences
                .as_ref()
                .is_ok_and(|preferences| preferences.performance_expanded);
        let failed = preferences.as_ref().err().cloned();
        let mut editor = Self {
            owner: owner.clone(),
            owner_join: Some(join),
            live_server,
            client,
            session: ClientSession::default(),
            busy: false,
            open_generation: Arc::default(),
            activity: Activity::empty(),
            log: EventLog::new(&config),
            evidence,
            document: Default::default(),
            presentation: Default::default(),
            view_plan: Default::default(),
            compare_key: Default::default(),
            overlays: Default::default(),
            view_state: state::ViewState::new(window),
            status: Default::default(),
            sync: Default::default(),
            modules: Default::default(),
            modules_ready: false,
            layout: Default::default(),
            developer: config.developer,
            controls: Default::default(),
            curve_sampling: Default::default(),
            gesture: None,
            gesture_serial: 0,
            #[cfg(test)]
            stand_in: None,
            #[cfg(test)]
            reads_waiting: tasks::ReadsWaiting::default(),
            crop_section: Default::default(),
            mask_panel: Default::default(),
            armed: None,
            queued_strokes: Default::default(),
            resting: None,
            corrections: Default::default(),
            correction_reads: Default::default(),
            remove: Default::default(),
            remove_reads: Default::default(),
            object_pick: None,
            object_selects: Default::default(),
            thumbnailer: Default::default(),
            coverage_worker: Default::default(),
            palette: Default::default(),
            settings: Default::default(),
            preferences: state::preferences::PreferenceWriter::new(preferences),
            themes: Default::default(),
            version_form: Default::default(),
            presets: Default::default(),
            capabilities: Default::default(),
            #[cfg(test)]
            capability_started: Vec::new(),
            #[cfg(test)]
            layout_started: Vec::new(),
            full_updates: 0,
            performance: performance::Sampler::new(expanded),
            residency: residency::Residency::default(),
            visibility,
            export: Default::default(),
            select: Default::default(),
            long_work: long_work::LongWork::watching(&owner, presentation_visible),
            develop: Default::default(),
            gpu: Default::default(),
            overviews: Default::default(),
            minimap_nav: Default::default(),
            gpu_settle: Default::default(),
            motion: Default::default(),
            drawn_frames: Default::default(),
            renderer: renderer::RendererReport::new(config.launch_renderer()),
            workspace: Default::default(),
            theme: luxforge_ui::Theme::luxforge_dark(),
            usage: state::usage::Usage {
                eligible: config.usage_eligible,
                ..Default::default()
            },
            usage_image: Default::default(),
            usage_reported_presented: None,
            updates: Default::default(),
            move_question: state::move_to_applications::MoveQuestion::new(asker),
            introduction: state::select_introduction::Introduction::new(config.introduces),
        };
        // Select asks for cameras and phones only while the launch's `sources.devices` flag is on
        // and something serves them: the platform's backend, or an evidence run's scripted port.
        editor.select.devices = config
            .launch_flags
            .toggle(luxforge_core::flags::SOURCES_DEVICES)
            && (luxforge_core::device_source::PLATFORM_SUPPORTED
                || config.evidence_devices.is_some());
        if let Some(evidence) = &mut editor.evidence {
            evidence.devices = config.evidence_devices.clone();
        }
        // The workers wake the event loop through one channel instead of a poll. The closure is
        // installed once and stays valid for the life of the process; the subscription that carries
        // its signals comes and goes with the queues' business.
        editor.presentation.queue.set_waker(waker::waker());
        editor.overlays.queue.set_waker(waker::waker());
        editor.thumbnailer.queue.set_waker(waker::waker());
        editor.coverage_worker.queue.set_waker(waker::waker());
        luxforge_ui::set_surface_waker(waker::waker());
        // The GPU preview encodes its output with the core's quantizer, which the widget crate
        // cannot reach.
        gpu_plan::install_output_encoding();
        // The owner wakes the event sync when another client changes something, so no timer asks
        // it whether anything did.
        editor
            .owner
            .watch_events(editor.client, waker::events_waker());
        // Preview jobs are listed on the owner's activity board beside its own work.
        editor
            .presentation
            .queue
            .set_activity(editor.owner.activity());
        // The remembered panels, overlays and brush are in place before the first frame.
        editor.seed_remembered();
        // A live session that could not start, or could not be registered, says why.
        if let Some(problem) = &config.live_problem {
            editor.status.text = problem.clone();
        } else if editor.live_server.is_none() {
            editor.status.text = "Agents can't connect in this session".into();
        }
        // The Catalog row shows the catalog this launch opened, and a stored location whose folder
        // was missing says so here too.
        editor.preferences.catalog = config.launch_catalog.take().unwrap_or_default();
        // The originals folder's default, as the launch gave the core its Pictures folder: none
        // for an evidence run, which never copies into the person's Pictures folder.
        editor.preferences.originals_default = match editor.evidence {
            Some(_) => None,
            None => luxforge_core::capabilities::host::user_pictures_dir()
                .map(|pictures| pictures.join("Luxforge")),
        };
        if let Some(note) = editor.preferences.catalog.missing_note() {
            editor.status.text = note;
        }
        editor.view_state.memory.remember = config.remember_window;
        // Omarchy's current theme, which the launch read already drew when the theme follows it;
        // stored here as the active theme when it is not already.
        let omarchy = editor.launch_omarchy(
            config.omarchy_home.take(),
            config.launch_omarchy.take(),
            config.launch_follow.take(),
        );
        // The first frame is drawn in the stored theme, read with the launch preferences; one that
        // cannot be shown leaves Luxforge Dark, and the status bar says why.
        editor.launch_theme(config.launch_theme.take());
        // The launch flags and the Performance preference share one file, so one sentence covers
        // both: every flag took its default for this launch and the section starts open.
        if let Some(reason) = failed {
            editor.status.text = format!("Could not read preferences; using defaults: {reason}");
        }
        // The first frame is drawn at the stored interface size and canvas background: Iced reads
        // the application's scale factor from this state before it opens the window.
        editor.apply_display_preferences();
        editor.event(
            "startup",
            || json!({"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"version":luxforge_core::APPLICATION_VERSION,"debug_assertions":cfg!(debug_assertions),"test_cameras":luxforge_core::test_cameras_admitted(),"mode":if editor.evidence.is_some() {"evidence"} else {"editor"}}),
        );
        let launch = editor.renderer.launch();
        editor.event("launch_renderer", || renderer::launch_record(launch));
        // What the launch knows of its renderer before the surface checks its stage, for the
        // usage statistics device profile; a refused stage's path is already final.
        editor.usage_observe();
        if editor.usage.eligible {
            editor.event("usage_supervisor", usage_supervisor::summary);
        }
        if let Some(problem) = &config.live_problem {
            editor.event("live_session_problem", || json!({"problem": problem}));
        }
        if let Some(stored) = &editor.preferences.catalog.missing {
            editor.event(
                "catalog_folder_missing",
                || json!({"stored": stored, "opened": editor.preferences.catalog.path}),
            );
        }
        let scale = iced::window::oldest()
            .and_then(iced::window::scale_factor)
            .map(|value| Message::View(ViewMessage::ScaleFactor(value)));
        let trackpad = view_state::install_trackpad();
        let visibility = visibility::install();
        // A window opened at its remembered frame is checked against the display it opened on.
        let placed = match config.opening {
            Some(_) => crate::window_frame::report().map(|report| {
                Message::View(ViewMessage::Placed {
                    report,
                    on_main: false,
                })
            }),
            None => Task::none(),
        };
        let backend = system_information(editor.evidence.is_some());
        // The GPU tile worker's adapter, named once the window has opened, where the host leaves
        // no doubt which one it draws with, so the catalog's tiers draw on the GPU in Select.
        let tile_adapter =
            renderer::name_once_open(editor.renderer.launch(), editor.renderer.tiles.clone());
        // Tool controls are discovered once, through the same API every other client uses, and the
        // preset library is listed the same way; the event sync keeps it current afterwards.
        let modules = modules_task(editor.owner.clone(), editor.client);
        let presets = presets_task(editor.owner.clone(), editor.client);
        // The theme library, which the palette's theme entries and the Appearance tab list, off
        // the update loop: the first frame needs only the active theme, read above.
        let themes = editor.list_themes();
        // The flags, for what a live flag gates outside the Settings sheet.
        let flags = editor.read_flag_values(false);
        // The update status, off the update loop: an offer waits for nothing the first frame needs.
        let updates = editor.read_updates();
        // This catalog's identity and where Develop was left, read off the update loop
        // before the launch's first view is chosen, so a launch with no file lands there again.
        let remembered = editor.read_remembered_place();
        let first = match &mut editor.evidence {
            Some(evidence) => match evidence.queue.pop_front() {
                Some(path) => editor.open_queued(path, initial_import),
                None => {
                    evidence.capture_pending = true;
                    editor.startup_workspace()
                }
            },
            None => initial
                .map(|path| editor.open_queued(path, initial_import))
                .unwrap_or_else(|| editor.startup_workspace()),
        };
        editor.rederive();
        (
            editor,
            Task::batch([
                scale,
                trackpad,
                visibility,
                placed,
                backend,
                tile_adapter,
                modules,
                presets,
                themes,
                omarchy,
                flags,
                updates,
                remembered,
                first,
            ]),
        )
    }

    /// Log one event where this run's events go: its diagnostics log, or stderr when events were
    /// asked for and the log is unavailable. With neither, nothing is built: the name and the
    /// detail are formatted only once there is a sink to take them.
    pub(crate) fn event(&self, name: impl std::fmt::Display, detail: impl FnOnce() -> Value) {
        if self.log.diagnostics.is_none() && !self.log.verbose {
            return;
        }
        let value = json!({"event":name.to_string(),"run_id":self.log.run_id,"build_version":luxforge_core::APPLICATION_VERSION,"elapsed_ms":self.log.started.elapsed().as_secs_f64()*1000.,"request_id":self.activity.requested,"generation":self.activity.requested,"detail":detail()});
        if let Some(log) = &self.log.diagnostics {
            log.event(value);
        } else if self.log.verbose {
            eprintln!("{value}");
        }
    }

    pub(crate) fn update(&mut self, message: Message) -> Task<Message> {
        if let Some(evidence) = &mut self.evidence
            && evidence.sync.reply.matches(&message)
        {
            evidence.sync.reply.hold(message);
            return Task::none();
        }
        let started = Instant::now();
        let task = self.update_inner(message);
        if let Some(evidence) = &mut self.evidence {
            evidence.sync.updates += 1;
        }
        let mut timing = self.log.loop_timing.get();
        timing.last_update_ms = started.elapsed().as_secs_f64() * 1000.0;
        timing.last_update_end = Some(Instant::now());
        timing.updates += 1;
        timing.longest_update_ms = timing.longest_update_ms.max(timing.last_update_ms);
        timing.updates_over_8ms += u64::from(timing.last_update_ms > 8.0);
        timing.updates_over_50ms += u64::from(timing.last_update_ms > 50.0);
        self.log.loop_timing.set(timing);
        if let Some(evidence) = &self.evidence {
            evidence
                .sync
                .cursor
                .editor_loop_observed(timing.last_update_ms, timing.last_rederive_ms);
        }
        task
    }

    /// Route the message to its seam, then run every seam's hook in [`AFTER_MESSAGE`], derive the
    /// screen again, run the hooks that read it in [`AFTER_DERIVE`], and wake the workers' poll.
    fn update_inner(&mut self, message: Message) -> Task<Message> {
        if self.hidden_progress_only(&message) {
            self.visibility.progress_coalesced += 1;
            let task = self.dispatch(message);
            let mut timing = self.log.loop_timing.get();
            timing.last_rederive_ms = 0.0;
            self.log.loop_timing.set(timing);
            return task;
        }
        if self.update_is_quiet() {
            // An idle resource sample changes only this section. Keep the same sampling
            // resolution, but avoid rebuilding all tool controls, masks, history and histogram for
            // its redraw.
            if self.performance.cancelling.is_empty()
                && matches!(
                    &message,
                    Message::Performance(PerformanceMessage::Sampled { .. })
                )
            {
                let task = self.dispatch(message);
                let transition = self.performance_transition();
                let rederive_started = Instant::now();
                self.workspace.performance.refresh_sample(
                    self.performance.expanded,
                    &self.performance.history,
                    &self.long_work.state,
                    self.select.state.home.as_deref(),
                );
                let mut timing = self.log.loop_timing.get();
                timing.last_rederive_ms = rederive_started.elapsed().as_secs_f64() * 1000.0;
                self.log.loop_timing.set(timing);
                return Task::batch([task, transition]);
            }
            // A capability reader's first read of a job can answer the record the round trip that
            // started it already tracked, which changes no state the hooks or the derive read.
            // Dispatch it and stop. (Every later read the reader sends is a change.)
            if self.job_read_changes_nothing(&message) {
                let task = self.dispatch(message);
                let mut timing = self.log.loop_timing.get();
                timing.last_rederive_ms = 0.0;
                self.log.loop_timing.set(timing);
                return task;
            }
        }
        self.full_updates += 1;
        let before = Before::of(self);
        let before_task = presets::before_message(self, &message);
        let mut tasks = vec![before_task, self.dispatch(message)];
        tasks.extend(AFTER_MESSAGE.iter().map(|hook| hook(self, &before)));
        let rederive_started = Instant::now();
        self.rederive();
        tasks.extend(AFTER_DERIVE.iter().map(|hook| hook(self)));
        let mut timing = self.log.loop_timing.get();
        timing.last_rederive_ms = rederive_started.elapsed().as_secs_f64() * 1000.0;
        self.log.loop_timing.set(timing);
        // A queue that went busy in this message may finish before the runtime has built the waker
        // subscription for it. The signal is buffered rather than lost, so this is the second
        // guarantee and it is free: `Poll` against an empty queue does nothing at all.
        if !before.workers_busy && self.workers_busy() {
            tasks.push(Task::done(Message::Preview(PreviewMessage::Poll)));
        }
        Task::batch(tasks)
    }

    /// Nothing else is going on: no evidence run to keep in step, no request in flight, no open
    /// gesture, idle workers, a settled view and no event read outstanding. The only state in
    /// which a message that changes nothing can skip the hooks and the derive, because each hook
    /// answers a change a message made, and in this state the one before it already did.
    fn update_is_quiet(&self) -> bool {
        self.evidence.is_none()
            && !self.busy
            && self.gesture.is_none()
            && !self.workers_busy()
            && !self.view_plan.dirty
            && !self.view_plan.in_flight
            && self.sync.poll.idle()
    }

    /// Whether this message is a capability reader's send that leaves everything the screen and
    /// the hooks read as it is: every record in it is of a job still queued or running that
    /// answers exactly the record the desktop already tracks. The comparison is made against the
    /// held state, before the message is applied; anything that differs, and every ended or failed
    /// job, takes the full update. An export reader's first read is never one, since the desktop
    /// holds no record of the job until a read arrives.
    fn job_read_changes_nothing(&self, message: &Message) -> bool {
        let Message::Capability(CapabilityMessage::Polled(polled)) = message else {
            return false;
        };
        polled.iter().all(|(module, _, result)| {
            result
                .as_ref()
                .is_ok_and(|record| self.capabilities.tracks_exactly(module, record))
        })
    }

    /// One of the bounded preview or overlay workers has a job.
    fn workers_busy(&self) -> bool {
        self.presentation.queue.is_busy()
            || self.overlays.queue.is_busy()
            || self.thumbnailer.queue.is_busy()
            || self.coverage_worker.queue.is_busy()
    }

    /// Bring the screen up to date with the state this message left behind: every region is
    /// derived again from it.
    fn rederive(&mut self) {
        // The worker wakes this client as its exact phase advances, so the reading is current
        // whenever a message arrives, and nothing polls it.
        self.activity.render_bar =
            state::canvas::render_bar(self.presentation.queue.progress(), self.activity.render_bar);
        self.activity
            .compare_loading
            .observe(self.comparison_pending(), Instant::now());
        if self.select.state.shown == state::select::Shown::Develop {
            let source = self
                .document
                .state
                .as_ref()
                .filter(|state| {
                    self.view_state
                        .copy_settings
                        .shown
                        .as_ref()
                        .is_none_or(|shown| shown.asset != state.asset.id)
                })
                .map(|state| state::copy_settings::Source {
                    asset: state.asset.id.clone(),
                    entry: None,
                    name: state
                        .asset
                        .locator
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                });
            self.view_state.copy_settings.observe(source);
        }
        let mut workspace = std::mem::take(&mut self.workspace);
        let inputs = self.inputs();
        workspace.derive(&inputs);
        workspace.copy_settings = self.copy_model();
        workspace.move_notice = state::move_to_applications::notice(&self.move_question);
        workspace.canvas.covered = workspace.covers_canvas()
            || workspace.canvas.drag == crate::state::canvas::PhotoDrag::Held;
        for entry in &mut workspace.palette.entries {
            if let state::palette::PaletteAction::Host(command) = entry.action {
                entry.refusal = command.refusal(&workspace.copy_settings);
                entry.label = command.label(&workspace.copy_settings);
            }
        }
        for job in &mut workspace.performance.jobs {
            job.cancelling = job
                .job_id
                .as_ref()
                .is_some_and(|id| self.performance.cancelling.contains(id));
        }
        self.workspace = workspace;
    }

    /// What every region derives from, read off the desktop's state as it stands. The derive reads
    /// it after every message; a report that needs a section's controls without its panel drawing
    /// them builds them from it on demand ([`state::tools::controls_of`]).
    pub(crate) fn inputs(&self) -> state::Inputs<'_> {
        state::Inputs {
            usage: &self.usage,
            updates: &self.updates,
            introduction: &self.introduction,
            document: &self.document,
            modules: &self.modules,
            modules_ready: self.modules_ready,
            layout: &self.layout,
            fields: &self.controls.fields,
            control_ui: &self.controls.ui,
            editing: self.controls.editing.as_ref(),
            dragging: self.controls.dragging.as_ref(),
            expanded: &self.controls.expanded,
            gesture_conflicted: self.gesture_conflicted(),
            gesture: self.core_gesture().map(|gesture| gesture.kind.noun()),
            apply_refusal: self.release_refusal(),
            preset_refusal: if self.presets.library.interaction.hovered.is_some()
                && self.preset_drafting()
            {
                None
            } else {
                self.gesture_refusal(Starting::Preset)
            },
            gallery_refusal: self.gesture_refusal(Starting::Gallery),
            history_refusal: self.gesture_refusal(Starting::History),
            // The one editability rule, computed once for every model that reads it; a start's
            // editable half in `gesture_refusal` asks the same rule.
            edit_refusal: state::edit_refusal(
                self.document.state.as_ref(),
                &self.session,
                self.busy,
            )
            .or_else(|| self.mask_tool_refusal())
            .or_else(|| self.generation_lock()),
            draft: self.crop(),
            mask_panel: &self.mask_panel,
            mask_draft: self.mask_shape(),
            corrections: &self.corrections,
            correction_draft: self.correction_draft_info(),
            correction_content: self.correction_content(),
            remove: &self.remove,
            object_pick: self.object_pick.as_ref(),
            object_selects: &self.object_selects,
            // The generated sections follow the open mask while Mask mode is active, and the global
            // layer everywhere else: one target at a time, so a field always shows the layer the
            // control in front of it would edit.
            target: self.section_target(),
            drafting: self.drafting(),
            crop_section: &self.crop_section,
            session: &self.session,
            status: &self.status.text,
            busy: self.busy,
            can_open: !self.busy
                && self.evidence.is_none()
                && self
                    .gesture_refusal(gesture::Starting::Photograph)
                    .is_none(),
            can_export: self.can_export(),
            export_held: self.export.held.as_ref().map(|held| held.stale.as_slice()),
            export_sheet: self.export.sheet.as_ref(),
            export_presets: self.export.presets.as_deref(),
            export_last: self.preferences.applied_export_last(),
            export_progress: self.export_progress(),
            developer: self.developer,
            compare_held: self.document.compare_return.is_some(),
            view_state: &self.view_state,
            palette: &self.palette,
            settings: &self.settings,
            preferences: &self.preferences,
            themes: &self.themes,
            version_form: &self.version_form,
            dimensions: self.presentation.dimensions,
            photo: self.presentation.has_picture(),
            clients: self.live_server.as_ref().map(LocalServer::connected),
            // The picture at rest's tiles still to land are rendering too.
            rendering: self.presentation.queue.is_busy()
                || self.surface_photo_updating()
                || self.gpu_rest_landing(),
            render: self.activity.render,
            gpu_frame_us: self.gpu_frame_us(),
            gpu_at_rest: self.gpu_at_rest(),
            cpu_reason: self.gpu_cpu_reason(),
            // Said of the reference frame alone: a stack the GPU presented waits on its compile
            // under the frame on screen, marked rendering, short of the threshold.
            rest_compiling: self.gpu_rest_compiling() && !self.gpu_compile_deadline(),
            render_bar: self.activity.render_bar,
            compare_loading: self.activity.compare_loading.shown(Instant::now()),
            render_error: self.presentation.render_error.as_ref(),
            analysis: self.presentation.shown_analysis(),
            // While a draft is open the counts plotted are updating unless they are an exact
            // report of its newest revision: the frame in motion's, or the last report, are not.
            analysis_updating: self.presentation.analysis_updating() || self.draft_counts_behind(),
            capabilities: &self.capabilities,
            presets: &self.presets.library,
            preset_form: &self.presets.form,
            performance_expanded: self.performance.expanded,
            performance: &self.performance.history,
            select: &self.select.state,
            long_work: &self.long_work.state,
            develop: &self.develop.state,
        }
    }

    /// Hand one message to the seam that owns it. Routing only: each seam's own update function
    /// decides what its message does.
    fn dispatch(&mut self, message: Message) -> Task<Message> {
        if message.yields_to_mask_tool()
            && let Some(reason) = self.mask_tool_refusal()
        {
            if matches!(message, Message::Preset(_)) {
                return self.preset_refused(reason);
            }
            self.status.text = reason;
            return Task::none();
        }
        match message {
            Message::Key(event, status) => {
                // Space let go while another window has the keyboard is never heard.
                if matches!(event, iced::Event::Window(iced::window::Event::Unfocused)) {
                    self.view_state.pan_held = false;
                }
                // A minimap drag takes Escape before anything under it, and ends on focus loss.
                if let Some(task) = self.minimap_key(&event) {
                    return task;
                }
                // The whole keyboard table is one pure function; only its result reaches the state.
                match keymap::keymap(&event, status, &self.key_context()) {
                    Some(message) => self.dispatch(message),
                    None => Task::none(),
                }
            }
            Message::Sync(message) => self.sync_update(message),
            Message::Preview(message) => self.preview_update(message),
            Message::Overlay(message) => self.overlay_update(message),
            Message::History(message) => self.history_update(message),
            Message::View(message) => self.view_update(message),
            Message::Palette(message) => self.palette_update(message),
            Message::Control(message) => self.control_update(message),
            Message::Action(message) => self.action_update(message),
            Message::Pointer(message) => self.pointer_update(message),
            Message::Crop(message) => self.crop_update(message),
            Message::Mask(message) => self.mask_message(message),
            Message::Corrections(message) => self.correction_message(message),
            Message::Remove(message) => self.remove_message(message),
            Message::ObjectPick(message) => self.object_pick_message(message),
            Message::Draft(message) => self.draft_message(message),
            Message::Preset(message) => self.preset_update(message),
            Message::CopySettings(message) => self.copy_settings_update(message),
            Message::Capability(message) => self.capability_update(message),
            Message::Performance(message) => self.performance_update(message),
            Message::Residency(message) => self.residency_update(message),
            Message::Visibility(message) => self.visibility_update(message),
            Message::Settings(message) => self.settings_update(message),
            Message::Usage(message) => self.usage_update(message),
            Message::Update(message) => self.update_message(message),
            Message::Preferences(message) => self.preferences_update(message),
            Message::Theme(message) => self.theme_update(message),
            Message::Export(message) => self.export_update(message),
            Message::Evidence(message) => self.evidence_update(message),
            Message::Renderer(message) => self.renderer_update(message),
            Message::Select(message) => self.select_update(message),
            Message::Introduction(message) => self.introduction_update(message),
            Message::LongWork(message) => self.long_work_update(message),
            Message::Develop(message) => self.develop_update(message),
            Message::MoveToApplications(message) => self.move_update(message),
            Message::Modules(message) => self.modules_update(message),
            // An answer the sheet asked for before this catalog opened, such as the releases
            // page's opener, arriving after it did.
            Message::UnsupportedCatalog(_) => Task::none(),
            Message::Close => self.close(),
        }
    }

    /// The entry whose stack the canvas is showing: the uploaded preview's entry, or the current
    /// one before the first preview has arrived. A pick is answered against exactly this stack.
    /// The recipe rows in hand describe the entry on screen, or none will come for it. The
    /// generated fields are seeded from those rows, so an evidence frame waits for this: the
    /// controls it records are then the displayed entry's own values.
    pub(crate) fn recipe_rows_shown(&self) -> bool {
        self.document.state.is_none()
            || self.document.recipe_failed
            || self.document.recipe.as_ref().map(|recipe| &recipe.entry_id)
                == self.displayed_entry().as_ref()
    }

    pub(crate) fn displayed_entry(&self) -> Option<luxforge_core::EntryId> {
        self.document.display_entry.clone().or_else(|| {
            self.document
                .state
                .as_ref()
                .map(|state| state.current_entry.id.clone())
        })
    }

    /// What the canvas draws the photograph from: the presentation's frames, the open mask gesture
    /// and the crop draft.
    fn surfaces(&self) -> view::Surfaces<'_> {
        let mut surfaces = view::Surfaces {
            comparison: self
                .presentation
                .compare_after
                .as_ref()
                .zip(self.session.preview.comparison.as_ref())
                .filter(|(after, _)| {
                    !self.document.compare_hold
                        && (after.gpu_only
                            || self.presentation.presented_entry == self.document.original_entry)
                })
                .map(|(after, comparison)| {
                    let fit = matches!(self.session.preview.view.zoom, luxforge_core::Zoom::Fit);
                    (after.drawn(fit), comparison.position)
                }),
            mask_draft: self.drawn_mask().map(|mask| &mask.shape),
            mask_map: self.drawn_mask().and_then(|mask| mask.map.as_ref()),
            mask_handles: self.session.workspace.mask_handles,
            range_pick: self.range_pick_canvas(),
            lines: self.lines_canvas(),
            object_pick: self.object_pick_canvas(),
            corrections: self.correction_canvas(),
            draft: self.crop(),
            pointer: Some(&self.view_state.pointer),
            follow_pointer: self.evidence.is_some(),
            ..self.presentation.surfaces(self.overlays.request.as_ref())
        };
        if self.mask_adjustment_held() {
            surfaces.coverage = None;
            surfaces.region_coverage = None;
        }
        if self.presentation.compare_after.is_some() {
            surfaces.clipping = None;
            surfaces.coverage = None;
            surfaces.region_coverage = None;
        }
        surfaces.gpu = self.gpu_plan(surfaces.photo);
        let identity = self
            .evidence
            .as_ref()
            .is_some_and(|evidence| evidence.gpu_identity.is_some());
        if identity {
            // The evidence hook's identity plan is drawn in place of the frame it was held from,
            // untagged: no gesture's hold or revision is its.
        } else if let Some((plan, change)) = self.gpu_rest_plan() {
            // At rest, and through a gesture's tick it holds, the committed stack's own view plan is
            // the photograph, drawn in place of its frame, until its picture at rest in tiles is
            // in, where it has one.
            surfaces.gpu = Some(plan);
            surfaces.gpu_hold = false;
            surfaces.gpu_tag = None;
            surfaces.gpu_change = Some(change);
        } else if surfaces.gpu.is_some()
            && let Some((_, revision)) = self.gesture_gpu_plan()
        {
            // The open gesture's plan is held behind the CPU frame of its revision once that frame
            // is presented, and tagged with the revision it draws.
            surfaces.gpu_hold = self.gpu_held();
            surfaces.gpu_tag = Some(revision);
            surfaces.gpu_change = self.gpu.surface_change();
        }
        surfaces.gpu_warm = self.gpu.warm();
        surfaces.gpu_source = self.gpu_source_handed();
        surfaces.gpu_window = self.gpu_window_handed();
        surfaces.gpu_rest = self.gpu_rest_handed();
        surfaces.gpu_rest_under = self.gpu_rest_under();
        surfaces.stage_rest = self
            .gpu_stage_handed()
            .filter(|_| self.crop_stage_gpu_shown());
        surfaces.gpu_counts = self.gpu_counts_handed();
        let (after, after_rest) = self.gpu_compare_after();
        surfaces.compare_gpu = after.map(|(plan, _)| plan);
        surfaces.compare_source = self.gpu_compare_source();
        surfaces.compare_change = after.map(|(_, change)| change);
        surfaces.compare_rest = after_rest;
        surfaces.dissolve = self.gpu_settle.dissolve();
        surfaces.overview = Some(self.overviews.handed());
        if self
            .presentation
            .compare_after
            .as_ref()
            .is_some_and(|after| after.gpu_only)
            && surfaces.comparison.is_some()
        {
            let drawn = luxforge_ui::surface_diagnostics(view::canvas::COMPARE_SURFACE);
            let ready = after_rest.map_or_else(
                || {
                    after.is_some_and(|(plan, _)| {
                        drawn.drawn_gpu_boundary == Some(plan.boundary.version())
                    })
                },
                |rest| {
                    drawn.drawn_rest == Some(rest.version) && drawn.drawn_rest_dissolve.is_none()
                },
            );
            surfaces.comparison_waiting =
                !ready || self.presentation.presented_entry != self.document.original_entry;
            if surfaces.comparison_waiting {
                // Warm the comparison surface behind the edited picture already on screen.
                // Neither an earlier CPU frame nor an unfinished Before replaces that picture.
                surfaces.gpu = surfaces.compare_gpu;
                surfaces.gpu_change = surfaces.compare_change;
                surfaces.gpu_source = surfaces.compare_source;
                surfaces.gpu_window = None;
                surfaces.gpu_rest = surfaces.compare_rest;
                surfaces.gpu_rest_under = false;
                surfaces.gpu_counts = None;
                surfaces.gpu_hold = false;
                surfaces.gpu_tag = None;
            }
        }
        surfaces.minimap = self.minimap_model(&surfaces);
        surfaces
    }

    /// Where the canvas draws the photograph in the window now, in logical pixels, through
    /// [`view::canvas::drawn_photo`]: the canvas region the layout leaves beside the panels the
    /// title bar shows open, the zoom and the scroll offset. `None` while a gallery page or no
    /// photograph is drawn.
    pub(crate) fn drawn_photo(&self) -> Option<iced::Rectangle> {
        if self.gallery_page().is_some() || self.select_shown() {
            return None;
        }
        let title = &self.workspace.title;
        let [left, top, right, bottom] = crate::layout::canvas_logical(
            self.view_state.window,
            self.left_side(),
            title.tools_panel_open,
            self.filmstrip_shown(),
        );
        let view = &self.session.preview.view;
        view::canvas::drawn_photo(
            &self.workspace.canvas,
            &self.surfaces(),
            iced::Rectangle::new(
                iced::Point::new(left, top),
                iced::Size::new(right - left, bottom - top),
            ),
            (view.pan_x, view.pan_y),
        )
    }

    fn view(&self) -> Element<'_, Message> {
        let started = Instant::now();
        let element = match self.gallery_page() {
            Some(page) => view::gallery(page),
            None if self.select_shown() => view::select::screen(
                &self.workspace,
                view::select::Grid {
                    layout: &self.select.layout,
                    scroll: self.select.scroll,
                    viewport: self.select.viewport,
                    rows: &self.select.state.rows,
                    content: &self.select.state.content,
                    images: self
                        .select
                        .previews
                        .grid(&self.select.state.rows)
                        .with_focused(&self.select.focused),
                    loupe: self.loupe_images(),
                    merge_picture: self
                        .select
                        .merge_picture
                        .as_ref()
                        .map(|picture| &picture.handle),
                },
            ),
            None => view::workspace(
                &self.workspace,
                self.surfaces(),
                self.develop.strip_images(),
                self.remove_images(),
                self.reference_pane(),
            ),
        };
        let mut timing = self.log.loop_timing.get();
        timing.views += 1;
        timing.last_view_ms = started.elapsed().as_secs_f64() * 1000.0;
        timing.last_view_end = Some(Instant::now());
        self.log.loop_timing.set(timing);
        match &self.evidence {
            // An evidence run marks which update each drawn frame was built after, so a capture
            // records the state of the frame it reads back.
            Some(evidence) => evidence::marked(element, &evidence.sync),
            None => element,
        }
    }

    /// Where leaving a canvas mode goes other than the pointer: back to the Masks panel for a mode
    /// entered while the sections are bound to a mask.
    pub(crate) fn leave_to(&self) -> Option<String> {
        (!self.mask_mode_active() && self.section_target().is_some())
            .then(|| luxforge_core::MASK_MODE.to_owned())
    }

    /// What the keyboard table depends on right now. A modal sheet takes the keyboard only while
    /// it is drawn: the Select introduction over Select, and the setup and range help sheets over
    /// Develop's workspace.
    fn key_context(&self) -> keymap::KeyContext {
        let gallery = self.gallery_page().is_some();
        let select_drawn = !gallery && self.select_shown();
        let workspace_drawn = !gallery && !self.select_shown();
        keymap::KeyContext {
            usage_notice: self.workspace.usage_notice.is_some(),
            introduction: select_drawn && self.workspace.select_introduction.is_some(),
            gallery_open: self.gallery_page().is_some(),
            comparing: self.document.compare_return.is_some() || self.compare_key.is_down(),
            drafting: self.crop().is_some()
                || self.held_mask().is_some()
                || self.correction_gesture().is_some(),
            crop: self.crop().is_some(),
            slider_drafting: self.slider_gesture().is_some(),
            mask_brush: self.mask_mode_active(),
            pan_held: self.view_state.pan_held,
            palette_open: self.palette.open,
            settings_open: self.settings.open.is_some(),
            settings_modules: (self.settings.open == Some(state::settings::SettingsTab::Modules))
                .then(|| keymap::ModulesKeys {
                    dragging: self.settings.modules.drag.is_some(),
                    undo: self.settings.modules.toast.is_some(),
                    dialog: self.settings.modules.dialog(),
                }),
            setup_sheet: self
                .workspace
                .setup_sheet
                .as_ref()
                .filter(|_| workspace_drawn)
                .map(|sheet| sheet.allow.is_some()),
            export_menu_open: matches!(self.view_state.menu, Some(MenuTarget::Export)),
            export_sheet_open: self.export.sheet.is_some(),
            help_sheet_open: workspace_drawn && self.workspace.masks.help_sheet().is_some(),
            mode_active: self.session.workspace.mode != POINTER_MODE,
            leave_to: self.leave_to(),
            modes: crate::state::tools::mode_shortcuts(
                &self.modules,
                self.document.state.as_ref(),
                self.section_target(),
                &self.layout,
            ),
            band_menu: match &self.view_state.menu {
                Some(MenuTarget::Band(module)) => Some(module.clone()),
                _ => None,
            },
            mask_typing: self.mask_panel.typing.is_some(),
            preset_typing: matches!(
                self.presets.library.interaction.editing,
                crate::state::tools::ValueEdit::Typing(_)
            ),
            correction_typing: self.corrections.typing.is_some(),
            mask_menu_open: self.mask_menu_open(),
            kind_menu: self.kind_menu_open().map(|menu| {
                let letters = self
                    .workspace
                    .masks
                    .kinds
                    .iter()
                    .filter_map(|kind| Some((kind.letter?, kind.kind.clone())))
                    .collect();
                (menu, letters)
            }),
            range_picking: self.mask_mode_active() && self.mask_panel.picker.is_some(),
            object_picking: self.object_pick.is_some(),
            mask_keys: self.mask_mode_active()
                && self
                    .mask_shape()
                    .is_none_or(|shape| shape.brush().is_some()),
            select: self.select_shown(),
            select_menu_open: self.select.state.menu.is_some()
                || self.select.state.catalog.open()
                || self.select.state.indexed_menu.is_some()
                || self.select.state.forget.is_some(),
            loupe_open: self.loupe_open(),
            merge_sheet_open: self.select_shown() && self.select.state.merge.sheet.is_some(),
            develop_confirm: self.develop.state.confirm.is_some(),
            filmstrip: self.develop.state.strip.is_some(),
            copy_settings_modal: if self.view_state.copy_settings.confirm.is_some() {
                Some(keymap::CopySettingsModal::Confirm)
            } else if self.view_state.copy_settings.chooser.is_some() {
                Some(keymap::CopySettingsModal::Chooser)
            } else if self.view_state.copy_settings.cell_menu.is_some()
                || self.select.state.catalog.report
            {
                Some(keymap::CopySettingsModal::Menu)
            } else {
                None
            },
            actions: state::host_commands::action_shortcuts(&self.modules, &self.layout),
            corrections: self
                .corrections_active()
                .then(|| self.session.workspace.mode.clone()),
        }
    }

    /// `prepare` can start a GPU retirement after this update recomputes subscriptions. Keep the
    /// blocked wake stream installed for the whole time a photograph is open, so that later wake
    /// can trigger the redraw that admits a deferred texture without another user event.
    pub(crate) fn preview_wake_needed(&self) -> bool {
        self.document.state.is_some()
            || self.workers_busy()
            || luxforge_ui::surface_retirement_pending()
    }

    /// The window, the display scale, the side panels, the filmstrip and the local pan, which with
    /// the zoom decide the view's geometry: a change to any of them is view motion.
    pub(crate) fn view_geometry(&self) -> ViewGeometry {
        (
            self.view_state.window,
            self.view_state.scale_factor,
            self.session.workspace.state_panel,
            self.session.workspace.tools_panel,
            self.filmstrip_shown(),
            self.view_state.local_pan,
        )
    }

    /// Every seam's subscription ([`SUBSCRIPTIONS`]).
    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch(SUBSCRIPTIONS.iter().map(|subscription| subscription(self)))
    }
}
