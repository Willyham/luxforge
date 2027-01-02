//! The view model: pure functions from core state to plain data. Nothing here draws, allocates a
//! texture or calls the owner, and no framework type appears in any model, so every rule the screen
//! follows is testable without a window.
pub(crate) mod agents;
pub(crate) mod canvas;
pub(crate) mod capabilities;
pub(crate) mod control_tree;
pub(crate) mod copy_settings;
pub(crate) mod corrections;
pub(crate) mod develop;
pub(crate) mod document;
pub(crate) mod export_sheet;
pub(crate) mod external_modules;
pub(crate) mod fields;
pub(crate) mod fill_setup;
pub(crate) mod histogram;
pub(crate) mod host_commands;
pub(crate) mod information;
pub(crate) mod long_work;
pub(crate) mod loupe;
pub(crate) mod masks;
pub(crate) mod models;
pub(crate) mod module_layout;
pub(crate) mod module_settings;
pub(crate) mod move_to_applications;
pub(crate) mod number;
pub(crate) mod palette;
pub(crate) mod panel;
pub(crate) mod performance;
pub(crate) mod preferences;
pub(crate) mod presets;
pub(crate) mod query_choice;
pub(crate) mod remove;
pub(crate) mod select;
pub(crate) mod select_catalog;
pub(crate) mod select_copy_all;
pub(crate) mod select_introduction;
pub(crate) mod select_merge;
pub(crate) mod select_missing;
pub(crate) mod settings;
pub(crate) mod setup_sheet;
pub(crate) mod status;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod themes;
pub(crate) mod title;
pub(crate) mod tools;
pub(crate) mod unsupported_catalog;
pub(crate) mod update;
pub(crate) mod usage;

use crate::{coalesce::Coalesce, crop_draft::CropDraft, mask_draft::MaskDraft};
use fields::Fields;
use luxforge_core::{
    ClientSession, EditorState, HistorySelection, MaskId, ModuleDescriptor,
    preferences::{CanvasBackground, DEFAULT_INTERFACE_SIZE, INTERFACE_SIZES},
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The actor this desktop records on every request it sends, which is how its own history entries
/// are told from another client's.
pub(crate) const ACTOR: &str = "desktop";

/// What an inline menu was opened on. Menus carry no state of their own.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuTarget {
    /// A saved version's chip: Delete.
    Version(String),
    /// A generated control: Copy as JSON request. `parameter` names the one field a control of a
    /// patch action submits, so the copied request is exactly what that control would send, and
    /// `method` is the method that request carries, read from the host's command table once, when
    /// the menu is opened ([`MenuTarget::control`]).
    Control {
        action: String,
        parameter: Option<String>,
        preset: Option<Map<String, Value>>,
        method: String,
    },
    /// The open crop draft's own Apply: Copy as JSON request for its current values.
    Draft,
    /// A module's picker control: Copy as JSON request for the `workspace.set` a click sends.
    Mode(String),
    /// A module's task control: Copy as JSON request for the `task.<id>` a press sends.
    Task { module_id: String, task: String },
    /// A library preset's row, by its identity: Delete, Export and, for an imported preset, Copy
    /// import report.
    Preset(String),
    /// A mask's row in the Masks panel, by its identity: Rename, Duplicate, Invert, Move up, Move
    /// down, Delete and Copy as JSON request.
    Mask(String),
    /// The same menu, opened from the open mask's group rule and dropped under it.
    OpenMask(String),
    /// A mask's Copy as JSON request: the request of every edit its menu offers.
    MaskCopy(String),
    /// The same, opened from the open mask's group rule.
    OpenMaskCopy(String),
    /// A component's row in the open mask, by its identity: Rename, Edit shape or Paint more, Move
    /// up, Move down, Delete and Copy as JSON request.
    Component(String),
    /// A component's Copy as JSON request: the request of every control on its row and in its menu.
    ComponentCopy(String),
    /// A component's help sheet: how to pick into it and what its kind does not tell apart.
    ComponentHelp(String),
    /// A component's mode chip: Add, Subtract and Intersect.
    ComponentMode(String),
    /// The Add row's mode chip: the mode the next component is added in.
    AddMode,
    /// The New mask kind menu.
    NewMask,
    /// The Add component kind menu.
    AddComponent,
    /// One sampled colour of a component, by its position: Remove and Copy as JSON request.
    Swatch { component: String, index: usize },
    /// One stroke of a brush component, by its content address: Delete and Copy as JSON request.
    Stroke { component: String, stroke: String },
    /// The title bar's Export button: Export JPEG and Export JPEG, keep metadata.
    Export,
    /// A theme's row in the Settings sheet's Appearance tab, by its id: Export…, Copy import
    /// report and, for a stored theme, Delete.
    Theme(String),
    /// A module section's band, by its module: Move up, Move down, Move to top, Move to bottom,
    /// Turn off *Title* (Enable *Title* on a kept band), Customize panel… and Copy as JSON request.
    Band(String),
    /// The mode strip's ⋯ menu: every strip tool with its check or lock and letter, then Customize
    /// tools….
    Strip,
    /// A model's row in the Settings sheet's Models tab: Copy as JSON request for its Remove.
    Model {
        module_id: String,
        resource_id: String,
    },
    /// A loaded model's row in the Models tab: Copy as JSON request for its Unload now.
    Resident {
        module_id: String,
        resource_id: String,
    },
    /// A correction's row in the Corrections band, by its operation: Heal, Clone, New automatic
    /// source, Move up, Move down and Delete.
    Correction(String),
    /// The Remove group's menu in the Corrections band: Copy as JSON request of every request its
    /// controls send.
    Remove,
}

/// Why a start that needs the editable state is refused with no photograph open.
pub(crate) const NO_PHOTOGRAPH: &str = "No photo is open";
/// Why a start that needs the editable state is refused while a history entry is previewed.
pub(crate) const NOT_CURRENT: &str = "Return to the current state before editing";
/// Why a start that waits for requests is refused while one is in flight.
pub(crate) const IN_FLIGHT: &str = "Waiting for the last request";
/// Why an edit of a photograph is refused while a generation this desktop started runs on it: the
/// owner locks the photograph until the job ends.
pub(crate) const GENERATING: &str = "A generation is running on this photo \u{b7} Esc cancels it";

/// The editable state, as one rule: a photograph is open ([`NO_PHOTOGRAPH`]) and the current state,
/// not a previewed entry, is on screen ([`NOT_CURRENT`]). `None` is editable. The app's one start
/// refusal (`Editor::gesture_refusal`) asks this for every start that takes its editable half, and
/// [`edit_refusal`] adds the busy half for the models.
pub(crate) fn editable_refusal(
    state: Option<&EditorState>,
    session: &ClientSession,
) -> Option<&'static str> {
    if state.is_none() {
        return Some(NO_PHOTOGRAPH);
    }
    (!at_current(state, session)).then_some(NOT_CURRENT)
}

/// What the desktop shows of its photograph: its session's selection of the one asset it holds,
/// or current with none open. The owner keeps a selection per asset; the desktop edits one asset at
/// a time, so its photograph's selection is the whole of what it previews.
pub(crate) fn shown_selection(
    state: Option<&EditorState>,
    session: &ClientSession,
) -> HistorySelection {
    state.map_or(HistorySelection::Current, |state| {
        session.preview.selection(&state.asset.id)
    })
}

/// Whether the desktop's photograph is at its current state, with none of its history previewed:
/// what editing it needs. With no photograph open nothing is previewed.
pub(crate) fn at_current(state: Option<&EditorState>, session: &ClientSession) -> bool {
    state.is_none_or(|state| session.preview.can_edit(&state.asset.id))
}

/// Why an edit cannot start now, in the words the status bar and a disabled section use: the
/// editable state ([`editable_refusal`]), then no request in flight ([`IN_FLIGHT`]). `None` is
/// editable. It is what the app refuses an edit with (a start taking the editable and busy halves)
/// when no draft is open, computed once per derivation into [`Inputs::edit_refusal`] for every
/// model that reads it.
pub(crate) fn edit_refusal(
    state: Option<&EditorState>,
    session: &ClientSession,
    busy: bool,
) -> Option<String> {
    editable_refusal(state, session)
        .or(busy.then_some(IN_FLIGHT))
        .map(str::to_owned)
}

/// The crop section's own options, which this desktop holds and sends only as the draft they
/// shape: the two extents the `custom` ratio preset reads, and the Straighten guide, Option and
/// Space modifiers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CropSection {
    pub(crate) custom: (String, String),
    /// The module disclosures to restore when the crop draft ends, including implicit defaults.
    pub(crate) previous_expanded: Option<BTreeMap<String, bool>>,
    /// The one-shot Straighten tool: a drag draws a levelling line, then returns to crop handles.
    pub(crate) guide: bool,
    /// The entry an angle has been asked for with Auto, until the answer arrives.
    pub(crate) levelling: Option<luxforge_core::EntryId>,
    /// Option (Alt) is held, so a handle scales uniformly about the centre.
    pub(crate) option: bool,
    /// Space is held, so a drag pans instead of touching the draft.
    pub(crate) space: bool,
}

impl Default for CropSection {
    fn default() -> Self {
        Self {
            custom: ("5".into(), "4".into()),
            previous_expanded: None,
            guide: false,
            levelling: None,
            option: false,
            space: false,
        }
    }
}

/// The version chip row's naming form: the name typed, and whether the "+" chip has revealed it.
#[derive(Clone, Debug, Default)]
pub(crate) struct VersionForm {
    pub(crate) name: String,
    pub(crate) open: bool,
}

/// This desktop's own view state: the window, the zoom and the local pan, the open menu, the
/// developer gallery page and whether a native file dialog is up. No other client sees any of it
/// but the zoom and the pan, which the owner's session holds and this follows.
#[derive(Clone, Debug)]
pub(crate) struct ViewState {
    /// The window's logical size, from the launch size, every resize event and every interface
    /// size change since, which with the panels and the display scale decides what Fit comes to as
    /// a percentage.
    pub(crate) window: (f32, f32),
    /// The window fills the screen, so the title bar holds no traffic lights to leave room for.
    pub(crate) fullscreen: bool,
    /// Whether this launch remembers the window's frame, and whether the close has asked for it.
    pub(crate) memory: crate::window_frame::WindowMemory,
    /// Physical pixels per logical pixel: the system's factor times the interface size. Every
    /// physical-pixel computation reads this one, so 100% zoom stays one source pixel per display
    /// pixel at any interface size. Written through [`Self::set_system_scale_factor`] and
    /// [`Self::set_interface_size`].
    pub(crate) scale_factor: f32,
    /// The system's own scale factor for the window, as the window reports it.
    pub(crate) system_scale_factor: f32,
    /// The interface size the layout is drawn at, in percent of the system's scale: Iced's
    /// application scale factor ([`Self::interface_scale`]).
    pub(crate) interface_size: u16,
    /// The colour around the photograph.
    pub(crate) canvas_background: CanvasBackground,
    /// The zoom field's text.
    pub(crate) zoom: String,
    /// The title bar's percentage segment has been opened for typing a zoom.
    pub(crate) zoom_editing: bool,
    /// Counts the zoom steps taken from the keyboard; each one shows the zoom stops for a moment,
    /// so the thumb is seen to move.
    pub(crate) zoom_reveal: u64,
    pub(crate) menu: Option<MenuTarget>,
    pub(crate) copy_settings: copy_settings::CopySettings,
    /// The developer components gallery page shown instead of the workspace, or `None` for the
    /// editor. The owner does not hold it.
    pub(crate) gallery: Option<usize>,
    /// A native file dialog is open.
    pub(crate) picker_open: bool,
    /// The latest scrollable offset is local immediately; the session's pan can be one round trip
    /// old.
    pub(crate) local_pan: (f32, f32),
    /// The session's pan: scroll events arrive faster than round trips complete, so one request is
    /// in flight and only the newest position waits.
    pub(crate) pan: Coalesce<(f32, f32)>,
    /// Where the pointer is over the canvas, which the canvas writes as the pointer moves so that
    /// a zoom key can read it without a message for every move.
    pub(crate) pointer: std::rc::Rc<std::cell::Cell<Option<(f32, f32)>>>,
    /// Space is held in a mode whose canvas takes the presses, so a drag pans instead.
    pub(crate) pan_held: bool,
}

impl ViewState {
    /// The view state a window of this logical size opens with.
    pub(crate) fn new(window: (f32, f32)) -> Self {
        Self {
            window,
            fullscreen: false,
            memory: Default::default(),
            scale_factor: 1.0,
            system_scale_factor: 1.0,
            interface_size: DEFAULT_INTERFACE_SIZE,
            canvas_background: CanvasBackground::default(),
            zoom: "100".into(),
            zoom_editing: false,
            zoom_reveal: 0,
            menu: None,
            copy_settings: Default::default(),
            gallery: None,
            picker_open: false,
            local_pan: (0.0, 0.0),
            pan: Coalesce::default(),
            pointer: Default::default(),
            pan_held: false,
        }
    }

    /// The interface size as Iced's application scale factor: logical pixels are this many of the
    /// system's points.
    pub(crate) fn interface_scale(&self) -> f32 {
        f32::from(self.interface_size) / 100.0
    }

    /// Take up the system's scale factor for the window.
    pub(crate) fn set_system_scale_factor(&mut self, scale: f32) {
        if scale.is_finite() && scale > 0.0 {
            self.system_scale_factor = scale;
            self.scale_factor = scale * self.interface_scale();
        }
    }

    /// Draw the interface at `size` percent, or at the system's own scale for a size this build
    /// does not offer. The window keeps its size in the system's points, so its logical size, which
    /// Iced reports no resize for, shrinks or grows by the change, and the physical factor follows.
    pub(crate) fn set_interface_size(&mut self, size: u16) {
        let size = if INTERFACE_SIZES.contains(&size) {
            size
        } else {
            DEFAULT_INTERFACE_SIZE
        };
        if size == self.interface_size {
            return;
        }
        let ratio = f32::from(self.interface_size) / f32::from(size);
        self.window = (self.window.0 * ratio, self.window.1 * ratio);
        self.interface_size = size;
        self.scale_factor = self.system_scale_factor * self.interface_scale();
    }
}

/// Everything the models are derived from, borrowed for one derivation.
pub(crate) struct Inputs<'a> {
    /// The open photograph: its state, history, versions and lineage, the displayed entry's recipe
    /// rows and masks, and the current entry's rows, whose `neutral` a section's edited dot reads.
    pub(crate) document: &'a document::Document,
    pub(crate) modules: &'a [ModuleDescriptor],
    pub(crate) modules_ready: bool,
    /// The person's module layout and what every region derives from it: which modules are on, the
    /// panel's and the strip's orders, and who holds each letter.
    pub(crate) layout: &'a module_layout::EffectiveLayout,
    pub(crate) fields: &'a Fields,
    /// Local presentation state for generated controls; it never enters the recipe.
    pub(crate) control_ui: &'a tools::ControlsUi,
    /// The (action, parameter) whose value is being typed.
    pub(crate) editing: Option<&'a (String, String)>,
    /// The (action, parameter) whose slider is being dragged.
    pub(crate) dragging: Option<&'a (String, String)>,
    /// Sections the person collapsed or expanded; everything else follows the default.
    pub(crate) expanded: &'a BTreeMap<String, bool>,
    /// The open slider, mask or crop gesture's core draft is conflicted: something else committed
    /// since it was based, and its commit waits for Discard or Reapply.
    pub(crate) gesture_conflicted: bool,
    /// What the open gesture is called — a slider draft, a mask gesture or a crop draft — for the
    /// one Changed elsewhere notice every kind shares.
    pub(crate) gesture: Option<&'static str>,
    /// Why the open gesture cannot be applied now: the app's one release refusal, which Enter,
    /// a pointer release and every Apply button answer to. A button reads this rather than a rule
    /// of its own, so it never reads enabled while the app would refuse the request.
    pub(crate) apply_refusal: Option<String>,
    /// Why a preset cannot be applied, why the components gallery cannot open, and why Undo, Redo
    /// and Restore cannot run, while this client's one draft is held — the one refusal every such
    /// start answers to.
    pub(crate) preset_refusal: Option<String>,
    pub(crate) gallery_refusal: Option<String>,
    pub(crate) history_refusal: Option<String>,
    /// Why nothing can be edited now ([`edit_refusal`]), computed once per derivation: the title
    /// bar's Undo and Redo, the canvas's modes and picks, every module section and the Masks panel
    /// read this answer rather than a rule of their own.
    pub(crate) edit_refusal: Option<String>,
    pub(crate) draft: Option<&'a CropDraft>,
    /// The Masks panel's own state: the open mask and component, the hovered row, the hidden
    /// overlays, the next mode and brush, typing, drag and the delivered thumbnails.
    pub(crate) mask_panel: &'a masks::MaskPanel,
    /// The open mask shape gesture.
    pub(crate) mask_draft: Option<&'a MaskDraft>,
    /// The Corrections workspace's view state and list.
    pub(crate) corrections: &'a corrections::CorrectionsPanel,
    /// What the open Corrections gesture is, for the band's drafting row and the draft bar.
    pub(crate) correction_draft: Option<corrections::DraftingCorrection>,
    /// The content stage's size the Corrections readouts measure pixels against.
    pub(crate) correction_content: Option<(u32, u32)>,
    /// The Remove mode's selection, jobs and candidates.
    pub(crate) remove: &'a remove::RemovePanel,
    /// The object-picking session a tool has armed, and the selections this desktop runs.
    pub(crate) object_pick: Option<&'a crate::object_pick::ObjectPick>,
    pub(crate) object_selects: &'a crate::object_pick::ObjectSelects,
    /// The mask the generated module sections are bound to, which is what a masked slider edits.
    /// `None` binds them to the global layer, as they have always been.
    pub(crate) target: Option<&'a MaskId>,
    /// The draft's own input stage is on the GPU and the current state is shown.
    pub(crate) drafting: bool,
    /// The crop section's own options.
    pub(crate) crop_section: &'a CropSection,
    pub(crate) session: &'a ClientSession,
    pub(crate) status: &'a str,
    pub(crate) busy: bool,
    pub(crate) can_open: bool,
    /// An export can start: the app's export refusal has nothing to say.
    pub(crate) can_export: bool,
    /// The stale frozen patches an export is held for, until Export anyway or Cancel.
    pub(crate) export_held: Option<&'a [luxforge_core::StaleCorrection]>,
    /// The open Export sheet.
    pub(crate) export_sheet: Option<&'a export_sheet::ExportSheet>,
    /// The export presets as `export.presets.list` last answered, or `None` before it has.
    pub(crate) export_presets: Option<&'a [luxforge_core::ExportPreset]>,
    /// The last export the person started, which Export again repeats.
    pub(crate) export_last: Option<&'a luxforge_core::preferences::ExportLast>,
    /// This window's export, while the status bar shows its progress.
    pub(crate) export_progress: Option<long_work::BusiestJob>,
    /// Developer mode is active (debug build or `--developer`), so diagnostic UI is listed.
    pub(crate) developer: bool,
    pub(crate) compare_held: bool,
    /// This desktop's own view state: window, zoom, menu.
    pub(crate) view_state: &'a ViewState,
    /// The command palette.
    pub(crate) palette: &'a palette::Palette,
    /// The Settings sheet.
    pub(crate) settings: &'a settings::Settings,
    /// Usage statistics: the startup notice and the Privacy tab.
    pub(crate) usage: &'a usage::Usage,
    /// Automatic updates: the offer and Settings › General's Updates group.
    pub(crate) updates: &'a update::Updates,
    /// The person's preferences and the writes outstanding.
    pub(crate) preferences: &'a preferences::PreferenceWriter,
    /// The theme library and the theme on screen.
    pub(crate) themes: &'a themes::Themes,
    /// The version chip row's naming form.
    pub(crate) version_form: &'a VersionForm,
    pub(crate) dimensions: Option<(u32, u32)>,
    /// A preview is on the GPU.
    pub(crate) photo: bool,
    /// Live API clients, or `None` when the local server could not start on this host.
    pub(crate) clients: Option<usize>,
    /// A preview job is in flight or its pixels are still being uploaded.
    pub(crate) rendering: bool,
    /// How long the frame on the photo surface took to render, measured on the preview worker for
    /// that frame's own phase. `None` before any frame is on screen.
    pub(crate) render: Option<status::RenderTime>,
    /// While the photograph on screen is the GPU stage's output, the interface thread's time to
    /// prepare that frame, in microseconds; `None` while it is a CPU frame.
    pub(crate) gpu_frame_us: Option<u64>,
    /// That GPU frame is the committed stack at rest, the GPU's render of it, rather than a
    /// gesture's preview.
    pub(crate) gpu_at_rest: bool,
    /// While the GPU preview is on and the open gesture's latest tick took the CPU path, why: what
    /// the status bar's notice is derived from ([`status::CpuReason::notice`]).
    pub(crate) cpu_reason: Option<status::CpuReason<'a>>,
    /// The photograph at rest is the reference renderer's frame because the GPU's picture at rest
    /// is compiling its programs ([`status::rest_compiling_notice`]).
    pub(crate) rest_compiling: bool,
    /// A long render's progress, while it earns the bar over the photograph
    /// ([`canvas::render_bar`]).
    pub(crate) render_bar: Option<canvas::RenderBar>,
    /// A comparison has waited past [`canvas::COMPARE_LOADING_DELAY`] for a picture it needs
    /// ([`canvas::CompareLoading`]).
    pub(crate) compare_loading: bool,
    /// The last preview failure, cleared by the next successful upload.
    pub(crate) render_error: Option<&'a luxforge_core::Error>,
    /// The report the desktop's own preview worker reduced for the displayed frame, with the
    /// identity and generation it arrived under. `None` before the first one arrives.
    pub(crate) analysis: Option<&'a histogram::Analysis>,
    /// A newer generation is in flight, so the report above is one frame behind.
    pub(crate) analysis_updating: bool,
    /// The preset library as `preset.list` last answered it.
    pub(crate) presets: &'a presets::PresetLibrary,
    /// The Presets section's create form.
    pub(crate) preset_form: &'a presets::PresetForm,
    /// What the desktop knows about every capability-declaring module, and the open consent
    /// notice.
    pub(crate) capabilities: &'a capabilities::CapabilityStore,
    /// The Performance section is expanded, which is local to this client and this launch.
    pub(crate) performance_expanded: bool,
    /// What the Performance section's sampler has read since it last started sampling.
    pub(crate) performance: &'a performance::PerformanceHistory,
    /// The Select workspace's state: which workspace is shown, what Select last read and its own
    /// choices.
    pub(crate) select: &'a select::SelectState,
    /// The Select introduction: who it is shown to, its first showing and whether the ? showed it
    /// again.
    pub(crate) introduction: &'a select_introduction::Introduction,
    /// Long-running work: the board as last read, each job's rate and the view waiting on a job.
    pub(crate) long_work: &'a long_work::LongWorkState,
    /// Developing picks and the filmstrip: Develop N's confirmation, a Develop running, the
    /// filmstrip, and the cached preview drawn while a photograph of it prepares.
    pub(crate) develop: &'a develop::DevelopState,
}

impl Inputs<'_> {
    /// A mask creation or a gradient being placed owns the other controls until it commits or is
    /// cancelled.
    pub(crate) fn mask_tool_owns_controls(&self) -> bool {
        self.mask_draft
            .is_some_and(crate::mask_draft::MaskDraft::owns_controls)
    }
}

/// The whole screen as plain data, derived again after every message.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Workspace {
    pub(crate) copy_settings: copy_settings::CopyModel,
    pub(crate) title: title::TitleBarModel,
    pub(crate) panel: panel::StatePanelModel,
    pub(crate) canvas: canvas::CanvasModel,
    pub(crate) tools: tools::ToolsModel,
    pub(crate) masks: masks::MasksModel,
    /// The Corrections band, drawn under the histogram while its mode is active.
    pub(crate) corrections: corrections::CorrectionsModel,
    pub(crate) histogram: histogram::HistogramModel,
    pub(crate) status: status::StatusBarModel,
    pub(crate) palette: palette::PaletteModel,
    pub(crate) settings: settings::SettingsModel,
    /// The usage statistics startup notice, while it is on screen.
    pub(crate) usage_notice: Option<usage::UsageNotice>,
    /// The update offer, while there is one to show.
    pub(crate) update_notice: Option<update::UpdateNotice>,
    /// The move into Applications question, while it is on screen.
    pub(crate) move_notice: Option<move_to_applications::MoveNotice>,
    /// The Select introduction, while it is on screen.
    pub(crate) select_introduction: Option<select_introduction::IntroductionModel>,
    /// The state panel's pinned last block. It keeps itself across derivations and is rebuilt only
    /// when a sample lands or the section opens or closes.
    pub(crate) performance: performance::PerformanceModel,
    /// The Select workspace, empty while Develop is shown.
    pub(crate) select: select::SelectModel,
    /// Long-running work: the status bar's busiest job and Select's progress sheet.
    pub(crate) long_work: long_work::LongWorkModel,
    /// Develop N's confirmation and progress, the filmstrip and the cached preview's words.
    pub(crate) develop: develop::DevelopModel,
    /// The Export sheet, while it is open.
    pub(crate) export_sheet: Option<export_sheet::ExportSheetModel>,
    /// A download's setup sheet, while it asks.
    pub(crate) setup_sheet: Option<setup_sheet::SetupSheet>,
}

impl Workspace {
    /// Derive every region from these inputs, after every message. Each region is rebuilt whole
    /// from them; the histogram reuses its plotted bins while it describes the same render, and
    /// the Performance section is rebuilt only when a sample lands or it opens or closes, which
    /// keeps its sparklines' version.
    pub(crate) fn derive(&mut self, inputs: &Inputs<'_>) {
        self.title = title::derive(inputs);
        self.panel = panel::derive(inputs);
        self.performance.refresh(inputs);
        self.canvas = canvas::derive(inputs);
        self.masks = masks::derive(inputs);
        self.corrections = corrections::derive(inputs);
        self.tools = tools::derive(inputs);
        self.histogram = histogram::derive(inputs, &self.histogram);
        self.status = status::derive(inputs);
        // The panel draws sections unless Mask mode's list has no mask open to bind them to, or
        // the Corrections band stands in for them.
        let sections_shown =
            !(self.corrections.active || (self.canvas.mask_panel && self.masks.selected.is_none()));
        self.palette = palette::derive(inputs, &self.tools, sections_shown);
        self.select = select::derive(inputs);
        self.long_work = long_work::derive(inputs);
        self.long_work.export = inputs.export_progress.clone();
        self.export_sheet = export_sheet::model(
            inputs.export_sheet,
            inputs.export_presets,
            inputs.select.home.as_deref(),
        );
        let progress = inputs
            .develop
            .developing
            .as_ref()
            .and_then(|developing| developing.job.as_deref())
            .and_then(|job| inputs.long_work.job(job))
            .map(|job| develop::JobProgress {
                fraction: job
                    .entry
                    .progress
                    .as_ref()
                    .and_then(|progress| progress.fraction),
                phase: job.entry.phase.as_deref(),
                message: job
                    .entry
                    .progress
                    .as_ref()
                    .and_then(|progress| progress.message.as_deref()),
            })
            .unwrap_or_default();
        self.develop = develop::derive(inputs.develop, progress);
        self.develop.can_enter |=
            inputs.select.catalog.develop_folder.is_some() || inputs.document.state.is_some();
        self.settings = settings::derive(
            inputs.settings,
            inputs.preferences,
            inputs.themes,
            inputs.view_state,
            inputs.usage,
            settings::ModelInputs {
                modules: inputs.modules,
                capabilities: inputs.capabilities,
            },
            inputs.updates,
        );
        self.usage_notice = usage::notice(inputs.usage);
        // The update offer waits while the Select introduction is up, so a first launch shows one
        // thing at a time.
        self.update_notice = update::notice(inputs.updates).filter(|_| !inputs.introduction.open());
        // Add a folder… is offered once both lists are read and empty, so it never shows and then
        // goes as they arrive.
        let nothing_indexed = inputs
            .select
            .indexed
            .as_ref()
            .is_some_and(|indexed| indexed.folders.is_empty())
            && inputs
                .select
                .cards
                .as_ref()
                .is_some_and(|cards| cards.cards.is_empty());
        // Each sheet is derived only where it is drawn: the introduction over Select, a setup
        // sheet over Develop's workspace.
        let select_shown = inputs.select.shown == select::Shown::Select;
        self.select_introduction = select_introduction::model(
            inputs.introduction,
            nothing_indexed,
            inputs.view_state.window.0,
        )
        .filter(|_| select_shown);
        self.setup_sheet = setup_sheet::derive(inputs).filter(|_| !select_shown);
    }

    /// Whether something is open over the canvas: the palette, the Settings sheet, a setup sheet, a
    /// menu (a popover's or a context menu's) or one of copy settings' chooser, menu, confirmation
    /// and report. A press on the photograph then closes it rather than painting, so the canvas draws
    /// no brush cursor and leaves the pointer to the system ([`canvas::CanvasModel::covered`]).
    pub(crate) fn covers_canvas(&self) -> bool {
        self.palette.open
            || self.settings.open.is_some()
            || self.export_sheet.is_some()
            || self.setup_sheet.is_some()
            || self.tools.menu.is_some()
            || self.copy_settings.menu.is_some()
            || self.copy_settings.report.is_some()
            || self.copy_settings.state.confirm.is_some()
            || self.copy_settings.state.chooser.is_some()
    }

    /// Every picker control the panel derived, by the module whose pick mode it selects, with the
    /// label it shows and whether it reads selected. A captured frame carries it so the rendered
    /// button can be checked against what the model said it should be. `sections` are the tools
    /// panel's sections with their control models, those of a collapsed section built on demand
    /// ([`tools::ToolsModel::with_controls`]), so the report lists every section's pickers.
    pub(crate) fn pickers(sections: &[tools::SectionControls<'_>]) -> serde_json::Value {
        serde_json::Value::Object(
            sections
                .iter()
                .flat_map(|reported| tools::pickers_in(&reported.controls))
                .map(|picker| {
                    (
                        picker.module_id.clone(),
                        serde_json::json!({
                            "label": picker.label,
                            "title": picker.title,
                            "shortcut": picker.shortcut,
                            "selected": picker.selected,
                            "enabled": picker.enabled,
                        }),
                    )
                })
                .collect(),
        )
    }

    /// Every section's controls in the order the panel draws them, each with its kind and label
    /// and what it addresses: a slider's action, parameter and unit, a button's action and a
    /// picker's mode. The correlated evidence state reads which controls a section shows, and
    /// where a variant put another module's control in a declared control's place. `sections` are
    /// the sections with their control models, a collapsed section's built on demand
    /// ([`tools::ToolsModel::with_controls`]): the report lists every section, drawn or not.
    pub(crate) fn section_controls(sections: &[tools::SectionControls<'_>]) -> serde_json::Value {
        use serde_json::json;
        serde_json::Value::Object(
            sections
                .iter()
                .map(|reported| {
                    let section = reported.section;
                    let controls = control_tree::walk(&reported.controls)
                        .filter_map(|control| match control {
                            tools::ControlModel::Group(group) => {
                                Some(json!({"kind": "group", "label": group.label, "enabled": group.enabled, "unavailable": group.unavailable}))
                            }
                            // A slider its control's condition disables adds `enabled: false`.
                            tools::ControlModel::Slider(slider) => {
                                let mut reported = json!({
                                    "kind": "number", "label": slider.label,
                                    "action": slider.action, "parameter": slider.parameter,
                                    "unit": slider.unit,
                                });
                                if !slider.enabled {
                                    reported["enabled"] = json!(false);
                                }
                                Some(reported)
                            }
                            tools::ControlModel::Range(range) => Some(json!({
                                "kind": "range", "label": range.label, "action": range.action,
                                "parameters": range.fields()
                                    .map(|field| field.parameter.as_str())
                                    .collect::<Vec<_>>(),
                            })),
                            tools::ControlModel::Action(action) => Some(json!({
                                "kind": "action", "label": action.label, "action": action.action, "runnable": action.runnable, "reason": action.reason, "explanation": action.explanation,
                            })),
                            tools::ControlModel::QueryChoice(choice) => Some(json!({"kind":"query-choice", "label":choice.control.label, "action":choice.control.action, "query":choice.control.query})),
                            tools::ControlModel::Picker(picker) => Some(json!({
                                "kind": "picker", "label": picker.label, "mode": picker.module_id,
                            })),
                            _ => None,
                        })
                        .collect();
                    (
                        section.module_id.clone(),
                        serde_json::Value::Array(controls),
                    )
                })
                .collect(),
        )
    }

    /// Which sections' bands carry the edited dot, for the correlated evidence state.
    pub(crate) fn active(&self) -> serde_json::Value {
        serde_json::Value::Object(
            self.tools
                .all()
                .map(|section| {
                    (
                        section.module_id.clone(),
                        serde_json::Value::from(section.active),
                    )
                })
                .collect(),
        )
    }

    /// Which sections' bands carry a scope chip, and the mask it names, for the correlated evidence
    /// state. Only sections with a chip are listed, so outside Mask mode it is empty.
    pub(crate) fn scopes(&self) -> serde_json::Value {
        serde_json::Value::Object(
            self.tools
                .all()
                .filter_map(|section| {
                    section.scope.as_ref().map(|scope| {
                        (
                            section.module_id.clone(),
                            serde_json::Value::from(scope.as_str()),
                        )
                    })
                })
                .collect(),
        )
    }

    /// Which sections are expanded, for the correlated evidence state.
    pub(crate) fn expanded(&self) -> serde_json::Value {
        serde_json::Value::Object(
            self.tools
                .all()
                .map(|section| {
                    (
                        section.module_id.clone(),
                        serde_json::Value::from(section.expanded),
                    )
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        panel::Marker,
        tools::{ControlModel, ValueEdit},
        *,
    };
    use crate::state::testing::{
        controls_descriptor, crop_descriptor, crop_layer, descriptors, entry, listed,
        tabs_descriptor,
    };
    use luxforge_core::{
        AssetId, AssetRecord, Availability, ComponentId, ComponentMode, CropPayload, EntryId,
        HistoryPage, Orientation, POINTER_MODE, mask::commands::MaskListing,
    };
    use serde_json::json;
    use std::{collections::HashSet, path::PathBuf};

    /// The pieces a derivation borrows, owned by the test so `Inputs` can point at them.
    struct Scene {
        document: document::Document,
        /// The whole entries behind the page's rows, where the displayed entry's layers are read.
        stacks: Vec<luxforge_core::HistoryEntry>,
        modules: Vec<ModuleDescriptor>,
        layout: module_layout::EffectiveLayout,
        fields: Fields,
        control_ui: tools::ControlsUi,
        editing: Option<(String, String)>,
        dragging: Option<(String, String)>,
        expanded: BTreeMap<String, bool>,
        draft: Option<CropDraft>,
        /// The open crop draft's core draft is conflicted.
        crop_conflicted: bool,
        /// What the app's release refusal answers for the open gesture.
        apply_refusal: Option<String>,
        mask_panel: masks::MaskPanel,
        crop_section: CropSection,
        mask_draft: Option<MaskDraft>,
        corrections: corrections::CorrectionsPanel,
        remove: remove::RemovePanel,
        session: ClientSession,
        status: String,
        busy: bool,
        developer: bool,
        render_error: Option<luxforge_core::Error>,
        analysis: Option<histogram::Analysis>,
        analysis_updating: bool,
        view_state: ViewState,
        presets: presets::PresetLibrary,
        preset_form: presets::PresetForm,
        /// An open slider gesture's (action, parameter, conflicted).
        slider_draft: Option<(String, String, bool)>,
        capabilities: capabilities::CapabilityStore,
        performance_expanded: bool,
        performance: performance::PerformanceHistory,
        palette: palette::Palette,
        settings: settings::Settings,
        usage: usage::Usage,
        updates: update::Updates,
        introduction: select_introduction::Introduction,
        preferences: preferences::PreferenceWriter,
        themes: themes::Themes,
        version_form: VersionForm,
        select: select::SelectState,
        long_work: long_work::LongWorkState,
        develop: develop::DevelopState,
    }

    impl Scene {
        fn new(modules: Vec<ModuleDescriptor>) -> Self {
            let fields = Fields::seeded(&modules);
            let mut layout = module_layout::EffectiveLayout::default();
            layout.adopt_descriptors(&modules);
            Self {
                document: document::Document::default(),
                stacks: Vec::new(),
                modules,
                layout,
                fields,
                control_ui: tools::ControlsUi::default(),
                editing: None,
                dragging: None,
                expanded: BTreeMap::new(),
                draft: None,
                crop_conflicted: false,
                apply_refusal: None,
                mask_panel: masks::MaskPanel::default(),
                crop_section: CropSection::default(),
                mask_draft: None,
                corrections: corrections::CorrectionsPanel::default(),
                remove: remove::RemovePanel::default(),
                session: ClientSession::default(),
                status: "ready".into(),
                busy: false,
                developer: false,
                render_error: None,
                analysis: None,
                analysis_updating: false,
                view_state: ViewState {
                    scale_factor: 2.0,
                    system_scale_factor: 2.0,
                    ..ViewState::new((1440.0, 900.0))
                },
                presets: presets::PresetLibrary::default(),
                preset_form: presets::PresetForm::default(),
                slider_draft: None,
                capabilities: capabilities::CapabilityStore::default(),
                performance_expanded: false,
                performance: performance::PerformanceHistory::default(),
                palette: palette::Palette::default(),
                settings: settings::Settings::default(),
                usage: usage::Usage::default(),
                updates: update::Updates::default(),
                introduction: select_introduction::Introduction::new(false),
                preferences: preferences::PreferenceWriter::default(),
                themes: themes::Themes::default(),
                version_form: VersionForm::default(),
                select: select::SelectState::default(),
                long_work: long_work::LongWorkState::default(),
                develop: develop::DevelopState::default(),
            }
        }

        /// The `modules.manager` experiment on, as the host lists it.
        fn with_manager(mut self) -> Self {
            self.settings.flags = Some(
                serde_json::from_value(json!({
                    "flags": [{"id": "modules.manager", "title": "Module manager",
                               "description": "Shows Settings › Modules.", "kind": "toggle",
                               "applies": "live", "default": false, "value": true,
                               "stored": true}],
                    "unrecognized": []
                }))
                .expect("a flag listing"),
            );
            self
        }

        /// One asset open at that revision with those layers, and one history entry for it.
        fn opened(mut self, layers: Vec<luxforge_core::Layer>) -> Self {
            let asset = AssetId::new();
            let mut current = entry(&asset, 3, None);
            current.label = "Crop 4:5".into();
            current.actor = "agent".into();
            for layer in layers {
                current.snapshot = current.snapshot.append(layer).expect("a valid stack");
            }
            self.document.display_entry = Some(current.id.clone());
            self.document.current_recipe = Some(crate::state::testing::described(&current));
            self.document.lineage.insert(current.id.clone());
            self.document.history = HistoryPage {
                entries: vec![luxforge_core::HistoryRow::from(&current)],
                next_before_sequence: None,
            };
            self.stacks = vec![current.clone()];
            self.document.state = Some(EditorState {
                asset: AssetRecord {
                    id: asset,
                    source_root: PathBuf::new(),
                    locator: PathBuf::from("photo.jpg"),
                    fingerprint: "f".into(),
                    file_identity: "i".into(),
                    byte_len: 0,
                    width: 1,
                    height: 1,
                    source: luxforge_core::SourceKind::Jpeg,
                },
                revision: 3,
                current_entry: current,
                redo: Vec::new(),
            });
            self
        }

        fn inputs(&self) -> Inputs<'_> {
            Inputs {
                document: &self.document,
                modules: &self.modules,
                modules_ready: true,
                layout: &self.layout,
                fields: &self.fields,
                control_ui: &self.control_ui,
                editing: self.editing.as_ref(),
                dragging: self.dragging.as_ref(),
                expanded: &self.expanded,
                gesture_conflicted: self.crop_conflicted
                    || self
                        .slider_draft
                        .as_ref()
                        .is_some_and(|(_, _, conflicted)| *conflicted),
                gesture: if self.slider_draft.is_some() {
                    Some("slider draft")
                } else if self.mask_draft.is_some() {
                    Some("mask gesture")
                } else {
                    self.draft.as_ref().map(|_| "crop draft")
                },
                apply_refusal: self.apply_refusal.clone(),
                preset_refusal: (self.slider_draft.is_some() || self.draft.is_some())
                    .then(|| "Finish the open draft before applying a preset".to_owned()),
                gallery_refusal: (self.slider_draft.is_some() || self.draft.is_some())
                    .then(|| "Finish the open draft before opening Components".to_owned()),
                history_refusal: (self.slider_draft.is_some() || self.draft.is_some()).then(|| {
                    "Finish the open draft before undoing, redoing or restoring".to_owned()
                }),
                edit_refusal: edit_refusal(self.document.state.as_ref(), &self.session, self.busy),
                draft: self.draft.as_ref(),
                mask_panel: &self.mask_panel,
                mask_draft: self.mask_draft.as_ref(),
                corrections: &self.corrections,
                correction_draft: None,
                correction_content: None,
                remove: &self.remove,
                object_pick: None,
                object_selects: &crate::object_pick::NO_SELECTS,
                target: self
                    .mask_panel
                    .selected_mask
                    .as_ref()
                    .filter(|_| crate::state::canvas::mask_workspace(&self.session.workspace.mode)),
                drafting: self.draft.is_some(),
                crop_section: &self.crop_section,
                session: &self.session,
                status: &self.status,
                busy: self.busy,
                can_open: true,
                can_export: true,
                export_held: None,
                export_sheet: None,
                export_presets: None,
                export_last: None,
                export_progress: None,
                developer: self.developer,
                compare_held: false,
                view_state: &self.view_state,
                palette: &self.palette,
                settings: &self.settings,
                usage: &self.usage,
                updates: &self.updates,
                introduction: &self.introduction,
                preferences: &self.preferences,
                themes: &self.themes,
                version_form: &self.version_form,
                dimensions: Some((480, 320)),
                photo: true,
                clients: Some(1),
                rendering: false,
                render_bar: None,
                compare_loading: false,
                render: Some(status::RenderTime {
                    ms: 41.0,
                    approximate: false,
                }),
                gpu_frame_us: None,
                gpu_at_rest: false,
                cpu_reason: None,
                rest_compiling: false,
                render_error: self.render_error.as_ref(),
                analysis: self.analysis.as_ref(),
                analysis_updating: self.analysis_updating,
                presets: &self.presets,
                preset_form: &self.preset_form,
                capabilities: &self.capabilities,
                performance_expanded: self.performance_expanded,
                performance: &self.performance,
                select: &self.select,
                long_work: &self.long_work,
                develop: &self.develop,
            }
        }

        fn derive(&self) -> Workspace {
            let mut workspace = Workspace::default();
            workspace.derive(&self.inputs());
            workspace
        }

        /// Give the scene the owner's `recipe.describe` rows for whichever entry it displays,
        /// described against the open asset's extents, input stages included.
        fn describe_displayed(&mut self) {
            let displayed = self
                .document
                .display_entry
                .as_ref()
                .expect("a displayed entry");
            let asset = &self.document.state.as_ref().expect("an open asset").asset;
            let entry = self
                .stacks
                .iter()
                .find(|entry| &entry.id == displayed)
                .expect("the displayed entry's stack");
            self.document.recipe = Some(crate::state::testing::described_at(
                entry,
                (asset.width, asset.height),
            ));
        }

        /// Add one entry's row to the loaded page, and its stack to what the scene can display.
        fn list(&mut self, entry: luxforge_core::HistoryEntry) {
            self.document
                .history
                .entries
                .push(luxforge_core::HistoryRow::from(&entry));
            self.stacks.push(entry);
        }

        /// Every module's section expanded, as the panel draws it when a person opens each: the
        /// control models exist only for a section that shows them, so a test that reads a
        /// section's controls expands it first.
        fn all_expanded(mut self) -> Self {
            for module in &self.modules {
                self.expanded.insert(module.id.clone(), true);
            }
            self
        }

        /// The open asset's source dimensions, which the crop layer's input stage starts from, and
        /// the displayed entry's rows described against them.
        fn sized(mut self, width: u32, height: u32) -> Self {
            let asset = &mut self.document.state.as_mut().expect("an open asset").asset;
            asset.width = width;
            asset.height = height;
            self.describe_displayed();
            self
        }
    }

    fn section<'a>(workspace: &'a Workspace, id: &str) -> &'a tools::SectionModel {
        workspace
            .tools
            .all()
            .find(|section| section.module_id == id)
            .unwrap_or_else(|| panic!("no section for {id}"))
    }

    /// The Performance section is rebuilt only when a sample lands or it opens or closes: every
    /// other derivation — a drag re-derives dozens of times a second — leaves it, and so its
    /// sparklines' version, exactly as it was.
    #[test]
    fn the_performance_section_is_rebuilt_only_by_its_own_inputs() {
        let mut scene = Scene::new(descriptors());
        let mut workspace = scene.derive();
        assert!(!workspace.performance.expanded);
        assert!(workspace.performance.metrics.is_empty());

        scene.performance_expanded = true;
        scene.performance.clear();
        workspace.derive(&scene.inputs());
        assert!(workspace.performance.expanded);
        assert_eq!(workspace.performance.metrics.len(), 3);
        let version = workspace.performance.version;

        scene.status = "Something else changed".into();
        scene.busy = true;
        workspace.derive(&scene.inputs());
        assert_eq!(workspace.performance.version, version);

        let budget = json!({"target_bytes": 0, "in_use_bytes": 0, "peak_bytes": 0});
        let sample: luxforge_core::resources::ResourceReport = serde_json::from_value(json!({
            "monotonic_ns": 1,
            "cpu": {"time_ns": 5, "logical_cpus": 14},
            "memory": {"kind": "footprint", "bytes": 1_523_000_000_u64},
            "gpu": {"time_ns": 1},
            "budgets": {"colour_scratch": budget, "spatial": budget}
        }))
        .unwrap();
        scene.performance.push(sample);
        workspace.derive(&scene.inputs());
        assert_ne!(workspace.performance.version, version);
        assert_eq!(workspace.performance.metrics[0].value, "1.42");

        scene.performance_expanded = false;
        workspace.derive(&scene.inputs());
        assert!(workspace.performance.metrics.is_empty(), "collapsed");
    }

    /// The Performance section's job rows and the status bar's job come from the one board read:
    /// after the read a wake asks for, both show the job that began, and after the read that finds
    /// it ended, neither shows it running — with no sample of the section's in between. A read
    /// rebuilds the open section's rows but not its sparklines, and nothing of the collapsed one.
    #[test]
    fn the_section_and_the_status_bar_show_the_same_board_read() {
        use luxforge_core::activity::{ActiveActivity, ActivityEntry, Outcome, RecentActivity};
        let indexing = ActivityEntry {
            id: 4,
            kind: "index.refresh".into(),
            label: "Indexing".into(),
            detail: Some("/Volumes/Archive/2026".into()),
            job_id: Some("job-4".into()),
            ..ActivityEntry::default()
        };
        let board = |active: Vec<ActiveActivity>, recent: Vec<RecentActivity>| {
            luxforge_core::ActivitySnapshot {
                active,
                recent,
                ..luxforge_core::ActivitySnapshot::default()
            }
        };
        let mut scene = Scene::new(descriptors());
        scene.performance_expanded = true;
        let mut workspace = scene.derive();
        let version = workspace.performance.version;
        assert_eq!(workspace.performance.jobs[0].label, "No background work");
        assert_eq!(workspace.long_work.busiest, None);

        // The read a wake asks for: the job has run long enough to show.
        scene.long_work.observe(board(
            vec![ActiveActivity {
                entry: indexing.clone(),
                elapsed_ms: 1_200,
            }],
            Vec::new(),
        ));
        workspace.derive(&scene.inputs());
        let busiest = workspace
            .long_work
            .busiest
            .clone()
            .expect("the status bar's job");
        let row = &workspace.performance.jobs[0];
        assert_eq!(
            (busiest.job_id.as_str(), busiest.label.as_str()),
            (
                row.work.as_ref().map_or("", |work| work.job_id.as_str()),
                row.label.as_str()
            ),
            "{row:?}"
        );
        assert_eq!(workspace.performance.caption.as_deref(), Some("1 job"));
        assert_eq!(
            workspace.performance.version, version,
            "the sparklines are left as they were"
        );

        // The read that finds it ended: neither shows it running.
        scene.long_work.observe(board(
            Vec::new(),
            vec![RecentActivity {
                entry: indexing,
                outcome: Outcome::Cancelled,
                duration_ms: 1_400,
                ended_ms_ago: 10,
            }],
        ));
        workspace.derive(&scene.inputs());
        assert_eq!(workspace.long_work.busiest, None);
        let row = &workspace.performance.jobs[0];
        assert!(!row.running && row.work.is_none(), "{row:?}");
        assert_eq!(row.detail.as_deref(), Some("Cancelled 1 s ago"));

        // Collapsed, a read changes nothing of the section.
        scene.performance_expanded = false;
        workspace.derive(&scene.inputs());
        let collapsed = workspace.performance.clone();
        scene.long_work.observe(board(Vec::new(), Vec::new()));
        workspace.derive(&scene.inputs());
        assert_eq!(workspace.performance, collapsed);
    }

    #[test]
    fn history_rows_carry_the_stored_label_actor_and_marker() {
        let scene = Scene::new(descriptors()).opened(Vec::new());
        let workspace = scene.derive();
        let row = &workspace.panel.history[0];
        assert_eq!(row.label, "Crop 4:5", "the stored label, not a rebuild");
        // The scene's entry is another client's, which the row names as an agent.
        assert_eq!(row.actor.as_deref(), Some("agent \u{b7} agent"));
        assert_eq!(row.marker, Marker::Current);
        assert!(!row.branch);
        assert!(workspace.panel.preview.is_none());

        // A history preview marks the displayed entry and offers the preview controls.
        let asset = scene
            .document
            .state
            .as_ref()
            .expect("an asset")
            .asset
            .id
            .clone();
        let older = entry(&asset, 1, None);
        let mut scene = scene;
        scene.list(older.clone());
        scene.document.display_entry = Some(older.id.clone());
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Entry(older.id.clone()),
        );
        let workspace = scene.derive();
        assert_eq!(workspace.panel.history[0].marker, Marker::Current);
        assert_eq!(workspace.panel.history[1].marker, Marker::Previewed);
        assert_eq!(
            workspace.panel.preview.map(|preview| preview.can_restore),
            Some(true)
        );
    }

    /// Restore commits, so the panel offers it only where the app's history refusal would let it
    /// run: never while a draft is held or a request is in flight. Return to current is a
    /// selection, which a held draft does not refuse.
    #[test]
    fn restore_is_disabled_while_the_history_refusal_holds() {
        let mut scene = Scene::new(descriptors()).opened(Vec::new());
        let asset = scene
            .document
            .state
            .as_ref()
            .expect("an asset")
            .asset
            .id
            .clone();
        let older = entry(&asset, 1, None);
        scene.list(older.clone());
        scene.document.display_entry = Some(older.id.clone());
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Entry(older.id),
        );
        let preview = |scene: &Scene| scene.derive().panel.preview.expect("preview controls");
        assert_eq!(
            preview(&scene),
            panel::PreviewControls {
                can_return: true,
                can_restore: true
            }
        );
        scene.slider_draft = Some(("fixture-set".into(), "amount".into(), false));
        assert!(scene.inputs().history_refusal.is_some());
        assert_eq!(
            preview(&scene),
            panel::PreviewControls {
                can_return: true,
                can_restore: false
            },
            "a held draft refuses Restore"
        );
        scene.slider_draft = None;
        scene.busy = true;
        let workspace = scene.derive();
        assert_eq!(
            workspace.panel.preview,
            Some(panel::PreviewControls {
                can_return: false,
                can_restore: false
            })
        );
        assert!(
            !workspace.panel.can_select,
            "no selection while a request is in flight"
        );
    }

    #[test]
    fn an_entry_off_the_lineage_is_marked_as_a_branch() {
        let mut scene = Scene::new(descriptors()).opened(Vec::new());
        let asset = scene
            .document
            .state
            .as_ref()
            .expect("an asset")
            .asset
            .id
            .clone();
        let abandoned = entry(&asset, 2, None);
        scene.list(abandoned.clone());
        assert!(
            scene.derive().panel.history[1].branch,
            "an entry the lineage walk never reached is a branch"
        );
        // Below a truncated lineage nothing can be called abandoned.
        scene.document.lineage_floor = Some(2);
        assert!(!scene.derive().panel.history[1].branch);
    }

    #[test]
    fn a_section_names_why_editing_is_disabled() {
        let crop = crop_descriptor();
        let mut scene = Scene::new(vec![crop.clone()]);
        assert_eq!(
            section(&scene.derive(), &crop.id)
                .disabled_reason
                .as_deref(),
            Some("No photo is open")
        );
        scene = scene.opened(Vec::new());
        assert!(section(&scene.derive(), &crop.id).enabled);
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Entry(EntryId::new()),
        );
        assert_eq!(
            section(&scene.derive(), &crop.id)
                .disabled_reason
                .as_deref(),
            Some(NOT_CURRENT)
        );
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Current,
        );
        scene.busy = true;
        assert_eq!(
            section(&scene.derive(), &crop.id)
                .disabled_reason
                .as_deref(),
            Some("Waiting for the last request")
        );
        scene.busy = false;
        scene.modules = vec![ModuleDescriptor {
            availability: Availability::Unavailable {
                reason: "disabled by --disable-module".into(),
            },
            ..crop.clone()
        }];
        let workspace = scene.derive();
        let disabled = section(&workspace, &crop.id);
        assert_eq!(
            disabled.unavailable.as_deref(),
            Some("disabled by --disable-module")
        );
        assert_eq!(
            disabled.disabled_reason.as_deref(),
            Some("disabled by --disable-module")
        );
        assert!(!disabled.enabled);
    }

    #[test]
    fn information_follows_selected_recipe_and_live_crop_instead_of_proxy_dimensions() {
        let mut scene = Scene::new(Vec::new()).opened(Vec::new()).sized(6000, 4000);
        assert!(information::derive(&scene.inputs()).is_none());
        scene.session.workspace.information = true;
        let full = information::derive(&scene.inputs()).unwrap();
        assert_eq!(full.dimensions, Some((6000, 4000)));
        assert!(!full.rows.iter().any(|(label, _)| *label == "Aperture"));
        assert!(!full.rows.iter().any(|(label, _)| *label == "Original"));
        // A selected historical crop is the recipe's own output, independent of the preview proxy.
        scene.document.recipe.as_mut().unwrap().output_stage = Some(luxforge_core::StageSize {
            width: 3000,
            height: 2000,
        });
        let cropped = information::derive(&scene.inputs()).unwrap();
        assert_eq!(cropped.dimensions, Some((3000, 2000)));
        assert!(
            cropped
                .rows
                .contains(&("Original", "6000 × 4000 px".into()))
        );
        scene.draft = Some(CropDraft::from_layer(
            luxforge_core::CropStage {
                width: 6000,
                height: 4000,
                angle: 0.0,
            },
            luxforge_core::CropPayload {
                x: 0.25,
                y: 0.25,
                width: 0.25,
                height: 0.5,
                angle: 0.0,
            },
            luxforge_core::LayerId::new(),
            0,
            &[],
        ));
        let draft = information::derive(&scene.inputs()).unwrap();
        assert_eq!(draft.dimensions, Some((1500, 2000)));
        assert_eq!(draft.rows[0], ("Crop", "1500 × 2000 px".into()));
        scene.document.capture = Some(luxforge_core::CaptureInfo {
            aperture: Some(2.8),
            exposure_seconds: Some(1.0 / 250.0),
            iso: Some(400),
            ..Default::default()
        });
        let metadata = information::derive(&scene.inputs()).unwrap();
        assert!(metadata.rows.contains(&("Aperture", "f/2.8".into())));
        assert!(metadata.rows.contains(&("Shutter", "1/250 s".into())));
        assert!(metadata.rows.contains(&("ISO", "400".into())));
        scene.document.state = None;
        assert!(information::derive(&scene.inputs()).is_none());
    }

    fn crop_model(workspace: &Workspace, id: &str) -> tools::CropSectionModel {
        section(workspace, id)
            .controls
            .iter()
            .find_map(|control| match control {
                ControlModel::CropFrame(frame) => Some((**frame).clone()),
                _ => None,
            })
            .expect("the crop section contains its frame controls")
    }

    #[test]
    fn the_combined_crop_section_tracks_orientation_and_keeps_transform_buttons_out_of_drafts() {
        let mut scene = Scene::new(descriptors()).all_expanded().opened(vec![
            luxforge_core::Layer::orientation(luxforge_core::Orientation::of(
                luxforge_core::Transform::RotateRight,
            )),
        ]);
        let workspace = scene.derive();
        let crop = section(&workspace, "luxforge.crop");
        assert_eq!(
            tools::crop_frame(&scene.modules).unwrap().effect(),
            Some(luxforge_core::CROP_EFFECT)
        );
        assert_eq!(crop.title, "Crop, transform, straighten");
        assert!(crop.active, "orientation lights the combined module's dot");
        let buttons = &crop.controls[..4];
        let transforms: Vec<_> = buttons
            .iter()
            .map(|control| match control {
                ControlModel::Action(action) => {
                    assert!(action.runnable);
                    assert_eq!(action.action, "transform");
                    action.preset["transform"].as_str().unwrap()
                }
                _ => panic!("four transform buttons lead the crop section"),
            })
            .collect();
        assert_eq!(
            transforms,
            [
                "rotate-left",
                "rotate-right",
                "mirror-horizontal",
                "flip-vertical"
            ]
        );
        assert!(matches!(crop.controls[4], ControlModel::CropFrame(_)));
        assert_eq!(crop.reset.as_ref().unwrap().action, "crop-reset");

        scene.draft = Some(CropDraft::neutral(
            luxforge_core::CropStage {
                width: 320,
                height: 480,
                angle: 0.0,
            },
            1,
        ));
        let workspace = scene.derive();
        for control in &section(&workspace, "luxforge.crop").controls[..4] {
            let ControlModel::Action(action) = control else {
                panic!("transform button")
            };
            assert!(!action.runnable);
            assert!(action.reason.as_ref().unwrap().contains("crop draft"));
        }
        assert!(
            crop_model(&workspace, "luxforge.crop").enabled,
            "crop controls stay live"
        );
    }

    fn chosen(model: &tools::CropSectionModel) -> Vec<&str> {
        model
            .presets
            .iter()
            .filter(|chip| chip.chosen)
            .map(|chip| chip.label.as_str())
            .collect()
    }

    /// The largest rectangle of that ratio inside the whole stage, fitted by the core's own geometry
    /// exactly as `crop-fit` or a ratio chip fits it, as the payload that commits it.
    fn fitted(stage: luxforge_core::CropStage, ratio: f64) -> CropPayload {
        let (width, height) = stage.bounding_box();
        let whole = luxforge_core::BoxRect {
            x: 0.0,
            y: 0.0,
            width,
            height,
        };
        stage
            .fit_about_center(luxforge_core::largest_with_ratio_inside(whole, ratio))
            .normalized(&stage)
    }

    /// Idle, the crop section shows the drafting section's Ratio and Angle controls reading the
    /// displayed entry's committed crop exactly as a draft opened on it seeds them: the ratio it
    /// reads as chosen and locked, or Free, and its angle on the rail at rest.
    #[test]
    fn the_idle_crop_section_reads_the_committed_crop_as_a_draft_would_seed_it() {
        let crop = crop_descriptor();
        let stage = luxforge_core::CropStage {
            width: 480,
            height: 320,
            angle: 0.0,
        };
        let idle = |layers: Vec<luxforge_core::Layer>| {
            let scene = Scene::new(vec![crop.clone()])
                .opened(layers)
                .sized(480, 320);
            crop_model(&scene.derive(), &crop.id)
        };

        // No crop, or a neutral one: Free with the lock open, no swap, 0° on the rail at rest, and
        // neither readout nor Apply, which belong to a draft.
        for layers in [Vec::new(), vec![crop_layer(CropPayload::NEUTRAL)]] {
            let model = idle(layers);
            assert!(!model.drafting && model.enabled);
            assert_eq!(chosen(&model), ["Free"]);
            assert!(!model.locked && !model.can_swap);
            assert_eq!(model.lock_label, "Lock ratio");
            let angle = model.angle.as_ref().expect("the angle's stepper");
            assert_eq!(
                angle.style,
                tools::NumberControlStyle::Stepper { rail: true }
            );
            assert_eq!(
                (angle.display.as_str(), angle.unit.as_deref(), angle.value),
                ("0.0", Some("\u{b0}"), 0.0)
            );
            assert_eq!((angle.spec.min, angle.spec.max), (-45.0, 45.0));
            assert_eq!((angle.spec.step, angle.spec.fine_step), (0.5, 0.05));
            assert!(!angle.dragging, "the rail rests while idle");
            assert!(model.readout.is_empty() && !model.can_apply);
            assert_eq!(model.presets.len(), 8, "every declared ratio is a chip");
        }

        // A committed 16:9 crop reads as 16:9 with the lock closed, and a draft opened on it seeds
        // exactly that.
        let wide = fitted(stage, 16.0 / 9.0);
        let model = idle(vec![crop_layer(wide)]);
        assert_eq!(chosen(&model), ["16:9"]);
        assert!(model.locked && model.can_swap);
        assert_eq!(model.lock_label, "Unlock ratio");
        let presets = crate::crop_draft::aspect_presets(
            &crate::state::testing::CROP_ASPECTS.map(String::from),
        );
        let draft = CropDraft::from_layer(stage, wide, luxforge_core::LayerId::new(), 0, &presets);
        assert_eq!(draft.preset, "16:9");

        // Straightened to 2.4° at the stage's own ratio reads as Original, at 2.4° on the rail.
        let straightened = fitted(
            luxforge_core::CropStage {
                angle: 2.4,
                ..stage
            },
            1.5,
        );
        let model = idle(vec![crop_layer(straightened)]);
        assert_eq!(chosen(&model), ["Original"]);
        let angle = model.angle.expect("the angle's stepper");
        assert_eq!((angle.display.as_str(), angle.value), ("+2.4", 2.4));

        // An off-centre rectangle no ratio produces reads as Free, at its own angle.
        let free = CropPayload {
            angle: 7.0,
            x: 0.2,
            y: 0.25,
            width: 0.4,
            height: 0.3,
        };
        let model = idle(vec![crop_layer(free)]);
        assert_eq!(chosen(&model), ["Free"]);
        assert!(!model.locked);
        assert_eq!(model.angle.expect("the angle's stepper").display, "+7.0");

        // Behind a quarter turn the crop's input stage is portrait. A 16:9 fitted there reads as
        // 16:9 only because the turn is read: on the unturned stage the same payload is 480 × 120.
        let tall = fitted(
            luxforge_core::CropStage {
                width: 320,
                height: 480,
                angle: 0.0,
            },
            16.0 / 9.0,
        );
        let turned = luxforge_core::Layer::orientation(Orientation {
            mirror: false,
            turns: 1,
        });
        assert_eq!(chosen(&idle(vec![turned, crop_layer(tall)])), ["16:9"]);
        assert_eq!(chosen(&idle(vec![crop_layer(tall)])), ["Free"]);

        // Whatever precedes the crop, the section reads the stage the core reports on the crop's
        // row and folds no geometry itself. Here the rows say another geometry layer, one this
        // desktop has no descriptor for, hands the crop 200 × 120: a square fitted there reads as
        // 1:1, and the same rectangle read against the source's own stage would not.
        let shrunk = luxforge_core::CropStage {
            width: 200,
            height: 120,
            angle: 3.0,
        };
        let mut scene = Scene::new(vec![crop.clone()])
            .opened(vec![crop_layer(fitted(shrunk, 1.0))])
            .sized(480, 320);
        assert_eq!(chosen(&crop_model(&scene.derive(), &crop.id)), ["Free"]);
        fn row(scene: &mut Scene) -> &mut luxforge_core::LayerDescription {
            &mut scene
                .document
                .recipe
                .as_mut()
                .expect("described rows")
                .layers[0]
        }
        row(&mut scene).input_stage = Some(luxforge_core::StageSize {
            width: 200,
            height: 120,
        });
        let model = crop_model(&scene.derive(), &crop.id);
        assert_eq!(chosen(&model), ["1:1"]);
        assert!(model.locked);
        assert_eq!(model.angle.expect("the angle's stepper").display, "+3.0");
        // A row without a stage, which the core reports after a layer it cannot compile, reads as
        // Free at the crop's own angle rather than as a guess.
        row(&mut scene).input_stage = None;
        let model = crop_model(&scene.derive(), &crop.id);
        assert_eq!(chosen(&model), ["Free"]);
        assert_eq!(model.angle.expect("the angle's stepper").display, "+3.0");
    }

    /// The idle controls read the displayed entry, not the current one, and a historical preview or
    /// a request in flight disables them exactly as it disables every other section's controls.
    #[test]
    fn the_idle_crop_section_follows_the_displayed_entry_and_the_disabled_states() {
        let crop = crop_descriptor();
        let wide = fitted(
            luxforge_core::CropStage {
                width: 480,
                height: 320,
                angle: 0.0,
            },
            16.0 / 9.0,
        );
        let mut scene = Scene::new(vec![crop.clone()])
            .opened(vec![crop_layer(wide)])
            .sized(480, 320);
        scene.busy = true;
        let model = crop_model(&scene.derive(), &crop.id);
        assert!(!model.enabled && !model.can_swap);
        assert_eq!(
            chosen(&model),
            ["16:9"],
            "a disabled section still reads the crop"
        );
        scene.busy = false;

        let asset = scene
            .document
            .state
            .as_ref()
            .expect("an asset")
            .asset
            .id
            .clone();
        let older = entry(&asset, 1, None);
        scene.list(older.clone());
        scene.document.display_entry = Some(older.id.clone());
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Entry(older.id),
        );
        let model = crop_model(&scene.derive(), &crop.id);
        assert!(!model.enabled && !model.can_swap);
        assert_eq!(
            chosen(&model),
            ["Free"],
            "rows that describe another entry are not the displayed entry's crop"
        );
        assert_eq!(model.angle.expect("the angle's stepper").display, "0.0");
        scene.describe_displayed();
        let model = crop_model(&scene.derive(), &crop.id);
        assert_eq!(chosen(&model), ["Free"], "the displayed entry has no crop");
        assert_eq!(model.angle.expect("the angle's stepper").display, "0.0");
    }

    #[test]
    fn a_conflicted_draft_shows_its_state_in_the_crop_model_and_a_notice() {
        let crop = crop_descriptor();
        let mut scene = Scene::new(vec![crop.clone()]).opened(Vec::new());
        scene.draft = Some(CropDraft::neutral(
            luxforge_core::CropStage {
                width: 480,
                height: 320,
                angle: 0.0,
            },
            0,
        ));
        let workspace = scene.derive();
        let frame = crop_model(&workspace, &crop.id);
        assert!(frame.drafting && !frame.conflicted && frame.can_apply);
        assert_eq!(frame.presets.len(), 8, "the ratios are generated");
        assert!(workspace.canvas.notices.is_empty());

        // The app's one refusal says why Apply cannot run; the section reads it as it is.
        scene.crop_conflicted = true;
        scene.apply_refusal =
            Some("Changed elsewhere: discard the crop draft or reapply it".into());
        let workspace = scene.derive();
        let frame = crop_model(&workspace, &crop.id);
        assert!(frame.conflicted && !frame.can_apply);
        assert_eq!(
            workspace.canvas.notices[0].title, "Changed elsewhere",
            "the conflict is a notice, not a silent discard"
        );
        assert_eq!(
            workspace.canvas.notices[0].body,
            "Another client committed revision 3 while your crop draft was open. Your crop draft is kept.",
            "the one notice names the gesture that is open"
        );
        assert_eq!(
            workspace.canvas.draft_bar.map(|bar| bar.conflicted),
            Some(true)
        );
    }

    #[test]
    fn a_section_declared_collapsed_starts_collapsed_until_the_person_expands_it() {
        let mut crop = crop_descriptor();
        crop.collapsed = true;
        let mut scene = Scene::new(vec![crop.clone()]).opened(Vec::new());
        assert!(
            !section(&scene.derive(), &crop.id).expanded,
            "the descriptor's hint is the initial state"
        );
        scene.expanded.insert(crop.id.clone(), true);
        assert!(
            section(&scene.derive(), &crop.id).expanded,
            "a person's own choice wins over the hint"
        );
    }

    #[test]
    fn sections_start_expanded_and_a_draft_holds_its_own_section_open() {
        let crop = crop_descriptor();
        let mut scene = Scene::new(vec![crop.clone()]).opened(Vec::new());
        assert!(section(&scene.derive(), &crop.id).expanded);
        scene.expanded.insert(crop.id.clone(), false);
        assert!(!section(&scene.derive(), &crop.id).expanded);
        // While the module's own canvas mode is drafting the section cannot stay collapsed.
        scene.session.workspace.mode = crop.id.clone();
        scene.draft = Some(CropDraft::neutral(
            luxforge_core::CropStage {
                width: 480,
                height: 320,
                angle: 0.0,
            },
            0,
        ));
        assert!(section(&scene.derive(), &crop.id).expanded);
        scene.session.workspace.mode = POINTER_MODE.into();
        assert!(
            !section(&scene.derive(), &crop.id).expanded,
            "a draft in another mode does not force this section open"
        );
    }

    #[test]
    fn a_value_shows_what_is_typed_while_typing_and_the_formatted_value_otherwise() {
        let modules = descriptors();
        let (action, x, _) = tools::point_pick(&modules).expect("a canvas pick");
        let (action, x) = (action.to_owned(), x.to_owned());
        let mut scene = Scene::new(modules).all_expanded().opened(Vec::new());
        // The point fixture declares number fields, so its developer section is listed.
        scene.developer = true;
        scene.fields.set(&action, &x, "007".into());
        let workspace = scene.derive();
        let slider = find_slider(&workspace, &action, &x);
        assert_eq!(slider.display, "7", "a settled field shows the value");
        assert_eq!(slider.edit, ValueEdit::None);
        assert_eq!(slider.edit.text(&slider.display), "7");
        assert!(!slider.dragging);

        scene.editing = Some((action.clone(), x.clone()));
        let workspace = scene.derive();
        let slider = find_slider(&workspace, &action, &x);
        assert_eq!(slider.edit, ValueEdit::Typing("007".into()));
        assert_eq!(
            slider.edit.text(&slider.display),
            "007",
            "typing shows the text exactly as typed"
        );

        // A dragging slider carries the drag, and unparsable text keeps itself on screen.
        scene.editing = None;
        scene.dragging = Some((action.clone(), x.clone()));
        scene.fields.set(&action, &x, "nine".into());
        let workspace = scene.derive();
        let slider = find_slider(&workspace, &action, &x);
        assert!(slider.dragging);
        assert_eq!(slider.display, "nine");
        assert!(slider.invalid.is_some());
        assert_eq!(
            slider.value, slider.spec.min,
            "an unreadable field reads as its min"
        );
    }

    /// Every sub-group in the panel, with the state it reads and the fields it holds.
    fn sub_groups(workspace: &Workspace) -> Vec<(String, Option<tools::GroupState>, Vec<String>)> {
        let mut found = Vec::new();
        for section in workspace.tools.all() {
            for control in control_tree::walk(&section.controls) {
                if let ControlModel::Group(group) = control {
                    let fields = group
                        .controls
                        .iter()
                        .filter_map(|child| match child {
                            ControlModel::Slider(slider) => Some(slider.parameter.clone()),
                            _ => None,
                        })
                        .collect();
                    found.push((group.label.clone(), group.state, fields));
                }
            }
        }
        found
    }

    /// A sub-group of a field-patch action reads Original while every one of its fields is at its
    /// declared default and Custom as soon as one is not. The words are derived from the values on
    /// screen, which a patch action's fields take from the displayed entry's own layer, so no
    /// module declares them and none can.
    #[test]
    fn a_sub_group_reads_original_until_one_of_its_fields_leaves_its_default() {
        let modules = descriptors();
        // The first patch a JPEG shows; the RAW development's applies only to a RAW photo.
        let patch = modules
            .iter()
            .filter(|module| module.applies_to(luxforge_core::SourceTag::Jpeg))
            // A section's slider: Corrections' operation edit is a patch with no control.
            .filter(|module| !module.controls.is_empty())
            .flat_map(|module| module.actions.iter())
            .find(|action| {
                action.patch
                    && matches!(
                        action.parameters.first().map(|field| &field.kind),
                        Some(luxforge_core::ParameterKind::Number { .. })
                    )
            })
            .expect("a built-in declares a field patch")
            .clone();
        let parameter = patch
            .parameters
            .first()
            .expect("the patch declares a field")
            .name
            .clone();
        let mut scene = Scene::new(modules).opened(Vec::new());
        scene.developer = true;

        let listed = sub_groups(&scene.derive());
        assert!(listed.len() >= 3, "the built-ins declare sub-groups");
        let stateful: Vec<&(String, Option<tools::GroupState>, Vec<String>)> = listed
            .iter()
            .filter(|(_, state, _)| state.is_some())
            .collect();
        assert!(
            stateful.len() >= 3,
            "no group of a patch action was modelled: {listed:?}"
        );
        for (label, state, _) in &stateful {
            assert_eq!(
                *state,
                Some(tools::GroupState::Original),
                "{label} does not start at its declared defaults"
            );
        }
        assert_eq!(tools::GroupState::Original.caption(), "Original");
        assert_eq!(tools::GroupState::Custom.caption(), "Custom");

        // One field off its default turns exactly the group that holds it Custom.
        scene.fields.set(&patch.id, &parameter, "1.5".into());
        let changed = sub_groups(&scene.derive());
        for (label, state, fields) in &changed {
            let expected = if fields.contains(&parameter) {
                Some(tools::GroupState::Custom)
            } else if listed
                .iter()
                .any(|(other, other_state, _)| other == label && other_state.is_some())
            {
                Some(tools::GroupState::Original)
            } else {
                None
            };
            assert_eq!(*state, expected, "{label} reads the wrong state");
        }

        // An unreadable value is not its default either, so its group says so rather than
        // pretending the field still holds what the layer stores.
        scene
            .fields
            .set(&patch.id, &parameter, "not a number".into());
        let invalid = sub_groups(&scene.derive());
        assert!(
            invalid
                .iter()
                .any(|(_, state, fields)| fields.contains(&parameter)
                    && *state == Some(tools::GroupState::Custom))
        );
    }

    fn find_slider<'a>(
        workspace: &'a Workspace,
        action: &str,
        parameter: &str,
    ) -> &'a tools::SliderControl {
        workspace
            .tools
            .all()
            .find_map(|section| {
                control_tree::walk(&section.controls).find_map(|control| match control {
                    ControlModel::Slider(slider)
                        if slider.action == action && slider.parameter == parameter =>
                    {
                        Some(slider)
                    }
                    _ => None,
                })
            })
            .expect("a declared slider")
    }

    #[test]
    fn developer_modules_are_listed_only_when_the_flag_is_set() {
        let mut scene = Scene::new(descriptors()).opened(Vec::new());
        let developer: Vec<String> = scene
            .modules
            .iter()
            .filter(|module| module.developer)
            .map(|module| module.id.clone())
            .collect();
        assert!(
            !developer.is_empty(),
            "the point fixture marks itself as a developer tool"
        );
        let workspace = scene.derive();
        assert!(workspace.tools.developer.is_empty());
        for id in &developer {
            assert!(
                !workspace.tools.sections.iter().any(|s| s.module_id == *id),
                "{id} is hidden without --developer"
            );
        }
        scene.developer = true;
        let workspace = scene.derive();
        assert_eq!(
            workspace
                .tools
                .developer
                .iter()
                .map(|section| section.module_id.clone())
                .collect::<Vec<_>>(),
            developer
        );
        assert!(
            !section(&workspace, &developer[0]).expanded,
            "a developer section starts collapsed"
        );
    }

    /// A module's declared picker is a control of its own panel: it names the mode, carries its
    /// letter, reads selected exactly while that mode is active, and its section re-derives when
    /// the mode changes so the button on screen is never a frame behind the session.
    #[test]
    fn a_declared_picker_is_a_control_of_its_module_and_follows_the_workspace_mode() {
        let mut scene = Scene::new(descriptors()).all_expanded().opened(Vec::new());
        scene.developer = true;
        let mut workspace = Workspace::default();
        workspace.derive(&scene.inputs());
        let basic = section(&workspace, "luxforge.basic");
        let picker = *basic
            .pickers()
            .first()
            .expect("the Basic module declares a picker");
        assert_eq!(picker.module_id, "luxforge.basic");
        assert_eq!(picker.label, "Neutral picker");
        assert_eq!(
            picker.title, "Neutral picker",
            "the tooltip names the declared canvas mode"
        );
        assert_eq!(picker.shortcut.as_deref(), Some("W"));
        assert!(!picker.selected, "the pointer is the mode on opening");
        assert!(picker.enabled, "an editable section offers its picker");

        // It sits inside the White balance group, with the two fields a pick fills.
        let group = basic
            .controls
            .iter()
            .find_map(|control| match control {
                ControlModel::Group(group) if group.label == "White balance" => Some(group),
                _ => None,
            })
            .expect("the White balance group");
        assert!(
            group
                .controls
                .iter()
                .any(|control| matches!(control, ControlModel::Picker(_))),
            "the picker is a control of the group whose fields it sets"
        );
        assert_eq!(
            group.state,
            Some(tools::GroupState::Original),
            "a picker is not a value, so it does not make the group Custom"
        );

        // Every declaring module gets one, and only the module whose mode is active reads selected.
        let before = workspace.tools.clone();
        scene.session.workspace.mode = "luxforge.basic".into();
        workspace.derive(&scene.inputs());
        assert!(
            section(&workspace, "luxforge.basic").pickers()[0].selected,
            "the picker reads selected while its own mode is active"
        );
        for earlier in before.all() {
            let id = &earlier.module_id;
            if id != "luxforge.basic" {
                assert_eq!(
                    section(&workspace, id),
                    earlier,
                    "{id} is untouched by another module's mode"
                );
            }
        }
        assert!(
            !section(&workspace, crate::state::testing::POINT_MODULE).pickers()[0].selected,
            "another module's picker is not selected by the Basic mode"
        );
    }

    /// A field change shows in its own module's section and leaves every other section exactly as
    /// it was.
    #[test]
    fn a_field_change_changes_only_its_own_section() {
        let modules = descriptors();
        let (action, x, _) = tools::point_pick(&modules).expect("a canvas pick");
        let (action, x) = (action.to_owned(), x.to_owned());
        let pixel = modules
            .iter()
            .find(|module| module.action(&action).is_some())
            .expect("the declaring module")
            .id
            .clone();
        let mut scene = Scene::new(modules).all_expanded().opened(Vec::new());
        scene.developer = true;
        let mut workspace = Workspace::default();
        workspace.derive(&scene.inputs());
        let before = workspace.tools.clone();
        assert!(before.all().count() > 1, "more than one section is drawn");

        scene.fields.set(&action, &x, "42".into());
        workspace.derive(&scene.inputs());
        for earlier in before.all() {
            let id = &earlier.module_id;
            if id == &pixel {
                assert_ne!(
                    section(&workspace, id),
                    earlier,
                    "the module whose field changed shows it"
                );
            } else {
                assert_eq!(
                    section(&workspace, id),
                    earlier,
                    "{id} is untouched by another module's field"
                );
            }
        }
    }

    #[test]
    fn a_section_is_active_only_when_a_layer_of_its_effects_does_something() {
        let crop = crop_descriptor();
        let neutral = Scene::new(vec![crop.clone()]).opened(vec![crop_layer(CropPayload::NEUTRAL)]);
        assert!(
            !section(&neutral.derive(), &crop.id).active,
            "a whole-image crop is stored but is not an edit"
        );
        let cropped = Scene::new(vec![crop.clone()]).opened(vec![crop_layer(CropPayload {
            angle: 0.0,
            x: 0.1,
            y: 0.1,
            width: 0.5,
            height: 0.5,
        })]);
        assert!(section(&cropped.derive(), &crop.id).active);

        // The orientation layer is the same story: four quarter turns leave a layer holding the
        // identity, which is stored but is not an edit; anything else is.
        let transforms = descriptors()
            .into_iter()
            .find(|module| {
                module
                    .effects
                    .iter()
                    .any(|effect| effect.id == luxforge_core::ORIENTATION_EFFECT)
            })
            .expect("the registered crop module");
        let oriented = |orientation| {
            Scene::new(vec![transforms.clone()])
                .opened(vec![luxforge_core::Layer::orientation(orientation)])
        };
        assert!(
            !section(&oriented(Orientation::NEUTRAL).derive(), &transforms.id).active,
            "the neutral orientation is stored but is not an edit"
        );
        for turned in [
            Orientation {
                mirror: false,
                turns: 1,
            },
            Orientation {
                mirror: true,
                turns: 0,
            },
        ] {
            assert!(
                section(&oriented(turned).derive(), &transforms.id).active,
                "{turned:?} changes the image"
            );
        }
    }

    /// Every RAW recipe holds its development layer from the Original on, and on a RAW photo
    #[test]
    fn monochrome_disables_the_entire_white_balance_group_and_its_keyboard_picker() {
        let payload = luxforge_core::RawPayload::for_as_shot([1.0; 3], [[0.0; 3]; 4]).unwrap();
        let mut scene =
            Scene::new(descriptors()).opened(vec![payload.layer(luxforge_core::LayerId::new())]);
        let mut source = serde_json::to_value(testing::raw_source()).unwrap();
        source["metadata"]["layout"] = serde_json::json!("monochrome");
        source["metadata"]["cam_xyz"] = serde_json::to_value([[0.0; 3]; 4]).unwrap();
        scene.document.state.as_mut().unwrap().asset.source =
            serde_json::from_value(source).unwrap();
        let workspace = scene.derive();
        let basic = section(&workspace, "luxforge.basic");
        assert!(basic.enabled);
        let group = basic
            .controls
            .iter()
            .find_map(|c| match c {
                tools::ControlModel::Group(group) if group.label == "White balance" => Some(group),
                _ => None,
            })
            .unwrap();
        assert!(!group.enabled);
        assert_eq!(group.unavailable.as_deref(), Some("Monochrome original"));
        assert!(basic.pickers().iter().all(|picker| !picker.enabled));
        assert!(
            !tools::pick_modes(&scene.modules, scene.document.state.as_ref(), None)
                .contains(&"luxforge.raw")
        );
    }

    /// On a RAW photo the Look section is listed directly above Basic's, though its layer follows
    /// Basic's in the stack: its controls are the descriptor's Look choice and Amount, under the
    /// module's own reset, and its band is dark for the Standard look a new RAW photo starts from and
    /// lit once the amount moves. A JPEG lists no Look section.
    #[test]
    fn the_look_section_sits_directly_above_basic_on_a_raw_photo_only() {
        use crate::state::testing::{Z6_AS_SHOT, Z6_CAM_XYZ, raw_source};
        use luxforge_core::{
            LOOK_EFFECT, OriginalContext, OriginalPreferences, RawPayload, SourceTag,
            catalog_types::HeaderMetadata,
        };
        let modules = descriptors();
        let listed = |workspace: &Workspace| -> Vec<String> {
            workspace
                .tools
                .sections
                .iter()
                .map(|section| section.module_id.clone())
                .collect()
        };
        let jpeg = Scene::new(modules.clone()).opened(Vec::new()).derive();
        assert!(
            !listed(&jpeg).iter().any(|id| id == "luxforge.look"),
            "{:?}",
            listed(&jpeg)
        );

        // The look a new RAW photo's Original holds, as the module gives it.
        let registry = luxforge_core::ModuleRegistry::builtin();
        let standard = registry
            .module("luxforge.look")
            .expect("the look module")
            .original(&OriginalContext {
                source: SourceTag::Raw,
                raw: None,
                header: &HeaderMetadata::default(),
                preferences: OriginalPreferences::default(),
            })
            .expect("an Original layer")
            .expect("the Standard look");
        assert_eq!(standard.effect_id, LOOK_EFFECT);
        let derive = |payload: &Value| {
            let raw = RawPayload::for_as_shot(Z6_AS_SHOT, Z6_CAM_XYZ).unwrap();
            let mut scene = Scene::new(modules.clone()).opened(vec![
                raw.layer(luxforge_core::LayerId::new()),
                luxforge_core::Layer::new(LOOK_EFFECT, payload.clone()),
            ]);
            scene
                .document
                .state
                .as_mut()
                .expect("an asset")
                .asset
                .source = raw_source();
            scene.derive()
        };
        let opened = derive(&standard.payload);
        let order = listed(&opened);
        let look = order.iter().position(|id| id == "luxforge.look");
        let basic = order.iter().position(|id| id == "luxforge.basic");
        assert!(
            look.is_some() && basic == look.map(|at| at + 1),
            "the Look section is not directly above Basic's: {order:?}"
        );
        let shown = section(&opened, "luxforge.look");
        assert_eq!(shown.title, "Look");
        assert!(shown.expanded);
        assert_eq!(
            shown.reset.as_ref().map(|reset| reset.action.as_str()),
            Some("reset-look")
        );
        let controls: Vec<(String, String, String)> = shown
            .controls
            .iter()
            .map(|control| match control {
                ControlModel::Enum(choice) => (
                    choice.label.clone(),
                    choice.action.clone(),
                    choice.parameter.clone(),
                ),
                ControlModel::Slider(slider) => (
                    slider.label.clone(),
                    slider.action.clone(),
                    slider.parameter.clone(),
                ),
                other => panic!("the Look section draws {other:?}"),
            })
            .collect();
        let owned = |label: &str, parameter: &str| {
            (
                label.to_owned(),
                "set-look".to_owned(),
                parameter.to_owned(),
            )
        };
        assert_eq!(controls, [owned("Look", "look"), owned("Amount", "amount")]);
        let ControlModel::Enum(choice) = &shown.controls[0] else {
            unreachable!("checked above");
        };
        assert_eq!(choice.options, ["standard", "neutral"]);
        assert!(!shown.active, "the starting Standard look is not an edit");

        let mut at_80 = standard.payload.clone();
        at_80["amount"] = json!(80.0);
        assert!(section(&derive(&at_80), "luxforge.look").active);
    }

    /// A Neutral look has no amount, which `edit.set-look` refuses, so the Look section's Amount is
    /// disabled while its Look field shows Neutral — a Neutral layer's value, or the field's
    /// declared default on a photo with no Look layer — and editable on Standard.
    #[test]
    fn the_looks_amount_is_disabled_while_the_look_is_neutral() {
        use crate::state::testing::{Z6_AS_SHOT, Z6_CAM_XYZ, raw_source};
        use luxforge_core::{LOOK_EFFECT, RawPayload};
        let modules = descriptors();
        let amount_enabled = |look: Option<&str>| {
            let raw = RawPayload::for_as_shot(Z6_AS_SHOT, Z6_CAM_XYZ).unwrap();
            let mut scene = Scene::new(modules.clone()).opened(vec![
                raw.layer(luxforge_core::LayerId::new()),
                luxforge_core::Layer::new(LOOK_EFFECT, json!({"look": "neutral"})),
            ]);
            scene
                .document
                .state
                .as_mut()
                .expect("an asset")
                .asset
                .source = raw_source();
            if let Some(look) = look {
                scene.fields.set("set-look", "look", look.to_owned());
            }
            let derived = scene.derive();
            let shown = section(&derived, "luxforge.look");
            assert!(shown.enabled, "the section itself stays editable");
            match shown.controls.as_slice() {
                [ControlModel::Enum(_), ControlModel::Slider(amount)] => amount.enabled,
                other => panic!("the Look section draws {other:?}"),
            }
        };
        assert!(!amount_enabled(None), "no Look layer is the Neutral look");
        assert!(!amount_enabled(Some("neutral")));
        assert!(amount_enabled(Some("standard")));
    }

    /// Basic's White balance controls edit it, so Basic's dot and its White balance caption ask the
    /// core whether that layer does anything: an untouched RAW, at As shot, has neither; a custom
    /// temperature and tint and a neutral pick each light both. No RAW section is drawn at all.
    #[test]
    fn basics_dot_follows_the_raw_development_its_white_balance_edits() {
        use crate::state::testing::{Z6_AS_SHOT, Z6_CAM_XYZ, raw_source};
        use luxforge_core::{RawPayload, WhiteBalanceMode};
        let modules = descriptors();
        let basic = "luxforge.basic";
        let derive = |payload: &RawPayload| {
            let mut scene = Scene::new(modules.clone())
                .opened(vec![payload.layer(luxforge_core::LayerId::new())]);
            scene
                .document
                .state
                .as_mut()
                .expect("an asset")
                .asset
                .source = raw_source();
            scene.derive()
        };
        let white_balance = |workspace: &Workspace| {
            section(workspace, basic)
                .controls
                .iter()
                .find_map(|control| match control {
                    ControlModel::Group(group) if group.label == "White balance" => group.state,
                    _ => None,
                })
                .expect("the White balance group's caption")
        };
        let original = RawPayload::for_as_shot(Z6_AS_SHOT, Z6_CAM_XYZ).unwrap();
        let untouched = derive(&original);
        assert!(
            !section(&untouched, basic).active,
            "an untouched RAW is not an edit"
        );
        assert_eq!(white_balance(&untouched), tools::GroupState::Original);
        // A Temperature drag has left the committed As shot before its release commits it, as a
        // dragged JPEG field has left its default.
        let dragged = {
            let mut scene = Scene::new(modules.clone())
                .opened(vec![original.layer(luxforge_core::LayerId::new())]);
            scene
                .document
                .state
                .as_mut()
                .expect("an asset")
                .asset
                .source = raw_source();
            scene.dragging = Some(("set-raw".into(), "temperature".into()));
            scene.derive()
        };
        assert_eq!(white_balance(&dragged), tools::GroupState::Custom);
        assert!(
            !section(&dragged, basic).active,
            "the dot follows what is committed"
        );
        assert_eq!(
            untouched.tools.all().count(),
            modules
                .iter()
                .filter(|module| module.applies_to(luxforge_core::SourceTag::Raw))
                .filter(|module| !module.developer
                    && tools::draws_section(module, None, &Default::default()))
                .filter(|module| settings::module_offered(None, module))
                .filter(|module| !tools::shows_only_stored(module))
                .count(),
            "a module with nothing of its own to draw or show, or behind an experiment that is off, has \
             no section"
        );
        // Crop draws its transforms and the host's crop frame; the RAW development draws
        // nothing of its own.
        let listed: Vec<&str> = untouched
            .tools
            .all()
            .map(|section| section.module_id.as_str())
            .collect();
        assert!(listed.contains(&"luxforge.crop"), "{listed:?}");
        assert!(!listed.contains(&"luxforge.raw"), "{listed:?}");

        let custom = RawPayload {
            wb_mode: WhiteBalanceMode::Custom,
            temperature_kelvin: Some(5000.0),
            tint: Some(12.0),
            gains: luxforge_core::gains_from_temperature_tint(5000.0, 12.0, Z6_CAM_XYZ).unwrap(),
            ..original.clone()
        };
        let picked = RawPayload {
            wb_mode: WhiteBalanceMode::Custom,
            gains: [1.9, 1.0, 1.4],
            ..original.clone()
        };
        for (edit, payload) in [("custom white balance", &custom), ("neutral pick", &picked)] {
            let workspace = derive(payload);
            assert!(section(&workspace, basic).active, "{edit} is an edit");
            assert_eq!(
                white_balance(&workspace),
                tools::GroupState::Custom,
                "{edit}"
            );
        }
    }

    /// Parity: a JPEG, a RAW photo's global target and a RAW photo's mask target derive Basic's
    /// section with the same labels in the same order. Units and ranges differ only where a
    /// variant declares them, and every control addresses exactly what the core's one resolver
    /// answers for that photo and target: the action and parameter a slider edits, the action and
    /// preset a button runs, the canvas a picker enters and the reset a group header runs. The
    /// picker answers to the same letter on every kind, and so does the keyboard.
    #[test]
    fn a_jpeg_and_a_raw_photo_derive_one_basic_section() {
        use luxforge_core::{Control, SourceTag, resolve_control, resolve_group_reset};
        let modules = descriptors();
        let basic = modules
            .iter()
            .find(|module| module.id == "luxforge.basic")
            .expect("Basic")
            .clone();
        let mask = MaskId::new();
        // (name, kind, the mask the sections are bound to)
        let targets = [
            ("JPEG", SourceTag::Jpeg, None),
            ("RAW global", SourceTag::Raw, None),
            ("RAW mask", SourceTag::Raw, Some(mask.clone())),
        ];
        let mut derived = Vec::new();
        for (name, kind, target) in &targets {
            let mut scene = Scene::new(modules.clone()).opened(Vec::new());
            if *kind == SourceTag::Raw {
                scene
                    .document
                    .state
                    .as_mut()
                    .expect("an asset")
                    .asset
                    .source = crate::state::testing::raw_source();
            }
            if let Some(mask) = target {
                scene.session.workspace.mode = luxforge_core::MASK_MODE.into();
                scene.mask_panel.selected_mask = Some(mask.clone());
            }
            let workspace = scene.derive();
            let shortcuts = tools::mode_shortcuts(
                &scene.modules,
                scene.document.state.as_ref(),
                target.as_ref(),
                &scene.layout,
            );
            let section = section(&workspace, &basic.id).clone();
            derived.push((*name, *kind, target.clone(), section, shortcuts));
        }
        // What one model shows and what it addresses.
        let shown = |control: &ControlModel| -> (String, String) {
            match control {
                ControlModel::Group(group) => ("group".into(), group.label.clone()),
                ControlModel::Slider(slider) => ("number".into(), slider.label.clone()),
                ControlModel::Action(action) => ("action".into(), action.label.clone()),
                ControlModel::Picker(picker) => ("picker".into(), picker.label.clone()),
                other => panic!("Basic draws no {other:?}"),
            }
        };
        let labels: Vec<Vec<(String, String)>> = derived
            .iter()
            .map(|(_, _, _, section, _)| {
                crate::state::control_tree::walk(&section.controls)
                    .map(shown)
                    .collect()
            })
            .collect();
        assert!(labels[0].iter().any(|(_, label)| label == "As shot"));
        // A mask's section leaves out Auto, which sets only the global layer.
        let global_only = ("action".to_owned(), "Auto".to_owned());
        assert!(labels[0].contains(&global_only));
        for (at, (name, _, target, ..)) in derived.iter().enumerate().skip(1) {
            let expected: Vec<_> = labels[0]
                .iter()
                .filter(|shown| target.is_none() || **shown != global_only)
                .cloned()
                .collect();
            assert_eq!(
                labels[at], expected,
                "{name}: the same labels in the same order"
            );
        }

        for (name, kind, target, section, shortcuts) in &derived {
            let declared: Vec<&Control> = crate::state::control_tree::walk(&basic.controls)
                .filter(|control| tools::offered(&modules, control, target.as_ref()))
                .collect();
            let models: Vec<&ControlModel> =
                crate::state::control_tree::walk(&section.controls).collect();
            assert_eq!(declared.len(), models.len(), "{name}");
            let mut variants = 0;
            for (control, model) in declared.iter().zip(&models) {
                let resolved = resolve_control(&basic.id, control, Some(*kind), target.as_ref());
                variants += usize::from(resolved.variant);
                let provider = modules
                    .iter()
                    .find(|module| module.id == resolved.module)
                    .expect("the providing module");
                match (resolved.control, model) {
                    (
                        Control::Number(luxforge_core::NumberControl {
                            action, parameter, ..
                        }),
                        ControlModel::Slider(slider),
                    ) => {
                        assert_eq!(
                            (slider.action.as_str(), slider.parameter.as_str()),
                            (action.as_str(), parameter.as_str()),
                            "{name}: {}",
                            slider.label
                        );
                        // The unit and range are the providing action's own; they differ from
                        // the base only where a variant provides the control.
                        let declared = provider
                            .action(action)
                            .and_then(|action| action.parameter(parameter))
                            .expect("the declared parameter");
                        assert_eq!(slider.unit, declared.unit, "{name}: {}", slider.label);
                        let base = match control {
                            Control::Number(luxforge_core::NumberControl {
                                action,
                                parameter,
                                ..
                            }) => basic.action(action).unwrap().parameter(parameter).unwrap(),
                            _ => unreachable!(),
                        };
                        if !resolved.variant {
                            assert_eq!(slider.unit, base.unit, "{name}: {}", slider.label);
                            assert_eq!(
                                (slider.spec.min, slider.spec.max),
                                crate::state::number::NumberSpec::of(base)
                                    .map(|spec| (spec.min, spec.max))
                                    .unwrap()
                            );
                        }
                    }
                    (
                        Control::Action(luxforge_core::ActionControl { action, preset, .. }),
                        ControlModel::Action(model),
                    ) => {
                        assert_eq!(
                            (&model.action, &model.preset),
                            (action, preset),
                            "{name}: {}",
                            model.label
                        );
                    }
                    (Control::Picker(_), ControlModel::Picker(picker)) => {
                        assert_eq!(picker.module_id, resolved.module, "{name}: the picker");
                        // One letter, and the keyboard enters the mode the picker enters.
                        assert_eq!(picker.shortcut.as_deref(), Some("W"), "{name}");
                        assert!(
                            shortcuts.contains(&('W', picker.module_id.clone())),
                            "{name}: W enters {}: {shortcuts:?}",
                            picker.module_id
                        );
                    }
                    (Control::Group(_), ControlModel::Group(group)) => {
                        let reset =
                            resolve_group_reset(&basic.id, control, Some(*kind), target.as_ref())
                                .map(|resolved| tools::ResetRef {
                                    action: resolved.reset.action.clone(),
                                    preset: resolved.reset.preset.clone(),
                                });
                        assert_eq!(group.reset, reset, "{name}: {}", group.label);
                    }
                    (control, model) => panic!("{name}: {control:?} drawn as {model:?}"),
                }
            }
            // Only the RAW global target resolves any variant: White balance's four controls.
            let expected = if *kind == SourceTag::Raw && target.is_none() {
                4
            } else {
                0
            };
            assert_eq!(variants, expected, "{name}");
        }

        // What the variants change, read off the models: Temperature is in kelvin on RAW's
        // global target alone.
        let temperature = |at: usize| {
            crate::state::control_tree::walk(&derived[at].3.controls)
                .find_map(|control| match control {
                    ControlModel::Slider(slider) if slider.label == "Temperature" => {
                        Some((slider.action.clone(), slider.unit.clone()))
                    }
                    _ => None,
                })
                .expect("Temperature")
        };
        assert_eq!(temperature(0), ("set-basic".into(), None));
        assert_eq!(temperature(1), ("set-raw".into(), Some("K".into())));
        assert_eq!(temperature(2), ("set-basic".into(), None));
    }

    /// The dot follows the current entry's rows, not the displayed entry's: previewing an older
    /// entry whose Basic layer was an edit leaves the dot as the current, reset layer has it.
    #[test]
    fn the_dot_follows_the_current_entry_not_a_historical_preview() {
        let basic = descriptors()
            .into_iter()
            .find(|module| module.id == "luxforge.basic")
            .expect("the registered Basic module");
        let mut scene = Scene::new(vec![basic.clone()]).opened(vec![luxforge_core::Layer::new(
            luxforge_core::BASIC_EFFECT,
            json!({}),
        )]);
        let current = scene
            .document
            .state
            .as_ref()
            .expect("an asset")
            .current_entry
            .clone();
        let mut older = entry(&current.asset_id, 2, None);
        older.snapshot = older
            .snapshot
            .append(luxforge_core::Layer::new(
                luxforge_core::BASIC_EFFECT,
                json!({"exposure": 1.0}),
            ))
            .expect("a valid stack");
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Entry(older.id.clone()),
        );
        scene.document.display_entry = Some(older.id.clone());
        scene.document.recipe = Some(crate::state::testing::described(&older));
        assert!(
            !section(&scene.derive(), &basic.id).active,
            "the previewed edit does not light the current entry's dot"
        );
        // And the other way round: a current edit keeps its dot while a neutral entry is shown.
        let mut edited = Scene::new(vec![basic.clone()]).opened(vec![luxforge_core::Layer::new(
            luxforge_core::BASIC_EFFECT,
            json!({"exposure": 1.0}),
        )]);
        let mut neutral = entry(&current.asset_id, 1, None);
        neutral.snapshot = neutral
            .snapshot
            .append(luxforge_core::Layer::new(
                luxforge_core::BASIC_EFFECT,
                json!({}),
            ))
            .expect("a valid stack");
        crate::state::testing::show(
            &mut edited.session,
            edited.document.state.as_ref(),
            luxforge_core::HistorySelection::Entry(neutral.id.clone()),
        );
        edited.document.display_entry = Some(neutral.id.clone());
        edited.document.recipe = Some(crate::state::testing::described(&neutral));
        assert!(
            section(&edited.derive(), &basic.id).active,
            "the current edit keeps its dot during a preview"
        );
    }

    /// The strip holds the pointer, the canvas-takeover modes and the view overlays, and nothing
    /// else. A pick mode takes no canvas over: it belongs beside the controls its pick fills, so it
    /// is reached from its module's own picker control and never appears here.
    #[test]
    fn the_mode_strip_lists_the_pointer_then_every_declared_crop_frame() {
        let mut scene = Scene::new(descriptors()).opened(Vec::new());
        let strip = scene.derive().canvas.modes;
        assert_eq!(strip[0].id, POINTER_MODE);
        assert_eq!(strip[0].shortcut.as_deref(), Some("V"));
        assert!(strip[0].selected, "the pointer is the default mode");
        assert_eq!(strip[0].icon.as_deref(), Some("pointer"));
        // Mask is the host's own takeover mode: a mask is a host object in the recipe, so it is
        // offered whatever modules are registered and no module declares its canvas.
        let mask = &strip[1];
        assert_eq!(mask.id, luxforge_core::MASK_MODE);
        assert_eq!(mask.label, "Mask");
        assert_eq!(mask.shortcut.as_deref(), Some("M"));
        assert_eq!(mask.icon.as_deref(), Some("mask"));
        let crop = strip
            .iter()
            .find(|mode| mode.id == "luxforge.crop")
            .expect("the crop module declares a canvas mode");
        assert_eq!(crop.label, "Crop", "the descriptor's own canvas title");
        assert_eq!(crop.shortcut.as_deref(), Some("R"));
        assert_eq!(
            crop.icon.as_deref(),
            Some("crop"),
            "the descriptor's own icon"
        );
        assert!(crop.enabled);
        // The declared brush workspace follows Mask, then the crop frames.
        let corrections = &strip[2];
        assert_eq!(
            corrections.id, "luxforge.corrections",
            "Corrections follows Mask"
        );
        assert_eq!(corrections.shortcut.as_deref(), Some("Q"));
        assert_eq!(corrections.icon.as_deref(), Some("heal"));
        assert_eq!(strip[3].id, crop.id, "the crop frame follows Corrections");
        assert_eq!(
            strip.len(),
            4,
            "the pointer, the mask mode, Corrections and the crop frame alone: {:?}",
            strip.iter().map(|mode| &mode.id).collect::<Vec<_>>()
        );
        // Every module that declares a pick — a point pick or a sample apply — stays out, for
        // every run, including one that asked for developer tools.
        let picks: Vec<String> = scene
            .modules
            .iter()
            .filter(|module| {
                matches!(
                    module.canvas,
                    Some(luxforge_core::CanvasInteraction::PointPick { .. })
                        | Some(luxforge_core::CanvasInteraction::SampleApply { .. })
                        | Some(luxforge_core::CanvasInteraction::DrawLines { .. })
                )
            })
            .map(|module| module.id.clone())
            .collect();
        assert!(
            picks.iter().any(|id| id == "luxforge.basic"),
            "the Basic module declares the neutral picker: {picks:?}"
        );
        scene.developer = true;
        let strip = scene.derive().canvas.modes;
        for id in &picks {
            assert!(
                !strip.iter().any(|mode| &mode.id == id),
                "{id} is a pick mode and is reached from its own panel, not the strip"
            );
        }
        // An unavailable module offers no mode at all.
        scene.modules = vec![ModuleDescriptor {
            availability: Availability::Unavailable {
                reason: "disabled by --disable-module".into(),
            },
            ..crop_descriptor()
        }];
        assert_eq!(
            scene.derive().canvas.modes.len(),
            2,
            "the pointer and the host's mask mode alone"
        );
    }

    #[test]
    fn the_draft_bar_reads_out_the_draft_and_shows_the_apps_refusal() {
        let crop = crop_descriptor();
        let mut scene = Scene::new(vec![crop.clone()]).opened(Vec::new());
        scene.session.workspace.mode = crop.id.clone();
        scene.draft = Some(CropDraft::neutral(
            luxforge_core::CropStage {
                width: 480,
                height: 320,
                angle: 0.0,
            },
            0,
        ));
        let bar = scene.derive().canvas.draft_bar.expect("an open draft");
        assert_eq!(bar.title, "Crop");
        assert_eq!(bar.readout, "480 × 320 px · 0°");
        assert!(bar.can_apply && bar.apply_reason.is_none());
        // The crop's title says what it edits, and it ends with Cancel and Apply.
        assert_eq!((bar.subject, bar.kind, bar.done), (None, None, false));

        // The bar decides nothing itself: Apply reads the app's one release refusal, whatever it
        // is, conflicted or not.
        scene.crop_conflicted = true;
        scene.apply_refusal =
            Some("Changed elsewhere: discard the crop draft or reapply it".into());
        let bar = scene.derive().canvas.draft_bar.expect("an open draft");
        assert!(!bar.can_apply && bar.conflicted);
        assert_eq!(
            bar.apply_reason.as_deref(),
            Some("Changed elsewhere: discard the crop draft or reapply it")
        );
        scene.crop_conflicted = false;
        scene.apply_refusal = Some("Waiting for the last request".into());
        let bar = scene.derive().canvas.draft_bar.expect("an open draft");
        assert!(!bar.can_apply && !bar.conflicted);
        assert_eq!(
            bar.apply_reason.as_deref(),
            Some("Waiting for the last request")
        );
    }

    /// One mask, `Face`, holding a radial `Radial 1` in subtract mode after an add, and a brush.
    fn face() -> (MaskListing, MaskId, ComponentId, ComponentId) {
        use luxforge_core::mask::commands::{ComponentReport, MaskReport};
        let (mask, radial, brush) = (MaskId::new(), ComponentId::new(), ComponentId::new());
        let component = |id: &ComponentId, index, name: &str, mode, kind: &str| ComponentReport {
            id: id.clone(),
            index,
            name: name.into(),
            mode,
            invert: false,
            kind: kind.into(),
            payload: json!({}),
            available: true,
            strokes: Vec::new(),
            model: None,
        };
        let listing = MaskListing {
            entry_id: EntryId::new(),
            masks: vec![MaskReport {
                id: mask.clone(),
                index: 0,
                name: "Face".into(),
                amount: 100.0,
                invert: false,
                components: vec![
                    component(
                        &ComponentId::new(),
                        0,
                        "Linear 1",
                        ComponentMode::Add,
                        "linear",
                    ),
                    component(&radial, 1, "Radial 1", ComponentMode::Subtract, "radial"),
                    component(&brush, 2, "Brush 1", ComponentMode::Add, "brush"),
                ],
                layers: Vec::new(),
            }],
        };
        (listing, mask, radial, brush)
    }

    /// A mask gesture's bar leads with the mask, names the component and its mode beside its kind,
    /// and reads out the kind's own numbers to their declared precision with a true minus sign.
    #[test]
    fn a_mask_gestures_bar_names_the_mask_the_component_and_its_mode() {
        use crate::mask_draft::{BRUSH, LINEAR, MaskDraft, NEUTRAL_BRUSH, RADIAL};
        let (listing, mask, radial, brush) = face();
        let mut scene = Scene::new(Vec::new()).opened(Vec::new());
        scene.session.workspace.mode = luxforge_core::MASK_MODE.into();
        scene.document.masks = Some(listing);
        scene.mask_panel.selected_mask = Some(mask.clone());

        // Adding a radial to Face: the component has no name until the commit spends its
        // ordinal, so it is named by its kind. Choosing it first holds an unplaced tool whose
        // bar explains placement; the desktop supplies that same refusal to the state model.
        let mut adding = MaskDraft::adding(mask.clone(), RADIAL, ComponentMode::Add, NEUTRAL_BRUSH)
            .expect("a drawn kind");
        scene.apply_refusal = adding.placement_refusal();
        scene.mask_draft = Some(adding.clone());
        let bar = scene.derive().canvas.draft_bar.expect("an unplaced tool");
        assert_eq!(bar.title, "Face");
        assert_eq!(bar.subject.as_deref(), Some("Radial · Add"));
        assert_eq!(bar.kind, Some(RADIAL));
        assert_eq!(bar.readout, "Click and drag to place");
        // Every mask gesture ends with Done, which puts an unplaced tool down: there is no Apply
        // to refuse.
        assert!(bar.can_apply && bar.done && bar.apply_reason.is_none());
        assert!(adding.values().is_empty() && adding.handles().is_empty());
        adding.sweep((0.5, 0.5), (0.7, 0.74));
        adding.end();
        scene.apply_refusal = adding.placement_refusal();
        assert!(scene.apply_refusal.is_none());
        for (name, value) in [
            ("radius_x", 0.18),
            ("radius_y", 0.24),
            ("angle", -12.0),
            ("feather", 60.0),
        ] {
            assert!(adding.set_field(name, value), "{name}");
        }
        scene.mask_draft = Some(adding);
        let bar = scene.derive().canvas.draft_bar.expect("an open gesture");
        assert_eq!(bar.title, "Face");
        assert_eq!(bar.subject.as_deref(), Some("Radial · Add"));
        assert_eq!(bar.kind, Some(RADIAL));
        // A readout, not an entry field: compact, as the board draws it, while the panel's fields
        // keep the declared precision.
        assert_eq!(bar.readout, "0.180 × 0.240 · \u{2212}12° · feather 60");
        assert!(bar.can_apply && bar.done);

        // Editing the stored Radial 1 names it, with the mode it holds.
        scene.mask_draft = Some(
            MaskDraft::editing(
                mask.clone(),
                radial,
                RADIAL,
                &json!(crate::mask_draft::NEUTRAL_RADIAL),
                NEUTRAL_BRUSH,
            )
            .expect("a drawn kind"),
        );
        let bar = scene.derive().canvas.draft_bar.expect("an open gesture");
        assert_eq!(
            (bar.title.as_str(), bar.subject.as_deref()),
            ("Face", Some("Radial 1 · Subtract"))
        );

        // A new mask has no name until it is committed; before placement it has no numeric
        // readout, then a valid linear reads out its axis.
        let mut creating = MaskDraft::creating(LINEAR, NEUTRAL_BRUSH).expect("a drawn kind");
        scene.apply_refusal = creating.placement_refusal();
        scene.mask_draft = Some(creating.clone());
        let bar = scene.derive().canvas.draft_bar.expect("an unplaced tool");
        assert_eq!(bar.title, "New mask");
        assert_eq!(bar.subject.as_deref(), Some("Linear · Add"));
        assert_eq!(bar.readout, "Click and drag to place");
        // Every mask gesture ends with Done, which puts an unplaced tool down: there is no Apply
        // to refuse.
        assert!(bar.can_apply && bar.done && bar.apply_reason.is_none());
        creating.sweep((0.1, 0.92), (0.14, 0.38));
        creating.end();
        scene.apply_refusal = creating.placement_refusal();
        scene.mask_draft = Some(creating);
        let bar = scene.derive().canvas.draft_bar.expect("an open gesture");
        assert_eq!(bar.title, "New mask");
        assert_eq!(bar.subject.as_deref(), Some("Linear · Add"));
        assert_eq!(bar.readout, "0.100, 0.920 → 0.140, 0.380");
        assert!(bar.can_apply && bar.done && bar.apply_reason.is_none());

        // A brush ends with Done: each stroke committed on release, so an Apply refusal is not the
        // bar's to state. Idle, it reads the brush the next stroke takes; with the stroke down,
        // that it is painting.
        scene.apply_refusal =
            Some("Changed elsewhere: discard the mask gesture or reapply it".into());
        let held = crate::mask_draft::Brush {
            size: 0.06,
            feather: 50.0,
            ..NEUTRAL_BRUSH
        };
        let mut painting =
            MaskDraft::editing(mask, brush, BRUSH, &Value::Null, held).expect("a drawn kind");
        scene.mask_draft = Some(painting.clone());
        let mut scene = scene.sized(6000, 4000);
        let bar = scene.derive().canvas.draft_bar.expect("an open gesture");
        assert_eq!(bar.subject.as_deref(), Some("Brush 1 · Add"));
        assert!(bar.done && bar.can_apply && bar.apply_reason.is_none());
        assert_eq!(bar.readout, "480 px · feather 50");
        painting.paint_begin((0.5, 0.5));
        scene.mask_draft = Some(painting);
        let bar = scene.derive().canvas.draft_bar.expect("an open gesture");
        assert_eq!(bar.readout, "painting");
    }

    #[test]
    fn a_render_failure_becomes_the_notice_that_names_its_cause() {
        let unavailable = ModuleDescriptor {
            availability: Availability::Unavailable {
                reason: "disabled by --disable-module".into(),
            },
            ..crop_descriptor()
        };
        let effect = unavailable.effects[0].id.clone();
        let mut scene = Scene::new(vec![unavailable]).opened(Vec::new());
        // An unavailable provider on its own is reported by its section header, not by a notice.
        assert!(scene.derive().canvas.notices.is_empty());

        scene.render_error = Some(luxforge_core::Error::unavailable_effect(&effect, &["l1"]));
        let notice = &scene.derive().canvas.notices[0];
        assert_eq!(notice.title, "Preview is out of date");
        assert_eq!(
            notice.body, "Crop is unavailable: disabled by --disable-module",
            "the notice names the module and the reason, not the effect identity"
        );
        assert!(notice.actions.is_empty(), "a stale preview offers nothing");

        // A layer nothing provides is still named, by its effect identity.
        scene.render_error = Some(luxforge_core::Error::unavailable_effect(
            "other.effect",
            &["l1"],
        ));
        assert_eq!(
            scene.derive().canvas.notices[0].body,
            "No registered module provides other.effect"
        );

        for (kind, title) in [
            (
                luxforge_core::ErrorKind::SourceUnavailable,
                "Original not found",
            ),
            (luxforge_core::ErrorKind::FileAccess, "Original not found"),
            (luxforge_core::ErrorKind::ResourceLimit, "Rendering limit"),
        ] {
            scene.render_error = Some(luxforge_core::Error::new(kind, "the detail"));
            let notice = &scene.derive().canvas.notices[0];
            assert_eq!(notice.title, title, "{kind:?}");
            assert_eq!(notice.body, "the detail");
            let locates = kind != luxforge_core::ErrorKind::ResourceLimit;
            assert_eq!(
                notice.actions,
                if locates {
                    vec![(
                        "Locate original\u{2026}".to_owned(),
                        canvas::NoticeAction::LocateOriginal,
                    )]
                } else {
                    Vec::new()
                },
                "{kind:?}: an original that is not there offers Locate original…"
            );
        }
        // A kind the workspace has nothing to say about is left to the status bar.
        scene.render_error = Some(luxforge_core::Error::internal("boom"));
        assert!(scene.derive().canvas.notices.is_empty());
    }

    /// The canvas reads what a failure is from its kind and data, never its message: the stale
    /// notice follows the effect the data names whatever the message says, and a message that
    /// merely reads like an unavailable effect, with no data behind it, is not one.
    #[test]
    fn a_render_failure_is_read_from_its_data_not_its_message() {
        let unavailable = ModuleDescriptor {
            availability: Availability::Unavailable {
                reason: "disabled by --disable-module".into(),
            },
            ..crop_descriptor()
        };
        let effect = unavailable.effects[0].id.clone();
        let mut scene = Scene::new(vec![unavailable]).opened(Vec::new());

        scene.render_error = Some(
            luxforge_core::Error::incompatible("a reworded refusal")
                .with_data(serde_json::json!({ "effect_id": effect })),
        );
        let notice = &scene.derive().canvas.notices[0];
        assert_eq!(notice.title, "Preview is out of date");
        assert_eq!(
            notice.body,
            "Crop is unavailable: disabled by --disable-module"
        );

        scene.render_error = Some(luxforge_core::Error::incompatible(format!(
            "unavailable effect {effect} (layers l1)"
        )));
        assert!(
            scene.derive().canvas.notices.is_empty(),
            "an incompatible failure without the data is not an unavailable effect"
        );
    }

    #[test]
    fn a_render_failure_before_any_upload_explains_itself_on_the_canvas_placeholder() {
        let unavailable = ModuleDescriptor {
            availability: Availability::Unavailable {
                reason: "disabled by --disable-module".into(),
            },
            ..crop_descriptor()
        };
        let effect = unavailable.effects[0].id.clone();
        let scene = Scene::new(vec![unavailable]).opened(Vec::new());
        let render_error = Some(luxforge_core::Error::unavailable_effect(&effect, &["l1"]));
        let mut inputs = scene.inputs();
        inputs.photo = false;
        inputs.render_error = render_error.as_ref();
        let mut workspace = Workspace::default();
        workspace.derive(&inputs);
        assert_eq!(
            workspace.canvas.photo,
            canvas::PhotoView::Empty(
                "Preview unavailable: Crop is unavailable: disabled by --disable-module".into()
            ),
            "a photo is open but nothing has ever rendered for it"
        );

        // Nothing open at all still invites opening one, never "unavailable".
        let closed = Scene::new(Vec::new());
        let mut inputs = closed.inputs();
        inputs.photo = false;
        inputs.render_error = render_error.as_ref();
        let mut workspace = Workspace::default();
        workspace.derive(&inputs);
        assert_eq!(workspace.canvas.photo, canvas::PhotoView::Closed);

        // Once a photograph is actually on the GPU, the placeholder never applies.
        let mut inputs = scene.inputs();
        inputs.render_error = render_error.as_ref();
        let mut workspace = Workspace::default();
        workspace.derive(&inputs);
        assert_eq!(workspace.canvas.photo, canvas::PhotoView::Plain);
    }

    #[test]
    fn the_conflict_notice_names_the_revision_that_arrived() {
        let crop = crop_descriptor();
        let mut scene = Scene::new(vec![crop]).opened(Vec::new());
        let draft = CropDraft::neutral(
            luxforge_core::CropStage {
                width: 480,
                height: 320,
                angle: 0.0,
            },
            0,
        );
        scene.crop_conflicted = true;
        scene.draft = Some(draft);
        let notice = &scene.derive().canvas.notices[0];
        assert_eq!(notice.title, "Changed elsewhere");
        assert!(notice.body.contains("revision 3"), "{}", notice.body);
        // The board's card: the accent tone with the spark, and its two actions.
        assert_eq!(notice.tone, crate::state::canvas::NoticeTone::Warning);
        assert_eq!(notice.icon, crate::state::canvas::NoticeIcon::Spark);
        assert_eq!(
            notice
                .actions
                .iter()
                .map(|(label, _)| label.as_str())
                .collect::<Vec<_>>(),
            ["Discard draft", "Reapply"]
        );
    }

    #[test]
    fn the_status_bar_reports_clients_render_state_and_what_the_zoom_means() {
        let scene = Scene::new(vec![crop_descriptor()]).opened(Vec::new());
        let status = scene.derive().status;
        assert_eq!(status.clients, "1 agent connected");
        assert!(status.agents_connected, "the dot is lit");
        assert_eq!(status.render, "Exact render \u{b7} 41 ms");
        assert!(
            !status.render_shown && !status.view_shown,
            "a finished picture's figures wait for the Performance section"
        );
        // The session's zoom, not the field, and what Fit comes to on this window: a 480 px
        // photograph fitted larger than it is.
        let effective = title::effective_percent(&scene.inputs()).expect("a fitted size");
        assert!(effective > 100.0, "{effective}");
        assert_eq!(
            status.view,
            format!(
                "Fit \u{b7} {} \u{b7} 2\u{d7}",
                title::percent_text(effective)
            )
        );
        assert_eq!(
            scene.derive().title.zoom_percent,
            title::percent_text(effective)
        );

        let mut inputs = scene.inputs();
        inputs.clients = Some(3);
        inputs.rendering = true;
        let mut workspace = Workspace::default();
        workspace.derive(&inputs);
        assert_eq!(workspace.status.clients, "3 agents connected");
        assert_eq!(workspace.status.render, "Rendering…");
        assert!(workspace.status.render_shown, "a wait is always said");
        assert_eq!(workspace.canvas.render_bar, None, "no long render");

        // A long render shows its finished share in the status bar, floored to whole percent, and
        // as the bar over the plain photograph.
        inputs.render_bar = Some(canvas::RenderBar {
            generation: 4,
            fraction: 0.427,
        });
        workspace.derive(&inputs);
        assert_eq!(workspace.status.render, "Rendering… 42%");
        assert_eq!(workspace.canvas.render_bar, Some(0.427));

        // A comparison waiting past its delay draws the loading bar over the photograph.
        assert!(!workspace.canvas.compare_loading);
        inputs.compare_loading = true;
        workspace.derive(&inputs);
        assert!(workspace.canvas.compare_loading);
        inputs.compare_loading = false;

        // A drafted RAW white balance approximated on the developed planes says it is
        // approximate beside its own time.
        let mut inputs = scene.inputs();
        inputs.render = Some(status::RenderTime {
            ms: 9.4,
            approximate: true,
        });
        workspace.derive(&inputs);
        assert_eq!(workspace.status.render, "Approximate render \u{b7} 9 ms");

        // The GPU stage's output on screen names itself and its own time, whatever CPU frame
        // stands behind it and whatever render is still running, and no bar is drawn over it:
        // the exact phase still running is not the picture.
        inputs.gpu_frame_us = Some(1600);
        inputs.rendering = true;
        inputs.render_bar = Some(canvas::RenderBar {
            generation: 4,
            fraction: 0.427,
        });
        workspace.derive(&inputs);
        assert_eq!(workspace.status.render, "GPU preview \u{b7} 2 ms");
        assert_eq!(workspace.canvas.render_bar, None, "no bar over a GPU frame");

        // A gesture drawn on the CPU for a reason that lasts says why beside the render slot, and
        // the next GPU frame on screen clears it.
        let mut inputs = scene.inputs();
        inputs.cpu_reason = Some(status::CpuReason {
            code: "budget-exceeded",
            layer: None,
            compiling_for: None,
        });
        workspace.derive(&inputs);
        assert_eq!(
            workspace
                .status
                .fallback
                .as_ref()
                .map(|n| n.phrase.as_str()),
            Some("GPU memory full")
        );
        assert_eq!(
            workspace.status.render, "Exact render \u{b7} 41 ms",
            "the render slot is its own"
        );
        inputs.gpu_frame_us = Some(1600);
        workspace.derive(&inputs);
        assert_eq!(workspace.status.fallback, None, "a GPU frame clears it");
        inputs.gpu_frame_us = None;
        inputs.cpu_reason = Some(status::CpuReason {
            code: "boundary-pending",
            layer: None,
            compiling_for: None,
        });
        workspace.derive(&inputs);
        assert_eq!(
            workspace.status.fallback, None,
            "a passing reason says nothing"
        );
        workspace.derive(&scene.inputs());
        assert_eq!(
            workspace.status.fallback, None,
            "and neither does no reason"
        );

        // The reference renderer's notice is the session's: said at rest, before any reason a
        // gesture's tick gives, and never beside a GPU frame; a renderer the photo surface has not
        // checked yet says nothing.
        let phrase = |workspace: &Workspace| {
            workspace
                .status
                .fallback
                .as_ref()
                .map(|notice| notice.phrase.clone())
        };
        let mut lost = scene.session.clone();
        lost.renderer =
            luxforge_core::Renderer::reference(luxforge_core::RendererReason::DeviceLost);
        let mut inputs = scene.inputs();
        inputs.session = &lost;
        workspace.derive(&inputs);
        assert_eq!(phrase(&workspace).as_deref(), Some("Reference renderer"));
        for code in ["device-lost", "budget-exceeded"] {
            inputs.cpu_reason = Some(status::CpuReason {
                code,
                layer: None,
                compiling_for: None,
            });
            workspace.derive(&inputs);
            assert_eq!(
                phrase(&workspace).as_deref(),
                Some("Reference renderer"),
                "{code}: during a gesture too"
            );
        }
        inputs.gpu_frame_us = Some(1600);
        workspace.derive(&inputs);
        assert_eq!(workspace.status.fallback, None, "never beside a GPU frame");
        let mut pending = scene.session.clone();
        pending.renderer =
            luxforge_core::Renderer::reference(luxforge_core::RendererReason::SurfacePending);
        let mut inputs = scene.inputs();
        inputs.session = &pending;
        workspace.derive(&inputs);
        assert_eq!(
            workspace.status.fallback, None,
            "the surface has not checked its stage"
        );
        // A GPU on the platform's software adapter names itself in the render slot, at rest and
        // during a gesture, with no notice of the reference's.
        let mut software = scene.session.clone();
        software.renderer = luxforge_core::Renderer::gpu_software();
        let mut inputs = scene.inputs();
        inputs.session = &software;
        inputs.gpu_frame_us = Some(120_400);
        workspace.derive(&inputs);
        assert_eq!(
            workspace.status.render,
            "Software GPU preview \u{b7} 120 ms"
        );
        assert_eq!(workspace.status.fallback, None);
        inputs.gpu_at_rest = true;
        workspace.derive(&inputs);
        assert_eq!(workspace.status.render, "Software GPU render \u{b7} 120 ms");
        let mut inputs = scene.inputs();
        inputs.gpu_frame_us = Some(2_400);
        workspace.derive(&inputs);
        assert_eq!(workspace.status.render, "GPU preview \u{b7} 2 ms");

        // Nobody else connected is a count of none, with the dot unlit.
        let mut inputs = scene.inputs();
        inputs.clients = Some(0);
        workspace.derive(&inputs);
        assert_eq!(workspace.status.clients, "");
        assert!(!workspace.status.agents_connected);

        // No local server is a stated fact, never a client count of zero.
        let mut inputs = scene.inputs();
        inputs.clients = None;
        inputs.render = None;
        workspace.derive(&inputs);
        assert_eq!(workspace.status.clients, "Agent access unavailable");
        assert!(!workspace.status.agents_connected);
        assert_eq!(workspace.status.render, "Idle");
    }

    /// The title bar names the file, its dimensions and the format the core reports, and no colour
    /// space, because the core reports none.
    #[test]
    fn the_title_identity_is_the_dimensions_and_the_reported_format() {
        let scene = Scene::new(vec![crop_descriptor()]).opened(Vec::new());
        let title = scene.derive().title;
        assert_eq!(title.file_name.as_deref(), Some("photo.jpg"));
        assert_eq!(
            title.identity.as_deref(),
            Some("480 \u{d7} 320 \u{b7} JPEG")
        );
        assert_eq!(title.zoom_segment, title::SEGMENT_FIT);
        // An entry with no parent has nothing to undo, and nothing has been undone to redo.
        assert!(!title.can_undo && !title.can_redo);
        let mut undone = Scene::new(vec![crop_descriptor()]).opened(Vec::new());
        let state = undone.document.state.as_mut().expect("an open photo");
        state.redo.push(EntryId::new());
        state.current_entry.undo_parent = Some(EntryId::new());
        let title = undone.derive().title;
        assert!(title.can_undo && title.can_redo);
        // An open draft refuses both, so the title bar offers neither.
        undone.slider_draft = Some(("set-basic".into(), "exposure".into(), false));
        let title = undone.derive().title;
        assert!(!title.can_undo && !title.can_redo);
        let mut inputs = scene.inputs();
        inputs.dimensions = None;
        let mut workspace = Workspace::default();
        workspace.derive(&inputs);
        assert_eq!(workspace.title.identity, None);
        assert_eq!(
            workspace.title.zoom_percent, "%",
            "nothing gives Fit a size yet"
        );
    }

    #[test]
    fn a_historical_preview_disables_every_control_and_dims_the_reset() {
        let crop = crop_descriptor();
        let mut scene = Scene::new(vec![crop.clone()]).opened(Vec::new());
        assert!(section(&scene.derive(), &crop.id).reset.is_some());
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Entry(EntryId::new()),
        );
        let workspace = scene.derive();
        let section = section(&workspace, &crop.id);
        assert!(!section.enabled);
        assert_eq!(section.disabled_reason.as_deref(), Some(NOT_CURRENT));
        assert!(
            section.reset.is_some(),
            "a section that cannot edit keeps its reset, dimmed, so the header keeps its height"
        );
        assert!(
            section.expanded,
            "the values stay visible while the preview is shown"
        );
        for control in control_tree::walk(&section.controls) {
            match control {
                ControlModel::Action(action) => {
                    assert!(!action.runnable, "{} stayed runnable", action.action)
                }
                ControlModel::CropFrame(frame) => {
                    assert!(!frame.enabled && !frame.can_swap && !frame.can_apply)
                }
                _ => {}
            }
        }
    }

    #[test]
    fn the_empty_workspace_says_what_it_is_waiting_for() {
        let scene = Scene::new(Vec::new());
        let mut workspace = Workspace::default();
        let mut inputs = scene.inputs();
        inputs.modules_ready = false;
        inputs.photo = false;
        workspace.derive(&inputs);
        assert_eq!(
            workspace.tools.status.message(),
            Some("Loading tool modules…")
        );
        assert_eq!(workspace.canvas.photo, canvas::PhotoView::Closed);
        workspace.derive(&scene.inputs());
        assert_eq!(
            workspace.tools.status.message(),
            Some("No tool modules are available")
        );
        // Snapshot evidence names every section it drew.
        let scene = Scene::new(vec![crop_descriptor()]).opened(Vec::new());
        assert_eq!(scene.derive().expanded(), json!({"luxforge.crop": true}));
    }

    #[test]
    fn every_declared_control_maps_to_plain_data_and_local_curve_state_survives_refresh() {
        let fixture = controls_descriptor();
        let mut scene = Scene::new(vec![fixture.clone(), crop_descriptor()]).opened(Vec::new());
        let mut workspace = Workspace::default();
        workspace.derive(&scene.inputs());
        let fixture_section = section(&workspace, &fixture.id);
        // The fixture declares its controls inside one group, which the panel draws without a
        // header: the group's controls are the section's own rows.
        let controls = &fixture_section.controls;
        assert!(
            !controls
                .iter()
                .any(|control| matches!(control, ControlModel::Group(_))),
            "a module's only group draws no header"
        );
        let ControlModel::Slider(amount) = &controls[0] else {
            panic!("number")
        };
        assert_eq!(
            (
                amount.spec.min,
                amount.spec.max,
                amount.spec.soft_min,
                amount.spec.soft_max
            ),
            (-10.0, 10.0, -5.0, 5.0)
        );
        assert_eq!(
            (amount.spec.step, amount.spec.fine_step, amount.spec.zero),
            (0.1, 0.01, 0.0)
        );
        assert!(matches!(amount.rail, tools::RailStyle::Temperature));
        assert!(
            matches!(controls[1], ControlModel::Slider(ref field) if field.style == tools::NumberControlStyle::Stepper { rail: false })
        );
        assert!(
            matches!(controls[2], ControlModel::Slider(ref field) if field.style == tools::NumberControlStyle::Field)
        );
        assert!(matches!(controls[3], ControlModel::Toggle(ref field) if !field.on));
        assert!(
            matches!(controls[4], ControlModel::Enum(ref field) if field.style == tools::ChoiceControlStyle::Menu)
        );
        assert!(
            matches!(controls[5], ControlModel::Color(ref field) if field.style == tools::ColorControlStyle::Picker && field.rgb == [32,64,128])
        );
        assert!(
            matches!(controls[6], ControlModel::Curve(ref field) if field.channels.len() == 2 && field.sample_query == "fixture-samples" && field.points.len() == 3)
        );
        assert!(
            matches!(controls[7], ControlModel::Action(ref field) if field.style == tools::ActionControlStyle::Icon && field.icon.as_deref() == Some("reset"))
        );
        let crop = section(&workspace, "luxforge.crop").clone();
        let fixture_before = fixture_section.clone();
        let curve = scene
            .control_ui
            .curve_mut(("fixture-set".into(), "master".into()));
        curve.channel = 1;
        curve.point = Some(2);
        curve.samples.insert(
            "red".into(),
            tools::CurveSamples {
                asset: scene.document.state.as_ref().unwrap().asset.id.clone(),
                entry: scene.document.display_entry.clone().unwrap(),
                source: json!([[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]]),
                points: vec![[0.0, 0.0], [1.0, 1.0]],
                version: 7,
                ..Default::default()
            },
        );
        // A recorded collapse of the only group changes nothing: that group has no header, so
        // its controls are always shown.
        scene
            .control_ui
            .group_expanded
            .insert(tools::group_key(&fixture.id, &[0]), false);
        workspace.derive(&scene.inputs());
        let fixture_section = section(&workspace, &fixture.id);
        assert_ne!(fixture_section, &fixture_before);
        assert_eq!(section(&workspace, "luxforge.crop"), &crop);
        assert_eq!(
            fixture_section.controls.len(),
            8,
            "every control is still drawn"
        );
        assert!(
            matches!(fixture_section.controls[6], ControlModel::Curve(ref field) if field.selected_channel == 1 && field.selected_point == Some(2) && field.sampled.len() == 2)
        );
        let original_entry = scene
            .document
            .display_entry
            .replace(EntryId::new())
            .unwrap();
        workspace.derive(&scene.inputs());
        assert!(
            matches!(section(&workspace, &fixture.id).controls[6], ControlModel::Curve(ref field) if field.sampled.is_empty()),
            "a different entry cannot reuse sampled geometry for identical control points"
        );
        scene.document.display_entry = Some(original_entry);
        workspace.derive(&scene.inputs());
        scene.fields.set(
            "fixture-set",
            "red",
            "[[0.0,0.0],[0.5,0.7],[1.0,1.0]]".into(),
        );
        workspace.derive(&scene.inputs());
        assert!(
            matches!(section(&workspace, &fixture.id).controls[6], ControlModel::Curve(ref field) if field.sampled.is_empty()),
            "old sampled geometry is hidden until the query matches the current points"
        );
        assert_eq!(section(&workspace, "luxforge.crop"), &crop);
    }

    /// A stacked module whose controls are one group draws that group's controls straight under
    /// its band: no sub-group header, no disclosure and no caption, and a recorded collapse of that
    /// group changes nothing. The band keeps the module's reset. Modules with more than one group
    /// keep their headers, a tabbed module keeps its groups as tabs, and the descriptors that
    /// `module.list` returns are untouched.
    #[test]
    fn a_modules_only_group_is_drawn_without_a_header_and_never_collapses() {
        let modules = descriptors();
        let mut scene = Scene::new(modules.clone())
            .all_expanded()
            .opened(Vec::new());
        scene.developer = true;
        scene.settings.flags = Some(crate::state::testing::flags_on(&[
            luxforge_core::flags::GRAIN,
        ]));
        if let Some(state) = &mut scene.document.state {
            state.asset.source = crate::state::testing::raw_source();
        }
        let workspace = scene.derive();
        let groups = |section: &tools::SectionModel| {
            section
                .controls
                .iter()
                .filter(|control| matches!(control, ControlModel::Group(_)))
                .count()
        };
        for id in [
            crate::state::testing::POINT_MODULE,
            "luxforge.presence",
            "luxforge.vignette",
            "luxforge.grain",
        ] {
            let module = modules.iter().find(|module| module.id == id).unwrap();
            let [luxforge_core::Control::Group(luxforge_core::GroupControl { controls, .. })] =
                module.controls.as_slice()
            else {
                panic!("{id} declares exactly one group");
            };
            let drawn = section(&workspace, id);
            assert_eq!(groups(drawn), 0, "{id} draws no sub-group header");
            assert_eq!(
                drawn.controls.len(),
                controls.len(),
                "{id} draws every control of its only group directly"
            );
            assert_eq!(
                drawn.reset.as_ref().map(|reset| reset.action.as_str()),
                module.reset.as_ref().map(|reset| reset.action.as_str()),
                "{id} keeps the band's own reset"
            );
        }
        assert_eq!(groups(section(&workspace, "luxforge.basic")), 3);
        let mixer = section(&workspace, "luxforge.mixer");
        assert_eq!(groups(mixer), 4, "a tabbed module keeps its groups as tabs");
        assert!(matches!(mixer.layout, tools::SectionLayout::Tabs { .. }));

        // The only group has nothing to collapse: a recorded collapse, however it got there,
        // leaves every control drawn.
        let before = section(&workspace, "luxforge.vignette").controls.clone();
        scene
            .control_ui
            .group_expanded
            .insert(tools::group_key("luxforge.vignette", &[0]), false);
        let collapsed = scene.derive();
        assert_eq!(section(&collapsed, "luxforge.vignette").controls, before);
        // A group of a multi-group module still collapses.
        scene
            .control_ui
            .group_expanded
            .insert(tools::group_key("luxforge.basic", &[1]), false);
        let toggled = scene.derive();
        let ControlModel::Group(tone) = &section(&toggled, "luxforge.basic").controls[1] else {
            panic!("Basic's second group")
        };
        assert!(!tone.expanded);
        // The descriptors are what the API lists, unchanged.
        assert_eq!(scene.modules, modules);
    }

    /// The Tone curve section, directly after Presence, draws the curve with no label line of its
    /// own (the band names it), then the region sliders, all in one stack. The Points list starts
    /// closed and has room for sixteen points.
    #[test]
    fn the_tone_curve_section_draws_its_curve_without_a_label_line_with_the_hint_and_points_closed()
    {
        let scene = Scene::new(descriptors()).all_expanded().opened(Vec::new());
        let workspace = scene.derive();
        let order: Vec<&str> = workspace
            .tools
            .all()
            .map(|section| section.module_id.as_str())
            .collect();
        let basic = order
            .iter()
            .position(|id| *id == "luxforge.basic")
            .expect("Basic");
        assert_eq!(
            order.get(basic..basic + 4),
            Some(
                &[
                    "luxforge.basic",
                    "luxforge.presence",
                    "luxforge.curve",
                    "luxforge.mixer"
                ][..]
            ),
            "Basic, Presence, the Tone curve and the Colour mixer lead the adjustments: {order:?}"
        );
        let drawn = section(&workspace, "luxforge.curve");
        assert_eq!(drawn.layout, tools::SectionLayout::Stacked);
        let Some(ControlModel::Curve(curve)) = drawn.controls.first() else {
            panic!("the section starts with its curve: {:?}", drawn.controls);
        };
        assert_eq!(
            drawn.controls.len(),
            9,
            "the curve, four regions, three splits and the picker"
        );
        assert_eq!(curve.label, "Tone curve");
        assert!(!curve.label_shown, "the band already names the curve");
        assert_eq!(curve.hint.as_deref(), Some(tools::CURVE_HINT));
        assert!(!curve.points_open, "the Points list starts closed");
        assert_eq!(curve.points_max, 16);
        assert!(curve.background, "the histogram is drawn behind the plot");
        assert_eq!(curve.sample_query, "sample-curve");
        assert_eq!(
            drawn.reset.as_ref().map(|reset| reset.action.as_str()),
            Some("reset-curve"),
            "the band carries the module reset"
        );
    }

    /// A one-group tabbed module is still tabs: the rule is for stacked sections only.
    #[test]
    fn a_tabbed_module_with_one_group_keeps_it() {
        let mut tabs = tabs_descriptor();
        tabs.controls.truncate(1);
        let scene = Scene::new(vec![tabs.clone()]).opened(Vec::new());
        let workspace = scene.derive();
        let drawn = section(&workspace, &tabs.id);
        assert!(matches!(
            drawn.controls.as_slice(),
            [ControlModel::Group(_)]
        ));
        assert_eq!(drawn.layout, tools::SectionLayout::Tabs { selected: 0 });
    }

    /// The tab a `layout: tabs` module shows is its session's view selection: it changes only that
    /// section and no recipe.
    #[test]
    fn selecting_a_tab_changes_only_its_own_section_and_no_recipe() {
        let tabs = tabs_descriptor();
        let mut scene = Scene::new(vec![tabs.clone(), crop_descriptor()]).opened(Vec::new());
        let mut workspace = Workspace::default();
        workspace.derive(&scene.inputs());
        let tabs_section = section(&workspace, &tabs.id);
        assert_eq!(
            tabs_section.layout,
            tools::SectionLayout::Tabs { selected: 0 },
            "the default tab is the first group"
        );
        let recipe_before = scene
            .document
            .state
            .as_ref()
            .map(|state| state.current_entry.snapshot.recipe.layers.clone());
        let crop = section(&workspace, "luxforge.crop").clone();

        scene.session.workspace.views = vec![luxforge_core::ViewSelection {
            module: tabs.id.clone(),
            group: None,
            view: "second".into(),
        }];
        workspace.derive(&scene.inputs());
        let selected = section(&workspace, &tabs.id);
        assert_eq!(selected.layout, tools::SectionLayout::Tabs { selected: 1 });
        assert_eq!(
            section(&workspace, "luxforge.crop"),
            &crop,
            "an unrelated section is unchanged"
        );
        assert_eq!(
            scene.document.state.as_ref().map(|state| state
                .current_entry
                .snapshot
                .recipe
                .layers
                .clone()),
            recipe_before,
            "selecting a tab changes no recipe"
        );

        // A selection naming a view the descriptor no longer declares shows the first view rather
        // than pointing past the end.
        scene.session.workspace.views[0].view = "gone".into();
        workspace.derive(&scene.inputs());
        assert_eq!(
            section(&workspace, &tabs.id).layout,
            tools::SectionLayout::Tabs { selected: 0 },
            "an undeclared view shows the first"
        );
    }

    #[test]
    fn cached_canvas_versions_track_picker_fractions_selection_and_drag_state() {
        let fixture = controls_descriptor();
        let mut scene = Scene::new(vec![fixture.clone()]).opened(Vec::new());
        let mut workspace = Workspace::default();
        workspace.derive(&scene.inputs());
        let versions = |workspace: &Workspace| {
            // The fixture's only group draws no header, so its controls are the section's rows.
            let controls = &section(workspace, &fixture.id).controls;
            let (ControlModel::Color(color), ControlModel::Curve(curve)) =
                (&controls[5], &controls[6])
            else {
                panic!("canvas controls")
            };
            (color.version, curve.version, color.picker_hsv)
        };
        let initial = versions(&workspace);
        scene.dragging = Some(("fixture-set".into(), "rgb".into()));
        workspace.derive(&scene.inputs());
        assert_ne!(versions(&workspace).0, initial.0);
        scene.dragging = Some(("fixture-set".into(), "master".into()));
        workspace.derive(&scene.inputs());
        assert_ne!(versions(&workspace).1, initial.1);
        scene.dragging = None;
        scene
            .control_ui
            .curve_mut(("fixture-set".into(), "master".into()))
            .point = Some(1);
        workspace.derive(&scene.inputs());
        assert_ne!(versions(&workspace).1, initial.1);
        scene
            .control_ui
            .color_mut(("fixture-set".into(), "rgb".into()))
            .hsv = Some(tools::PickerHsv {
            rgb: [32, 64, 128],
            hsv: [0.7, 0.75, 0.5],
        });
        workspace.derive(&scene.inputs());
        assert_eq!(versions(&workspace).2, Some([0.7, 0.75, 0.5]));
        assert_ne!(versions(&workspace).0, initial.0);
        scene.fields.set("fixture-set", "rgb", "[0,255,0]".into());
        workspace.derive(&scene.inputs());
        assert_eq!(versions(&workspace).2, None, "the field is authoritative");
    }

    /// The Presets section's model, from the section the registry's presets control generates.
    fn presets_of(workspace: &Workspace) -> &presets::PresetsModel {
        section(workspace, "luxforge.presets")
            .presets()
            .expect("the presets module renders its library")
    }

    fn counts(unsupported: usize, refused: usize) -> luxforge_core::ReportCounts {
        luxforge_core::ReportCounts {
            mapped: 3,
            neutral: 1,
            unsupported,
            refused,
        }
    }

    /// A library of several presets, listed once so two scenes can hold the same identities.
    fn several_presets() -> Vec<luxforge_core::PresetSummary> {
        vec![
            listed("Clean", "Imported", Some(counts(0, 0))),
            listed("Lossy", "Imported", Some(counts(0, 2))),
            listed("Warm", "User presets", None),
            listed("Cool", "User presets", None),
        ]
    }

    /// A scene with that library and, when `expanded`, every section open.
    fn library_scene(expanded: bool, presets: &[luxforge_core::PresetSummary]) -> Scene {
        let mut scene = Scene::new(descriptors());
        if expanded {
            scene = scene.all_expanded();
        }
        let mut scene = scene.opened(Vec::new());
        scene.developer = true;
        scene.presets.adopt(presets.to_vec(), 5);
        scene
    }

    /// The derive builds control models only for a section that shows them: the view skips every
    /// other body, and the Presets library clones each preset's settings and strings.
    #[test]
    fn a_collapsed_section_builds_no_controls_and_an_expanded_one_has_them() {
        let mut scene = library_scene(false, &several_presets());
        let workspace = scene.derive();
        for section in workspace.tools.all() {
            let declared = scene
                .modules
                .iter()
                .find(|module| module.id == section.module_id)
                .expect("the section's module");
            if section.shows_controls() {
                assert!(
                    declared.controls.is_empty() || !section.controls.is_empty(),
                    "{} is open and builds its controls",
                    section.module_id
                );
            } else {
                assert!(
                    section.controls.is_empty(),
                    "{} is collapsed and builds none",
                    section.module_id
                );
            }
        }
        let presets = section(&workspace, "luxforge.presets");
        assert!(!presets.expanded, "the library starts collapsed");
        assert!(presets.controls.is_empty() && presets.presets().is_none());
        assert!(section(&workspace, "luxforge.basic").expanded);
        assert!(!section(&workspace, "luxforge.basic").controls.is_empty());

        scene.expanded.insert("luxforge.presets".into(), true);
        let workspace = scene.derive();
        let presets = section(&workspace, "luxforge.presets");
        assert_eq!(presets.presets().expect("the library").rows().count(), 4);

        scene.expanded.insert("luxforge.presets".into(), false);
        let workspace = scene.derive();
        assert!(section(&workspace, "luxforge.presets").presets().is_none());
    }

    /// A module that is unavailable draws no controls, expanded or not.
    #[test]
    fn an_unavailable_section_builds_no_controls_but_reports_the_ones_it_would_show() {
        let mut scene = library_scene(true, &several_presets());
        let vignette = scene
            .modules
            .iter_mut()
            .find(|module| module.id == "luxforge.vignette")
            .expect("the vignette module");
        vignette.availability = Availability::Unavailable {
            reason: "disabled by --disable-module".into(),
        };
        let workspace = scene.derive();
        let vignette = section(&workspace, "luxforge.vignette");
        assert!(vignette.expanded && vignette.unavailable.is_some());
        assert!(vignette.controls.is_empty());
        let inputs = scene.inputs();
        let built = tools::controls_of(vignette, &inputs);
        assert!(!built.is_empty(), "the on-demand build has the controls");
        assert!(
            control_tree::walk(&built).all(|control| match control {
                ControlModel::Group(group) => !group.enabled,
                ControlModel::Slider(_) => true,
                _ => true,
            }),
            "an unavailable module's groups are disabled, as an always-built section held them"
        );
        let report = Workspace::section_controls(&workspace.tools.with_controls(&inputs));
        assert!(
            report["luxforge.vignette"]
                .as_array()
                .is_some_and(|controls| !controls.is_empty()),
            "the evidence report still lists the unavailable section's controls"
        );
    }

    /// What a report reads for a collapsed section, built on demand, is exactly what the same
    /// section held when the derive always built it: the models, the evidence `section_controls`
    /// and `pickers` JSON, and the Presets library.
    #[test]
    fn a_collapsed_sections_report_equals_the_one_an_always_built_section_gave() {
        let presets = several_presets();
        let collapsed = library_scene(false, &presets);
        let open = library_scene(true, &presets);
        let collapsed_workspace = collapsed.derive();
        let open_workspace = open.derive();
        let (collapsed_inputs, open_inputs) = (collapsed.inputs(), open.inputs());
        let from_collapsed = collapsed_workspace.tools.with_controls(&collapsed_inputs);
        let from_open = open_workspace.tools.with_controls(&open_inputs);
        assert_eq!(from_collapsed.len(), from_open.len());
        let mut built_on_demand = 0;
        for (left, right) in from_collapsed.iter().zip(&from_open) {
            assert_eq!(left.section.module_id, right.section.module_id);
            assert!(right.section.shows_controls());
            assert_eq!(
                left.controls, right.controls,
                "{} reports the same controls collapsed or open",
                left.section.module_id
            );
            if !left.section.shows_controls() {
                built_on_demand += 1;
                assert!(matches!(left.controls, std::borrow::Cow::Owned(_)));
            }
        }
        assert!(built_on_demand > 3, "several sections were collapsed");
        let json = Workspace::section_controls(&from_collapsed);
        assert_eq!(json, Workspace::section_controls(&from_open));
        assert!(
            json["luxforge.detail"]
                .as_array()
                .is_some_and(|controls| controls.len() > 2),
            "a collapsed section's controls are listed: {json}"
        );
        assert_eq!(
            Workspace::pickers(&from_collapsed),
            Workspace::pickers(&from_open)
        );
        let library = |sections: &[tools::SectionControls<'_>]| {
            sections
                .iter()
                .find_map(|reported| tools::presets_in(&reported.controls).cloned())
        };
        let presets = library(&from_collapsed).expect("the collapsed library");
        assert_eq!(presets.rows().count(), 4);
        assert_eq!(Some(presets), library(&from_open));
    }

    #[test]
    fn the_library_is_grouped_as_listed_with_its_partial_badges_and_unavailable_reasons() {
        let mut scene = Scene::new(descriptors()).all_expanded().opened(Vec::new());
        let mut legacy = listed("Legacy", "Imported", Some(counts(0, 0)));
        legacy.unavailable = vec!["set-curve".into()];
        scene.presets.adopt(
            vec![
                listed("Clean", "Imported", Some(counts(0, 0))),
                legacy,
                // Groups are unique ignoring case, so this row belongs under the same heading.
                listed("Lossy", "imported", Some(counts(0, 2))),
                listed("Warm", "User presets", None),
            ],
            5,
        );
        let workspace = scene.derive();
        let presets = presets_of(&workspace);
        let headings: Vec<(&str, Vec<&str>)> = presets
            .groups
            .iter()
            .map(|group| {
                (
                    group.name.as_str(),
                    group.rows.iter().map(|row| row.name.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            headings,
            [
                ("Imported", vec!["Clean", "Legacy", "Lossy"]),
                ("User presets", vec!["Warm"])
            ]
        );
        let rows: Vec<_> = presets.rows().collect();
        assert_eq!(
            rows.iter().map(|row| row.partial).collect::<Vec<_>>(),
            [false, false, true, false],
            "only unsupported or refused settings make a preset partial"
        );
        assert_eq!(
            rows[2].counts.as_deref(),
            Some("4 settings imported, 2 not supported"),
            "the badge's tooltip gives the report counts"
        );
        assert_eq!(rows[3].counts, None, "a native preset has no report");
        assert_eq!(
            rows[1].unavailable.as_deref(),
            Some("Cannot apply: set-curve is unavailable")
        );
        assert!(!rows[1].enabled, "an unavailable preset cannot apply");
        assert!(rows[0].enabled && rows[2].enabled && rows[3].enabled);
        assert_eq!(
            rows.iter().map(|row| row.imported).collect::<Vec<_>>(),
            [true, true, true, false],
            "only an import has a report to copy"
        );
        assert!(!presets.empty && !presets.loading && presets.error.is_none());
    }

    #[test]
    fn loading_empty_and_failed_libraries_say_so() {
        let mut scene = Scene::new(descriptors()).all_expanded().opened(Vec::new());
        let workspace = scene.derive();
        assert!(presets_of(&workspace).loading, "nothing has answered yet");
        assert!(!presets_of(&workspace).empty);
        scene.presets.adopt(Vec::new(), 1);
        let workspace = scene.derive();
        assert!(presets_of(&workspace).empty && !presets_of(&workspace).loading);
        scene.presets.failed("catalog: busy".into());
        let workspace = scene.derive();
        assert_eq!(
            presets_of(&workspace).error.as_deref(),
            Some("catalog: busy")
        );
        // A listing read at an older sequence never replaces a newer one.
        assert!(
            !scene
                .presets
                .adopt(vec![listed("Old", "Imported", None)], 0)
        );
        assert!(
            scene
                .presets
                .adopt(vec![listed("New", "Imported", None)], 2)
        );
        let workspace = scene.derive();
        assert_eq!(
            presets_of(&workspace)
                .rows()
                .next()
                .map(|row| row.name.as_str()),
            Some("New")
        );
        assert!(presets_of(&workspace).error.is_none());
    }

    #[test]
    fn a_preset_applies_only_where_an_edit_could_and_never_over_a_draft() {
        let mut scene = Scene::new(descriptors()).all_expanded();
        scene
            .presets
            .adopt(vec![listed("Warm", "User presets", None)], 1);
        let enabled = |scene: &Scene| {
            let workspace = scene.derive();
            let presets = presets_of(&workspace);
            (
                presets.rows().all(|row| row.enabled),
                presets.apply_disabled.clone(),
            )
        };
        assert_eq!(enabled(&scene), (false, Some("No photo is open".into())));
        scene = scene.opened(Vec::new());
        scene
            .presets
            .adopt(vec![listed("Warm", "User presets", None)], 1);
        assert_eq!(enabled(&scene), (true, None));
        scene.busy = true;
        assert_eq!(
            enabled(&scene),
            (false, Some("Waiting for the last request".into()))
        );
        scene.busy = false;
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Entry(EntryId::new()),
        );
        assert_eq!(enabled(&scene), (false, Some(NOT_CURRENT.into())));
        crate::state::testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            luxforge_core::HistorySelection::Current,
        );
        scene.draft = Some(CropDraft::neutral(
            luxforge_core::CropStage {
                width: 480,
                height: 320,
                angle: 0.0,
            },
            0,
        ));
        assert_eq!(
            enabled(&scene),
            (
                false,
                Some("Finish the open draft before applying a preset".into())
            )
        );
        scene.draft = None;
        assert_eq!(enabled(&scene), (true, None));
    }

    #[test]
    fn the_palette_offers_each_applicable_preset_with_its_rows_own_message() {
        let mut scene = Scene::new(descriptors()).all_expanded().opened(Vec::new());
        scene.palette.open = true;
        let mut legacy = listed("Legacy", "Imported", Some(counts(0, 0)));
        legacy.unavailable = vec!["set-curve".into()];
        scene
            .presets
            .adopt(vec![legacy, listed("Warm", "User presets", None)], 1);
        let workspace = scene.derive();
        let row = presets_of(&workspace)
            .rows()
            .find(|row| row.name == "Warm")
            .expect("the Warm row")
            .clone();
        let entries: Vec<_> = workspace
            .palette
            .entries
            .iter()
            .filter(|entry| entry.label.starts_with("Apply preset: "))
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "one entry per preset that can apply in this build"
        );
        assert_eq!(entries[0].label, "Apply preset: Warm");
        assert_eq!(
            entries[0].detail,
            "edit.apply-settings \u{00b7} User presets"
        );
        assert_eq!(
            entries[0].action,
            crate::state::palette::PaletteAction::Run {
                action: "apply-settings".into(),
                preset: row.apply.expect("the row applies"),
            },
            "the palette runs exactly what a click on the row runs"
        );
    }

    #[test]
    fn the_create_form_offers_each_presettable_group_and_is_ready_only_when_complete() {
        let mut scene = Scene::new(descriptors()).all_expanded().opened(Vec::new());
        scene.presets.adopt(Vec::new(), 1);
        let form = |scene: &Scene| presets_of(&scene.derive()).form.clone();
        let opened = form(&scene);
        assert!(!opened.open);
        assert_eq!(opened.group, "User presets");
        assert_eq!(
            opened
                .checks
                .iter()
                .filter(|check| !check.checked)
                .map(|check| check.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Basic \u{00b7} White balance",
                "Lens correction \u{00b7} Colour fringes",
                "Lens correction \u{00b7} Lens vignetting"
            ],
            "what belongs to one photograph or lens is left out by default"
        );
        assert!(!opened.can_create, "a preset needs a name");
        scene.preset_form.open = true;
        scene.preset_form.name = "Tone only".into();
        assert!(form(&scene).can_create);
        for check in &opened.checks {
            scene.preset_form.checked.insert(check.id.clone(), false);
        }
        assert!(
            !form(&scene).can_create,
            "a preset needs at least one group"
        );
        scene
            .preset_form
            .checked
            .insert("luxforge.basic/tone".into(), true);
        assert!(form(&scene).can_create);
        scene.busy = true;
        assert!(!form(&scene).can_create);
        scene.busy = false;
        scene.presets.pending = true;
        assert!(!form(&scene).can_create, "one library request at a time");
        scene.presets.pending = false;
        scene.document.state = None;
        assert!(
            !form(&scene).can_create,
            "capture reads the displayed photo"
        );
    }

    /// What a photo offers follows the source kinds each module's effects declare, and nothing
    /// here names a module: the kind-specific modules are found by their declarations. On a JPEG
    /// and on a RAW photo, a module has a section, palette entries, its mode shortcut, a place in
    /// the mode strip and a pick gate only when it applies to that kind, and every other module
    /// offers the same on both.
    #[test]
    fn sections_palette_shortcuts_and_the_pick_gate_follow_the_declared_sources() {
        use luxforge_core::SourceTag;
        let modules = descriptors();
        let every_kind = |module: &ModuleDescriptor| {
            SourceTag::ALL
                .into_iter()
                .all(|kind| module.applies_to(kind))
        };
        assert!(
            modules
                .iter()
                .any(|module| module.applies_to(SourceTag::Raw)
                    && !module.applies_to(SourceTag::Jpeg)),
            "a registered module applies only to RAW photos"
        );
        // The module that owns a palette entry: the declarer of its action or reset, or its mode.
        let owner = |action: &palette::PaletteAction| -> Option<String> {
            match action {
                palette::PaletteAction::Run { action, .. } => modules
                    .iter()
                    .find(|module| {
                        module.action(action).is_some()
                            || module
                                .reset
                                .as_ref()
                                .is_some_and(|reset| &reset.action == action)
                    })
                    .map(|module| module.id.clone()),
                palette::PaletteAction::Mode(mode) => Some(mode.clone()),
                _ => None,
            }
        };
        let mut offered = Vec::new();
        for kind in SourceTag::ALL {
            let label = kind.label();
            let mut scene = Scene::new(modules.clone()).opened(Vec::new());
            scene.developer = true;
            scene.palette.open = true;
            if kind == SourceTag::Raw {
                scene
                    .document
                    .state
                    .as_mut()
                    .expect("an asset")
                    .asset
                    .source = crate::state::testing::raw_source();
            }
            assert_eq!(
                scene
                    .document
                    .state
                    .as_ref()
                    .map(|state| state.asset.source.tag()),
                Some(kind)
            );
            let workspace = scene.derive();
            let sections: Vec<&str> = workspace
                .tools
                .all()
                .map(|section| section.module_id.as_str())
                .collect();
            let listed: HashSet<String> = workspace
                .palette
                .entries
                .iter()
                .filter_map(|entry| owner(&entry.action))
                .collect();
            let shortcuts = tools::mode_shortcuts(
                &scene.modules,
                scene.document.state.as_ref(),
                None,
                &scene.layout,
            );
            let picks = tools::pick_modes(&scene.modules, scene.document.state.as_ref(), None);
            for module in &modules {
                let applies = module.applies_to(kind);
                let id = &module.id;
                // A module that declares nothing to draw has no section anywhere: the RAW
                // development's controls are Basic's variants.
                assert_eq!(
                    sections.contains(&id.as_str()),
                    applies
                        && tools::draws_section(
                            module,
                            scene.settings.flags.as_ref(),
                            &scene.layout
                        )
                        && settings::module_offered(scene.settings.flags.as_ref(), module)
                        && !tools::shows_only_stored(module),
                    "{id} has a section on a {label} photo exactly when it applies, declares \
                     controls, has something to show and its experiment flags are on"
                );
                assert!(
                    applies || !listed.contains(id),
                    "{id} offers no palette entry on a {label} photo"
                );
                assert!(
                    applies || !workspace.canvas.modes.iter().any(|mode| &mode.id == id),
                    "{id} is in the mode strip only where it applies"
                );
                let letter = module
                    .canvas
                    .as_ref()
                    .and_then(|canvas| canvas.shortcut())
                    .and_then(|shortcut| shortcut.chars().next());
                if let Some(letter) = letter.filter(|_| module.is_available()) {
                    assert_eq!(
                        shortcuts.iter().any(|(bound, _)| *bound == letter),
                        applies,
                        "{id}'s shortcut on a {label} photo"
                    );
                }
                // The gate: a module's pick mode takes clicks only on a photo it applies to, and
                // only while a resolved picker names it.
                if tools::canvas_pick(&scene.modules, id).is_some() {
                    assert!(!picks.contains(&id.as_str()) || applies);
                    scene.session.workspace.mode = id.clone();
                    assert_eq!(
                        scene.derive().canvas.picking,
                        picks.contains(&id.as_str()),
                        "{id}'s pick on a {label} photo"
                    );
                    scene.session.workspace.mode = POINTER_MODE.into();
                }
            }
            offered.push(listed);
        }
        // A kind-specific module is offered on its own kind, and every other module offers the
        // same entries on both.
        for module in modules.iter().filter(|module| !every_kind(module)) {
            for (kind, listed) in SourceTag::ALL.into_iter().zip(&offered) {
                assert_eq!(
                    listed.contains(&module.id),
                    module.applies_to(kind),
                    "{} in the palette on a {} photo",
                    module.id,
                    kind.label()
                );
            }
        }
        let shared = |listed: &HashSet<String>| -> HashSet<String> {
            listed
                .iter()
                .filter(|id| tools::module_of(&modules, id).is_none_or(&every_kind))
                .cloned()
                .collect()
        };
        assert_eq!(shared(&offered[0]), shared(&offered[1]));
    }

    /// A derived photograph (an HDR merge's result) is offered exactly what a JPEG is — the same
    /// sections with the same controls, Basic's white balance the relative one, the same palette
    /// entries, modes and shortcuts — and nothing of a RAW's: no development and no look.
    #[test]
    fn derived_source_photographs_are_offered_what_a_jpeg_is() {
        let modules = descriptors();
        let derived: luxforge_core::SourceKind = serde_json::from_value(json!({
            "kind": "derived",
            "interpretation": {
                "source_id": format!("source-{}", "b".repeat(64)),
                "width": 6048,
                "height": 4024,
                "colour": "linear-srgb-d65",
            }
        }))
        .unwrap();
        let offered = |source: Option<luxforge_core::SourceKind>| {
            let mut scene = Scene::new(modules.clone()).opened(Vec::new());
            scene.developer = true;
            scene.palette.open = true;
            if let Some(source) = source {
                scene
                    .document
                    .state
                    .as_mut()
                    .expect("an asset")
                    .asset
                    .source = source;
            }
            let workspace = scene.derive();
            let sections: Vec<(String, Vec<String>)> = workspace
                .tools
                .all()
                .map(|section| {
                    (
                        section.module_id.clone(),
                        crate::state::control_tree::walk(&section.controls)
                            .map(|control| format!("{control:?}"))
                            .collect(),
                    )
                })
                .collect();
            let palette: Vec<String> = workspace
                .palette
                .entries
                .iter()
                .map(|entry| format!("{:?}", entry.action))
                .collect();
            let modes: Vec<String> = workspace
                .canvas
                .modes
                .iter()
                .map(|mode| mode.id.clone())
                .collect();
            let shortcuts = format!(
                "{:?}",
                tools::mode_shortcuts(
                    &scene.modules,
                    scene.document.state.as_ref(),
                    None,
                    &scene.layout
                )
            );
            (sections, palette, modes, shortcuts)
        };
        let jpeg = offered(None);
        let on_derived = offered(Some(derived));
        assert_eq!(
            on_derived, jpeg,
            "a derived photo is offered a JPEG's tools"
        );
        let ids: Vec<&str> = on_derived.0.iter().map(|(id, _)| id.as_str()).collect();
        assert!(ids.contains(&"luxforge.basic"), "{ids:?}");
        let raw = offered(Some(crate::state::testing::raw_source()));
        assert_ne!(raw.0, on_derived.0, "a RAW is offered its own");
        for module in &modules {
            if !module.applies_to(luxforge_core::SourceTag::Jpeg) {
                assert!(
                    !module.applies_to(luxforge_core::SourceTag::Derived)
                        && !ids.contains(&module.id.as_str()),
                    "{} applies to RAW photos only",
                    module.id
                );
            }
        }
    }

    /// One `mask.list` row for the displayed entry, with nothing bound to it yet.
    fn reported(
        id: &MaskId,
        index: usize,
        name: &str,
    ) -> luxforge_core::mask::commands::MaskReport {
        luxforge_core::mask::commands::MaskReport {
            id: id.clone(),
            index,
            name: name.into(),
            amount: 100.0,
            invert: false,
            components: Vec::new(),
            layers: Vec::new(),
        }
    }

    /// A photograph open with `masks` listed for its displayed entry.
    fn masked_scene(masks: &[(&MaskId, &str)]) -> Scene {
        let mut scene = Scene::new(descriptors()).opened(Vec::new());
        scene.document.masks = Some(MaskListing {
            entry_id: scene
                .document
                .display_entry
                .clone()
                .expect("a displayed entry"),
            masks: masks
                .iter()
                .enumerate()
                .map(|(index, (id, name))| reported(id, index, name))
                .collect(),
        });
        scene
    }

    /// Lens correction draws the lens groups Detail declares, after its own controls. Detail keeps
    /// Sharpening and Noise reduction, and its band resets those alone. Inside a mask, where Lens
    /// correction has no section to edit through, Detail draws them all.
    #[test]
    fn lens_correction_draws_details_lens_groups_except_inside_a_mask() {
        let labels = |workspace: &Workspace, id: &str| -> Vec<String> {
            section(workspace, id)
                .controls
                .iter()
                .filter_map(|control| match control {
                    ControlModel::Group(group) if group.module == "luxforge.detail" => {
                        Some(group.label.clone())
                    }
                    _ => None,
                })
                .collect()
        };
        let face = MaskId::new();
        let mut scene = masked_scene(&[(&face, "Face")]).all_expanded();
        let workspace = scene.derive();
        assert_eq!(
            labels(&workspace, "luxforge.lens"),
            ["Colour fringes", "Lens vignetting", "Defringe"]
        );
        assert_eq!(
            labels(&workspace, "luxforge.detail"),
            ["Sharpening", "Noise reduction"]
        );
        assert_eq!(
            section(&workspace, "luxforge.lens")
                .reset
                .as_ref()
                .map(|reset| reset.action.as_str()),
            Some("reset-lens-correction")
        );
        let band = section(&workspace, "luxforge.detail")
            .reset
            .clone()
            .expect("Detail's band resets");
        assert_eq!(band.action, "set-detail");
        assert_eq!(band.preset.len(), 8);
        assert!(!band.preset.contains_key("purple-fringe"));

        scene.mask_panel.selected_mask = Some(face);
        scene.session.workspace.mode = luxforge_core::MASK_MODE.into();
        let masked = scene.derive();
        let inside = labels(&masked, "luxforge.detail");
        assert_eq!(inside[..2], ["Sharpening", "Noise reduction"]);
        assert!(inside.contains(&"Defringe".to_owned()), "{inside:?}");
    }

    /// The open mask's name is the scope chip on every maskable module's band while Mask mode has a
    /// mask open, and on no band otherwise: outside Mask mode, and in Mask mode with no mask open,
    /// the bands carry none. Only a module with a maskable effect ever carries one.
    #[test]
    fn the_scope_chip_names_the_open_mask_on_maskable_bands_in_mask_mode_only() {
        let face = MaskId::new();
        let mut scene = masked_scene(&[(&face, "Face")]);
        scene.mask_panel.selected_mask = Some(face.clone());
        let workspace = scene.derive();
        assert!(
            workspace.tools.all().all(|section| section.scope.is_none()),
            "outside Mask mode the sections are global"
        );
        assert_eq!(workspace.scopes(), json!({}));

        scene.session.workspace.mode = luxforge_core::MASK_MODE.into();
        let workspace = scene.derive();
        let maskable = |id: &str| {
            scene
                .modules
                .iter()
                .find(|module| module.id == id)
                .is_some_and(|module| module.effects.iter().any(|effect| effect.maskable))
        };
        assert!(
            workspace.tools.all().next().is_some(),
            "maskable bands are shown"
        );
        for section in workspace.tools.all() {
            assert!(maskable(&section.module_id), "{}", section.module_id);
            assert_eq!(
                section.scope.as_deref(),
                Some("Face"),
                "{}",
                section.module_id
            );
        }
        assert_eq!(workspace.scopes()["luxforge.basic"], json!("Face"));

        // A rename reaches the bands.
        scene.document.masks.as_mut().expect("a listing").masks[0].name = "Portrait".into();
        let workspace = scene.derive();
        assert_eq!(
            section(&workspace, "luxforge.basic").scope.as_deref(),
            Some("Portrait")
        );

        // No mask open: nothing is bound, so nothing is scoped.
        scene.mask_panel.selected_mask = None;
        let workspace = scene.derive();
        assert!(workspace.tools.all().all(|section| section.scope.is_none()));
    }

    /// Each mask row carries the thumbnail delivered for its own mask, by identity, and the panel's
    /// evidence records whether one is drawn and a digest of it; a mask with none reads `null`.
    #[test]
    fn a_mask_row_carries_its_own_thumbnail_and_the_summary_records_it() {
        let (sky, face) = (MaskId::new(), MaskId::new());
        let mut scene = masked_scene(&[(&sky, "Sky"), (&face, "Face")]);
        let mut cells = vec![0u8; 28 * 19];
        cells[..28 * 19 / 2].fill(255);
        let thumbnail = masks::Thumbnail {
            cells: cells.into(),
            width: 28,
            height: 19,
        };
        scene.mask_panel.thumbnails = masks::MaskThumbnails {
            masks: vec![(sky.clone(), Some(thumbnail.clone())), (face.clone(), None)],
        };
        let workspace = scene.derive();
        let rows = &workspace.masks.masks;
        assert_eq!(rows[0].thumbnail.as_ref(), Some(&thumbnail));
        assert!(std::sync::Arc::ptr_eq(
            &rows[0].thumbnail.as_ref().expect("the sky's").cells,
            &thumbnail.cells
        ));
        assert_eq!(rows[1].thumbnail, None);
        let summary = workspace.masks.summary();
        assert_eq!(summary["masks"][0]["thumbnail"]["cells"], json!([28, 19]));
        assert_eq!(summary["masks"][0]["thumbnail"]["mean"], json!(0.5));
        assert_eq!(summary["masks"][1]["thumbnail"], Value::Null);
        // A copy of the same bytes is another thumbnail: rows compare by identity, never by cells.
        let copy = masks::Thumbnail {
            cells: thumbnail.cells.to_vec().into(),
            ..thumbnail.clone()
        };
        assert_ne!(copy, thumbnail);
    }
    #[test]
    fn auto_tone_header_explains_every_disabled_state_and_pending_work() {
        fn action(scene: &Scene) -> tools::ActionControl {
            let workspace = scene.derive();
            control_tree::walk(&section(&workspace, "luxforge.basic").controls)
                .find_map(|control| match control {
                    ControlModel::Action(action) if action.action == "auto-tone" => {
                        Some(action.clone())
                    }
                    _ => None,
                })
                .expect("Auto is declared in Basic's Tone group")
        }
        let mut scene = Scene::new(descriptors());
        assert_eq!(action(&scene).reason.as_deref(), Some(NO_PHOTOGRAPH));
        scene = scene.opened(vec![]);
        assert!(action(&scene).runnable);
        assert_eq!(action(&scene).style, tools::ActionControlStyle::GroupHeader);
        scene.busy = true;
        scene.control_ui.analysis_pending = Some("auto-tone".into());
        assert_eq!(action(&scene).label, "Auto…");
        assert_eq!(action(&scene).reason.as_deref(), Some(IN_FLIGHT));
        scene.busy = false;
        scene.control_ui.analysis_pending = None;
        scene.slider_draft = Some(("set-basic".into(), "exposure".into(), false));
        assert!(action(&scene).reason.unwrap().contains("slider draft"));
        scene.slider_draft = None;
        testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            HistorySelection::Entry(EntryId::new()),
        );
        assert_eq!(action(&scene).reason.as_deref(), Some(NOT_CURRENT));
        testing::show(
            &mut scene.session,
            scene.document.state.as_ref(),
            HistorySelection::Current,
        );
        let mut comparing = scene.inputs();
        comparing.compare_held = true;
        assert_eq!(
            tools::analysis_refusal(&comparing).as_deref(),
            Some(NOT_CURRENT)
        );
    }

    /// Bound to a mask, Basic edits that mask's layer, and Auto sets the global one: the section
    /// and the palette leave it out, as Lightroom's mask panels do, and its chord, which still
    /// reaches the action, is refused with the reason. The global section keeps it.
    #[test]
    fn a_mask_bound_basic_section_offers_no_auto() {
        fn offers_auto(scene: &Scene) -> bool {
            let workspace = scene.derive();
            control_tree::walk(&section(&workspace, "luxforge.basic").controls).any(
                |control| matches!(control, ControlModel::Action(action) if action.action == "auto-tone"),
            )
        }
        fn palette_offers_auto(scene: &Scene, target: Option<&MaskId>) -> bool {
            tools::palette_entries(
                &scene.modules,
                false,
                scene.document.state.as_ref(),
                target,
                &scene.layout,
            )
                .iter()
                .any(|(_, _, action)| {
                    matches!(action, palette::PaletteAction::Run { action, .. } if action == "auto-tone")
                })
        }
        let mask = MaskId::new();
        let mut scene = masked_scene(&[(&mask, "Sky")]);
        assert!(offers_auto(&scene));
        assert!(palette_offers_auto(&scene, None));
        assert_eq!(tools::analysis_refusal(&scene.inputs()), None);

        scene.session.workspace.mode = luxforge_core::MASK_MODE.into();
        scene.mask_panel.selected_mask = Some(mask.clone());
        let workspace = scene.derive();
        let basic = section(&workspace, "luxforge.basic");
        assert_eq!(basic.scope.as_deref(), Some("Sky"), "Basic edits the mask");
        assert!(
            control_tree::walk(&basic.controls).any(
                |control| matches!(control, ControlModel::Slider(slider) if slider.parameter == "exposure")
            ),
            "the mask's Basic sliders stay"
        );
        assert!(!offers_auto(&scene));
        assert!(!palette_offers_auto(&scene, Some(&mask)));
        assert!(
            tools::analysis_refusal(&scene.inputs())
                .expect("the chord is refused")
                .contains("global Basic")
        );
    }

    /// A layout as `module.layout.read` answers it: these orders, and `disabled` off.
    fn layout_view(
        adjustments: &[&str],
        tools: &[&str],
        disabled: &[&str],
    ) -> luxforge_core::module_layout::LayoutView {
        use luxforge_core::{Toolset, module_layout::ToolsetOrder};
        let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        luxforge_core::module_layout::LayoutView {
            toolsets: vec![
                ToolsetOrder {
                    toolset: Toolset::Adjustments,
                    order: ids(adjustments),
                    default: ids(adjustments),
                },
                ToolsetOrder {
                    toolset: Toolset::Tools,
                    order: ids(tools),
                    default: ids(tools),
                },
            ],
            disabled: ids(disabled),
            unrecognized: Vec::new(),
        }
    }

    /// A Vignette layer of `amount`.
    fn vignette_layer(amount: f64) -> luxforge_core::Layer {
        luxforge_core::Layer::new(
            luxforge_core::VIGNETTE_EFFECT,
            serde_json::json!({ "amount": amount }),
        )
    }

    /// The person's order of the panel's sections, with every built-in section in it.
    fn panel_order(scene: &Scene, first: &[&'static str]) -> Vec<String> {
        let mut order: Vec<String> = first.iter().map(|id| (*id).to_owned()).collect();
        for module in &scene.modules {
            if scene
                .layout
                .placed(module, luxforge_core::Toolset::Adjustments)
                && !order.contains(&module.id)
            {
                order.push(module.id.clone());
            }
        }
        order
    }

    #[test]
    fn module_layout_sections_follow_the_persons_order_and_an_off_module_draws_none() {
        let mut scene = Scene::new(descriptors()).with_manager();
        let order = panel_order(&scene, &["luxforge.vignette", "luxforge.basic"]);
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        scene.layout.adopt_view(
            layout_view(&order, &[], &["luxforge.perspective"]),
            &scene.modules,
        );
        scene.palette.open = true;
        let workspace = scene.derive();
        let drawn: Vec<&str> = workspace
            .tools
            .sections
            .iter()
            .map(|section| section.module_id.as_str())
            .collect();
        assert_eq!(drawn[..2], ["luxforge.vignette", "luxforge.basic"]);
        assert!(!drawn.contains(&"luxforge.perspective"), "{drawn:?}");
        // Drawn sections keep the person's relative order.
        let positions: Vec<usize> = drawn
            .iter()
            .map(|id| order.iter().position(|placed| placed == id).unwrap())
            .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{drawn:?}"
        );
        assert_eq!(
            workspace.tools.off_footer.as_deref(),
            Some("1 module off: Perspective")
        );
        // The palette offers Enable for the module that is off and Turn off for each other one
        // that is not locked, and none of the off module's own entries.
        let labels: Vec<&str> = workspace
            .palette
            .entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert!(labels.contains(&"Enable Perspective"), "{labels:?}");
        assert!(labels.contains(&"Turn off Vignette"), "{labels:?}");
        assert!(labels.contains(&"Customize panel\u{2026}"), "{labels:?}");
        assert!(!labels.contains(&"Turn off Basic"), "Basic is locked");
        assert!(
            !labels.contains(&"Turn off Grain"),
            "Grain's experiment is off"
        );
        assert!(
            labels
                .iter()
                .all(|label| !label.starts_with("Perspective \u{b7}")),
            "{labels:?}"
        );
    }

    /// With `modules.manager` off the stored layout still orders the panel and turns modules off,
    /// and the footer still names them, but nothing offers a layout gesture: no Customize…, no
    /// palette entry, no strip ⋯ menu and no menu on an ordinary band. On, each is offered.
    #[test]
    fn module_layout_the_manager_flag_gates_every_gesture_and_never_the_layout() {
        let mut scene = Scene::new(descriptors()).opened(Vec::new());
        let order = panel_order(&scene, &["luxforge.vignette", "luxforge.basic"]);
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        scene.layout.adopt_view(
            layout_view(&order, &[], &["luxforge.perspective"]),
            &scene.modules,
        );
        scene.palette.open = true;
        let gestures = |workspace: &Workspace| -> Vec<String> {
            workspace
                .palette
                .entries
                .iter()
                .map(|entry| entry.label.clone())
                .filter(|label| {
                    label.starts_with("Customize")
                        || label.starts_with("Turn off")
                        || label.starts_with("Enable")
                        || label == "Settings \u{b7} Modules"
                })
                .collect()
        };
        let menus = |scene: &mut Scene| {
            scene.view_state.menu = Some(MenuTarget::Band("luxforge.vignette".into()));
            let band = section(&scene.derive(), "luxforge.vignette").menu.clone();
            scene.view_state.menu = Some(MenuTarget::Strip);
            let strip = scene.derive().canvas.strip_menu;
            scene.view_state.menu = None;
            (band, strip)
        };

        let off = scene.derive();
        let drawn: Vec<&str> = off
            .tools
            .sections
            .iter()
            .map(|section| section.module_id.as_str())
            .collect();
        assert_eq!(drawn[..2], ["luxforge.vignette", "luxforge.basic"]);
        assert!(!drawn.contains(&"luxforge.perspective"));
        assert_eq!(
            off.tools.off_footer.as_deref(),
            Some("1 module off: Perspective")
        );
        assert!(!off.tools.customize);
        assert_eq!(gestures(&off), Vec::<String>::new());
        let (band, strip) = menus(&mut scene);
        assert_eq!(band, None, "an ordinary band has no menu");
        assert!(!strip.available && !strip.open);

        let mut scene = scene.with_manager();
        let on = scene.derive();
        assert!(on.tools.customize);
        let offered = gestures(&on);
        assert!(
            offered.contains(&"Settings \u{b7} Modules".to_owned())
                && offered.contains(&"Customize panel\u{2026}".to_owned()),
            "{offered:?}"
        );
        let (band, strip) = menus(&mut scene);
        let band = band.expect("Vignette's menu");
        assert!(band.manager && band.turn_off.is_some() && !band.moves.is_empty());
        assert!(strip.available && strip.open);
    }

    /// AI noise reduction is Detail's, so turning Detail off turns it off too, and the photo it
    /// cleaned keeps Detail's band.
    #[test]
    fn module_layout_detail_off_keeps_a_band_for_ai_noise_reduction() {
        let row = luxforge_core::Layer::new(
            luxforge_core::DENOISE_EFFECT,
            serde_json::json!({
                "quality": "fast", "amount": 80, "fast": format!("artifact-{}", "a".repeat(64)),
            }),
        );
        let mut scene = Scene::new(descriptors()).opened(vec![row]);
        let order = panel_order(&scene, &[]);
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        assert!(!order.contains(&"luxforge.denoise"));
        scene.layout.adopt_view(
            layout_view(&order, &[], &["luxforge.detail"]),
            &scene.modules,
        );
        let workspace = scene.derive();
        assert_eq!(
            section(&workspace, "luxforge.detail").kept,
            Some(vec![("AI noise reduction".into(), "80, fast".into())])
        );
        assert_eq!(workspace.tools.off_footer, None);
    }

    #[test]
    fn module_layout_an_off_module_with_an_edit_draws_its_kept_band() {
        let mut scene = Scene::new(descriptors()).opened(vec![vignette_layer(-35.0)]);
        let order = panel_order(&scene, &[]);
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        scene.layout.adopt_view(
            layout_view(&order, &[], &["luxforge.vignette", "luxforge.perspective"]),
            &scene.modules,
        );
        let workspace = scene.derive();
        let vignette = section(&workspace, "luxforge.vignette");
        let values = vignette.kept.as_ref().expect("the kept band");
        assert!(
            values
                .iter()
                .any(|(label, value)| label == "Amount" && value.starts_with("-35")),
            "{values:?}"
        );
        assert_eq!(
            vignette.hint.as_deref(),
            Some(crate::state::module_layout::KEPT_HINT)
        );
        assert!(vignette.active && !vignette.expanded && vignette.unavailable.is_none());
        assert!(vignette.controls.is_empty() && vignette.reset.is_none());
        // The footer names only the module that draws nothing.
        assert_eq!(
            workspace.tools.off_footer.as_deref(),
            Some("1 module off: Perspective")
        );
        // At its place in the order, between the sections around it.
        let drawn: Vec<&str> = workspace
            .tools
            .sections
            .iter()
            .map(|section| section.module_id.as_str())
            .collect();
        let at = |id: &str| order.iter().position(|placed| *placed == id).unwrap();
        let positions: Vec<usize> = drawn.iter().map(|id| at(id)).collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{drawn:?}"
        );
        // Expanded, it still offers no controls, and the palette reveals none of it.
        scene.expanded.insert("luxforge.vignette".into(), true);
        scene.palette.open = true;
        let expanded = scene.derive();
        let vignette = section(&expanded, "luxforge.vignette");
        assert!(vignette.expanded && vignette.controls.is_empty());
        assert!(
            expanded.palette.entries.iter().all(|entry| !matches!(
                &entry.action,
                palette::PaletteAction::Reveal(target) if target.module_id == "luxforge.vignette"
            )),
            "a kept band has nothing to reveal"
        );
        // Its menu offers Enable, not Turn off.
        scene.view_state.menu = Some(MenuTarget::Band("luxforge.vignette".into()));
        let menu = scene.derive();
        let menu = section(&menu, "luxforge.vignette")
            .menu
            .clone()
            .expect("the band's open menu");
        assert_eq!(menu.enable.as_deref(), Some("Enable Vignette"));
        assert_eq!(menu.turn_off, None);
    }

    #[test]
    fn module_layout_a_neutral_layer_of_an_off_module_brings_no_band_back() {
        let mut scene = Scene::new(descriptors()).opened(vec![vignette_layer(0.0)]);
        let order = panel_order(&scene, &[]);
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        scene.layout.adopt_view(
            layout_view(&order, &[], &["luxforge.vignette"]),
            &scene.modules,
        );
        let workspace = scene.derive();
        assert!(
            workspace
                .tools
                .all()
                .all(|section| section.module_id != "luxforge.vignette")
        );
        assert_eq!(
            workspace.tools.off_footer.as_deref(),
            Some("1 module off: Vignette")
        );
    }

    #[test]
    fn module_layout_the_strip_follows_the_persons_order_and_drops_an_off_tool() {
        let mut scene = Scene::new(descriptors()).opened(Vec::new()).with_manager();
        let strip = |workspace: &Workspace| -> Vec<String> {
            workspace
                .canvas
                .modes
                .iter()
                .map(|mode| mode.id.clone())
                .collect()
        };
        let default = strip(&scene.derive());
        assert_eq!(
            default,
            [
                luxforge_core::POINTER_MODE,
                luxforge_core::MASK_MODE,
                "luxforge.corrections",
                "luxforge.crop"
            ]
        );
        scene.layout.adopt_view(
            layout_view(&[], &["luxforge.crop", "luxforge.corrections"], &[]),
            &scene.modules,
        );
        assert_eq!(
            strip(&scene.derive())[2..],
            ["luxforge.crop", "luxforge.corrections"]
        );
        scene.layout.adopt_view(
            layout_view(
                &[],
                &["luxforge.crop", "luxforge.corrections"],
                &["luxforge.corrections"],
            ),
            &scene.modules,
        );
        scene.view_state.menu = Some(MenuTarget::Strip);
        let workspace = scene.derive();
        assert_eq!(strip(&workspace)[2..], ["luxforge.crop"]);
        assert!(workspace.canvas.strip_menu.open);
        assert!(
            workspace
                .canvas
                .strip_menu
                .tools
                .iter()
                .any(|tool| tool.module_id.as_deref() == Some("luxforge.corrections") && !tool.on)
        );
    }

    /// A one-field external module's manifest, as a `.lfmodule` package carries it.
    const GLOW_MANIFEST: &str = r#"
api = "0.1"
id = "org.example.glow"
name = "glow"
title = "Glow"
hint = "Glow the picture"
version = "1.0.0"
authors = ["Example"]
license = "MIT"
repository = "https://example.org/glow"
toolset = "adjustments"

[effect]
stage = "color"
format = 1

[[fields]]
name = "amount"
kind = "number"
min = -100
max = 100
default = 0
label = "Amount"

[[groups]]
label = "Glow"
fields = ["amount"]
"#;

    /// The listing `module.list` gives `modules`, `external` among them from the community.
    fn listing(
        modules: &[ModuleDescriptor],
        external: &str,
    ) -> Vec<luxforge_core::module_layout::ListedModule> {
        use luxforge_core::module_layout::{ListedModule, ModuleOrigin, placements};
        modules
            .iter()
            .map(|module| ListedModule {
                descriptor: module.clone(),
                origin: if module.id == external {
                    ModuleOrigin::Community
                } else {
                    ModuleOrigin::BuiltIn
                },
                placements: placements(module),
                enabled: true,
            })
            .collect()
    }

    /// An installed external module's section is drawn from its descriptor as a built-in's is,
    /// with no desktop change: its group and its slider, under the Community badge. A built-in's
    /// band carries none.
    #[test]
    fn external_module_section_draws_from_its_descriptor_with_the_community_badge() {
        let manifest =
            luxforge_core::module_package::ModuleManifest::parse(GLOW_MANIFEST).expect("parses");
        let mut modules = descriptors();
        modules.push(manifest.descriptor().clone());
        let mut scene = Scene::new(modules).opened(Vec::new());
        let listed = listing(&scene.modules, "org.example.glow");
        scene.layout.adopt_listing(&listed, &scene.modules);
        scene.expanded.insert("org.example.glow".into(), true);
        let workspace = scene.derive();
        let glow = section(&workspace, "org.example.glow");
        assert_eq!(glow.title, "Glow");
        assert_eq!(glow.badge.as_deref(), Some("Community"));
        assert!(glow.unavailable.is_none() && glow.enabled);
        let sliders: Vec<&str> = control_tree::walk(&glow.controls)
            .filter_map(|control| match control {
                ControlModel::Slider(slider) => Some(slider.label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(sliders, ["Amount"]);
        assert_eq!(section(&workspace, "luxforge.basic").badge, None);
    }

    /// A photo keeping a layer of a module nothing provides draws a red *Not installed* band named
    /// by the module's identity, which never expands; a module this launch read and did not load
    /// reads *Didn't load* with the loader's reason under its own title. The stale-preview notice
    /// says the photo keeps its edit and offers Install module….
    #[test]
    fn external_module_not_installed_and_didnt_load_bands_and_their_notice() {
        let layer = luxforge_core::Layer::new("org.example.glow.adjust", json!({ "amount": 30 }));
        let mut scene = Scene::new(descriptors()).opened(vec![layer]).with_manager();
        scene.expanded.insert("org.example.glow".into(), true);
        let workspace = scene.derive();
        let band = section(&workspace, "org.example.glow");
        assert_eq!(band.title, "org.example.glow");
        assert_eq!(
            band.unavailable.as_deref(),
            Some(external_modules::NOT_INSTALLED)
        );
        assert!(band.controls.is_empty() && !band.shows_controls());
        assert!(band.active, "the layer it keeps is an edit");

        scene.render_error = Some(luxforge_core::Error::unavailable_effect(
            "org.example.glow.adjust",
            &["l1"],
        ));
        let notice = &scene.derive().canvas.notices[0];
        assert_eq!(notice.title, "Preview is out of date");
        assert!(
            notice
                .body
                .starts_with("org.example.glow is not installed. This photo keeps its edit"),
            "{}",
            notice.body
        );
        assert_eq!(
            notice.actions,
            vec![(
                "Install module\u{2026}".to_owned(),
                canvas::NoticeAction::InstallModule
            )]
        );
        // With the module manager off the notice still names the module, with no Install.
        let flags = scene.settings.flags.take();
        assert!(scene.derive().canvas.notices[0].actions.is_empty());
        scene.settings.flags = flags;

        let packages = external_modules::PackageList::parse(json!({
            "modules": [{
                "module": "org.example.glow", "origin": "community", "state": "failed",
                "reason": "its component imports log",
                "installed": {"title": "Glow", "version": "1.0.0"}, "running": null,
                "program": {"state": "none"},
            }],
            "pending_relaunch": false,
            "store": {"state": "ready"},
        }))
        .unwrap();
        scene.layout.adopt_packages(&packages);
        let workspace = scene.derive();
        let band = section(&workspace, "org.example.glow");
        assert_eq!(band.title, "Glow");
        assert_eq!(
            band.unavailable.as_deref(),
            Some("Didn't load: its component imports log")
        );
        let body = &workspace.canvas.notices[0].body;
        assert!(
            body.starts_with("Glow didn't load: its component imports log. This photo keeps"),
            "{body}"
        );
    }

    /// An external module registered unavailable draws its own band, quoting the loader.
    #[test]
    fn external_module_registered_unavailable_quotes_the_loader() {
        let manifest =
            luxforge_core::module_package::ModuleManifest::parse(GLOW_MANIFEST).expect("parses");
        let mut glow = manifest.descriptor().clone();
        glow.availability = Availability::Unavailable {
            reason: "built for module interface 0.2".into(),
        };
        let mut modules = descriptors();
        modules.push(glow);
        let mut scene = Scene::new(modules).opened(Vec::new());
        let listed = listing(&scene.modules, "org.example.glow");
        scene.layout.adopt_listing(&listed, &scene.modules);
        let workspace = scene.derive();
        let band = section(&workspace, "org.example.glow");
        assert_eq!(
            band.unavailable.as_deref(),
            Some("Didn't load: built for module interface 0.2")
        );
        assert_eq!(band.badge.as_deref(), Some("Community"));
        let bands = workspace
            .tools
            .all()
            .filter(|section| section.module_id == "org.example.glow")
            .count();
        assert_eq!(bands, 1, "a registered module draws one band");
    }
}

#[cfg(test)]
mod covered_tests {
    use super::*;

    /// The palette, the Settings sheet and a menu cover the canvas, so a brush under them draws no
    /// cursor of its own; nothing open leaves the canvas uncovered.
    #[test]
    fn an_open_palette_sheet_or_menu_covers_the_canvas() {
        let base = Workspace::default();
        assert!(!base.covers_canvas());
        let mut palette = base.clone();
        palette.palette.open = true;
        assert!(palette.covers_canvas());
        let mut settings = base.clone();
        settings.settings.open = Some(settings::SettingsTab::General);
        assert!(settings.covers_canvas());
        let mut menu = base.clone();
        menu.tools.menu = Some(MenuTarget::Export);
        assert!(menu.covers_canvas());
    }
}
