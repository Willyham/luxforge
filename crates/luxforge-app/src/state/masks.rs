//! The Masks panel model: the mask list, the open mask's component list, and the host controls the
//! two are edited through.
//!
//! Nothing is invented here. Every value comes from `mask.list`, every control is one the host
//! declares in [`luxforge_core::mask::commands::controls`], and every button that would be refused
//! by the command family carries that family's own reason instead of being offered — the design's
//! rule that the panel surfaces a refusal rather than presenting a button the host will reject. The
//! reasons are not re-derived here: each is the refusal [`luxforge_core::mask::rules`] returns for
//! the facts the listing reports, which is the same function the command refuses through, so the
//! limits, the leading-add rule and their wording live in the host alone.
//!
//! The adjustments that apply *through* a mask are not modelled here at all: they are the delivered
//! generated sections of the maskable modules, derived by [`super::tools`] with this panel's
//! selected mask as their target.
use crate::{
    mask_draft::MaskDraft,
    range_pick::RangePicker,
    state::{
        Inputs,
        corrections::size_text,
        number::NumberSpec,
        tools::{ControlModel, ControlOwner, control_model},
    },
};
use luxforge_core::{
    ComponentId, ComponentMode, Control, MaskId, MaskOverlayColour, MaskOverlayMode,
    mask::{
        commands::{self, ComponentReport, MaskReport, ModelStale},
        rules,
    },
};

/// One mask's row in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MaskRow {
    pub(crate) id: MaskId,
    /// Position in `recipe.masks`, which is the order overlapping masks apply in.
    pub(crate) index: usize,
    pub(crate) name: String,
    /// The amount readout, already formatted with its unit.
    pub(crate) amount: String,
    /// This mask changes the picture: at least one layer is bound to it and its amount is not zero.
    /// It is the panel's non-neutral dot, derived rather than stored, exactly as a module section's
    /// own dot is.
    pub(crate) non_neutral: bool,
    pub(crate) inverted: bool,
    /// The eye: per-client view state that chooses whether the overlay draws this mask. It commits
    /// nothing and changes no render — a mask always applies to the picture whether or not its
    /// overlay is drawn, because hiding an edit and hiding its indicator are different things.
    pub(crate) visible: bool,
    pub(crate) selected: bool,
    /// The layers bound to this mask, by the title their provider gives them.
    pub(crate) layers: Vec<String>,
    /// A component of a kind this build cannot evaluate is retained and reported; the row says so
    /// rather than drawing the mask as if it were complete.
    pub(crate) unavailable: Option<String>,
    /// Why the overlay of this mask cannot be drawn, in the host's words: shown as a muted note
    /// under the open mask's row, and never on a mask that is not open.
    pub(crate) coverage_note: Option<String>,
    /// Why this mask cannot move up or down the list, when it cannot: it is already at that end, or
    /// the panel is waiting for a request.
    pub(crate) up_reason: Option<String>,
    pub(crate) down_reason: Option<String>,
    /// The mask's coverage over the whole photograph, reduced to the row's thumbnail cells, or
    /// `None` while there is none to draw: not yet delivered, a mask with nothing to describe, or
    /// a mask that reads pixels with no operation whose input it can read. The widget draws its
    /// placeholder then.
    pub(crate) thumbnail: Option<Thumbnail>,
    /// The name as it is being typed while this row is renamed in place.
    pub(crate) renaming: Option<String>,
    /// This row's menu is open.
    pub(crate) menu_open: bool,
    /// Why Duplicate is refused, when the recipe holds as many masks as it may.
    pub(crate) duplicate_reason: Option<String>,
}

/// The panel's one text field: what it edits and the text typed so far. Per-client view state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MaskTyping {
    pub(crate) target: TypingTarget,
    pub(crate) text: String,
}

/// What the panel's one text field edits.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TypingTarget {
    /// A mask's name, in its row, by the mask's identity.
    RenameMask(String),
    /// A component's name, in its row, by the component's identity.
    RenameComponent(String),
    /// One declared field of the open shape gesture, by its parameter's name.
    DraftField(String),
    /// One declared brush number, by its parameter's name.
    Brush(String),
}

impl TypingTarget {
    /// The target as a captured frame reports it.
    pub(crate) fn summary(&self) -> serde_json::Value {
        match self {
            Self::RenameMask(mask) => serde_json::json!({"rename_mask": mask}),
            Self::RenameComponent(component) => serde_json::json!({"rename_component": component}),
            Self::DraftField(name) => serde_json::json!({"draft_field": name}),
            Self::Brush(name) => serde_json::json!({"brush": name}),
        }
    }
}

/// The row a drag reorder picked up by its handle, by its identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DragItem {
    Mask(String),
    Component(String),
}

/// A reorder by drag in progress: the row picked up and the index of the row under the pointer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MaskDrag {
    pub(crate) item: DragItem,
    pub(crate) over: Option<usize>,
}

/// One mask's coverage thumbnail: `width × height` quantized coverage bytes, row-major, the
/// overlay's own byte meaning ([`luxforge_core::analysis::quantize_coverage`]).
///
/// The cells cover the whole photograph stretched over the whole thumbnail, as the Masks panel
/// board draws it: a 3:2 photograph fills the 28 × 19 box almost exactly, and no cell is spent on a
/// letterbox. Cheap to clone, and compared by identity: a row keeps the same cells until the
/// thumbnail worker delivers new ones, so comparing rows never walks the bytes.
#[derive(Clone, Debug)]
pub(crate) struct Thumbnail {
    pub(crate) cells: std::sync::Arc<[u8]>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl PartialEq for Thumbnail {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.cells, &other.cells)
            && (self.width, self.height) == (other.width, other.height)
    }
}

impl Eq for Thumbnail {}

impl Thumbnail {
    /// The thumbnail's cells across and down: the row's 28 × 19 pt box at one cell per point.
    pub(crate) const CELLS: (u32, u32) = (28, 19);

    /// The mean coverage over every cell, in `[0, 1]`: a digest a captured frame's state records so
    /// the drawn thumbnail can be correlated with the mask it describes.
    pub(crate) fn mean(&self) -> f64 {
        if self.cells.is_empty() {
            return 0.0;
        }
        let sum: u64 = self.cells.iter().map(|cell| u64::from(*cell)).sum();
        sum as f64 / (self.cells.len() as f64 * 255.0)
    }
}

/// Every mask's thumbnail as the thumbnail worker last delivered them, by mask.
#[derive(Clone, Debug, Default)]
pub(crate) struct MaskThumbnails {
    pub(crate) masks: Vec<(MaskId, Option<Thumbnail>)>,
}

impl MaskThumbnails {
    /// The thumbnail delivered for `mask`, when there is one.
    pub(crate) fn get(&self, mask: &MaskId) -> Option<&Thumbnail> {
        self.masks
            .iter()
            .find(|(held, _)| held == mask)
            .and_then(|(_, thumbnail)| thumbnail.as_ref())
    }
}

/// The Masks panel's own state: this desktop's selection, hover, hidden overlays, mode, brush,
/// typing and drag, the thumbnails the worker delivered, and the mask command it sent last. All of
/// it is per-client view state: none of it changes a recipe or is sent on its own.
#[derive(Clone, Debug)]
pub(crate) struct MaskPanel {
    /// An explicit overlay choice during the current tool overrides its automatic initial tint.
    /// Kept across a brush's committed strokes; reset by an explicit tool start.
    pub(crate) overlay_manual: bool,
    /// The mask the panel has open. Per-client selection: it changes no recipe and is never sent.
    pub(crate) selected_mask: Option<MaskId>,
    /// The module pick mode on screen was entered from the panel with a mask open, so the pick
    /// stays bound to that mask and leaving it returns to Mask. Set by the mode change that entered
    /// the pick.
    pub(crate) pick_on_mask: bool,
    /// The component selected inside the open mask.
    pub(crate) selected_component: Option<ComponentId>,
    /// The brush component whose strokes are unfolded into rows. Folded by default, so a stroke
    /// painted adds no row and the brush's own controls stay where they are.
    pub(crate) strokes_open: Option<ComponentId>,
    /// The component row the pointer is over, which the overlay shows on its own while it lasts.
    pub(crate) hovered_component: Option<ComponentId>,
    /// Masks whose overlay the eye has hidden. A hidden mask still applies to the picture, because
    /// hiding an edit and hiding its indicator are different things.
    pub(crate) hidden: std::collections::HashSet<MaskId>,
    /// The mode the next Add-component gesture will use.
    pub(crate) mode: ComponentMode,
    /// The brush the next stroke will be drawn with: never sent on its own. It is copied into a
    /// painted draft when the gesture opens, because the brush a stroke was begun with is the brush
    /// it was drawn with for the whole of its life.
    pub(crate) brush: crate::mask_draft::Brush,
    /// The erase modifier is held down. It is read when a stroke starts and then frozen, so letting
    /// the key go mid-stroke does not turn an erase into an add halfway along the path.
    pub(crate) erase_held: bool,
    /// The panel's one text field while it is open: a row renamed in place, a field of the open
    /// gesture or a brush number being typed. Nothing is sent until Enter.
    pub(crate) typing: Option<MaskTyping>,
    /// The Masks band is collapsed, hiding everything down to the adjustments.
    pub(crate) collapsed: bool,
    /// A reorder by drag in progress: the row picked up by its handle and the row under the
    /// pointer. The release sends one reorder.
    pub(crate) drag: Option<MaskDrag>,
    /// Every mask's thumbnail as the thumbnail worker last delivered them.
    pub(crate) thumbnails: MaskThumbnails,
    /// The method and parameters of the last `mask.*` command this desktop sent. Correlated
    /// evidence: a captured frame and a driven run can both say which request produced the stack on
    /// screen, without reconstructing it from the panel afterwards.
    pub(crate) last_request: Option<(String, serde_json::Value)>,
    /// A `mask.*` command this desktop sent is still in flight, so its answer is the one that
    /// settles a waiting script step. A mask command changes no pixel when the host refuses it, so
    /// without this the refusal arrives with no frame behind it and a driven run waits out its
    /// deadline on a step that has already been answered.
    pub(crate) command_in_flight: bool,
    /// Why the coverage worker could not draw the open mask's overlay, in the host's words, while
    /// it cannot. Mirrors the worker's latest refusal and is cleared when the worker's spec changes
    /// or a grid is adopted, so it describes the overlay on screen and nothing older.
    pub(crate) coverage_refusal: Option<String>,
    /// The `mask.*` command in flight is a typed kind's create or add, so its answer selects the
    /// component it made. Taken when that answer lands.
    pub(crate) typed_create: bool,
    /// The range picker, armed on the selected component: a sub-state of Mask mode that leaves the
    /// mode, the open mask and the sections' target as they are. While it is armed and the overlay
    /// is Off by default rather than by choice, the overlay shows Tint, as a drawn tool's start does.
    pub(crate) picker: Option<RangePicker>,
    /// The last pick the eyedropper sent, on one component, in the command's own terms, so the
    /// row's Copy as JSON gives it after the picker is put down. Only the most recent pick is kept;
    /// it is dropped when its component is no longer listed.
    pub(crate) last_pick: Option<(MaskId, ComponentId, crate::range_pick::PickArea)>,
    /// Masks › Object while it picks: a sub-state of Mask mode, as the range picker is, whose
    /// session is the editor's [`crate::object_pick::ObjectPick`].
    pub(crate) object: Option<MaskObject>,
    /// Object… was chosen before the module's status was read, from New mask (`true`) or Add
    /// component: it is chosen again once the status says whether its setup is installed.
    pub(crate) object_choice: Option<bool>,
    /// The stale reasons Keep accepted, by component: its note stays hidden until they change.
    /// View state; nothing is sent.
    pub(crate) kept: std::collections::HashMap<ComponentId, Vec<ModelStale>>,
}

/// Masks › Object while it picks: which menu chose it, and the mask its picks go into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MaskObject {
    /// Chosen from New mask: the first pick creates a mask, and the later ones add to it.
    pub(crate) create: bool,
    /// The mask the next pick is added to: the open mask for Add component, and the mask the first
    /// pick created for New mask.
    pub(crate) mask: Option<MaskId>,
    /// A create is on its way: the masks listed before it, so the one it made can be told apart.
    pub(crate) creating: Option<Vec<MaskId>>,
}

impl Default for MaskPanel {
    fn default() -> Self {
        Self {
            overlay_manual: false,
            selected_mask: None,
            pick_on_mask: false,
            selected_component: None,
            strokes_open: None,
            hovered_component: None,
            hidden: Default::default(),
            mode: ComponentMode::Add,
            brush: crate::mask_draft::NEUTRAL_BRUSH,
            erase_held: false,
            typing: None,
            collapsed: false,
            drag: None,
            thumbnails: MaskThumbnails::default(),
            last_request: None,
            command_in_flight: false,
            coverage_refusal: None,
            typed_create: false,
            picker: None,
            last_pick: None,
            object: None,
            object_choice: None,
            kept: Default::default(),
        }
    }
}

/// One component's row inside the open mask.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComponentRow {
    pub(crate) id: ComponentId,
    pub(crate) index: usize,
    pub(crate) name: String,
    pub(crate) kind: String,
    /// The kind's own display title, as the host gives it, so the row says what it is rather than
    /// relying on the ordinal in its name.
    pub(crate) kind_title: String,
    /// The declared mode token — `add`, `subtract`, `intersect` — as the host spells it. The view
    /// shows it and names no vocabulary of its own.
    pub(crate) mode: String,
    pub(crate) inverted: bool,
    /// This build can evaluate the kind. A component it cannot is kept, listed and named, and every
    /// edit to it is refused rather than silently dropped.
    pub(crate) available: bool,
    pub(crate) selected: bool,
    /// The pointer is over this row, so the overlay is showing this component alone.
    pub(crate) hovered: bool,
    /// This row's own three-way mode control: the options the host's `mode` parameter declares and
    /// **this** component's mode among them. It is the row's, not the panel's — changing row three's
    /// mode never edits row one, and the mode is a property of a component rather than a decision
    /// frozen when it was created.
    pub(crate) mode_options: Vec<String>,
    pub(crate) mode_selected: usize,
    /// This row's own invert toggle, labelled as the host's control declares it.
    pub(crate) invert_label: String,
    /// The kind's own number fields, shown beneath the row while it is selected, so no gesture is
    /// reachable only by pointer.
    pub(crate) fields: Vec<ControlModel>,
    /// Why this component's mode cannot be changed, when it cannot: the first component of a mask is
    /// always `add`, because nothing precedes it to subtract from.
    pub(crate) mode_reason: Option<String>,
    /// Why Delete is refused, when it is. A mask never exists empty, so its only component is
    /// deleted by deleting the mask; the panel offers that instead.
    pub(crate) delete_reason: Option<String>,
    /// Why this row cannot move up or down, when it cannot: an order that would leave a non-`add`
    /// component leading is refused by the command family.
    pub(crate) up_reason: Option<String>,
    pub(crate) down_reason: Option<String>,
    /// This row is a brush that can be painted on again in this build.
    pub(crate) can_paint_more: bool,
    /// This component's geometry is painted, so the canvas gesture for it is another stroke rather
    /// than a handle drag, and the row says so.
    pub(crate) painted: bool,
    /// The strokes this component holds, in the order they compose, shown while the row is selected
    /// so every stroke is a thing a person can see and remove. Empty for a component that holds
    /// none, which is every component whose geometry is declared as numbers.
    pub(crate) strokes: Vec<StrokeRow>,
    /// The strokes are unfolded into rows.
    pub(crate) strokes_open: bool,
    /// The colours this component has sampled, in the order it holds them, shown while the row is
    /// selected so every swatch is a thing a person can see and remove one at a time. Empty for a
    /// kind that samples nothing.
    pub(crate) samples: Vec<SampleRow>,
    /// The host declares a pick for this component's kind, so the open row offers Pick, which arms
    /// the eyedropper on it.
    pub(crate) can_pick: bool,
    /// What the open row's swatch line says at its end: how many colours a sampling kind holds of
    /// the most it holds (`2 of 5`), or `No colour yet`. None for a kind that samples nothing, and
    /// on a closed row.
    pub(crate) sample_caption: Option<String>,
    /// The eyedropper is armed on this component: its Pick is lit and the pick bar sits under it.
    pub(crate) picking: bool,
    /// What the Pick button reads, and its tooltip: the host's own declared title for the pick.
    pub(crate) pick_label: String,
    pub(crate) pick_title: String,
    /// Why this component cannot be picked into right now.
    pub(crate) pick_reason: Option<String>,
    /// How this component's kind works, in the help sheet behind the help button beside Pick on the
    /// open row: how to pick, and what the kind does **not** tell apart.
    ///
    /// None for a kind with no pick, and on a closed row. The steps are the range picker's own
    /// ([`crate::range_pick::help`]); the notes are read from
    /// [`luxforge_core::mask::component_kind_limits`], the host's own kind table, so a kind
    /// registered later carries its own lines and the shared ones without this being edited. They
    /// are surprising and measured (`docs/design/range-study.md`), and a person who learns them from
    /// a rendered frame instead has already made an edit they did not mean, so they are one press
    /// away on the row being edited, not a paragraph under it.
    pub(crate) help: Option<ComponentHelp>,
    /// How many colours this component's kind holds, for the swatch slots; zero for a kind that
    /// samples none.
    pub(crate) sample_limit: usize,
    /// The name of the kind's glyph, from the host's kind table; the view draws the icon of that
    /// name, or none when the widget library has no such icon.
    pub(crate) icon: Option<&'static str>,
    /// The name as it is being typed while this row is renamed in place.
    pub(crate) renaming: Option<String>,
    /// This row's menu is open.
    pub(crate) menu_open: bool,
    /// The open gesture edits this component, so its fields are the gesture's.
    pub(crate) drafting: bool,
    /// A model selection's row: what picked it, how, when and with what, and whether it is stale.
    pub(crate) model: Option<ModelRow>,
}

/// A `model` component's row (`docs/design/ai-tools-workspace.md`, "Object in the Masks panel"):
/// the class, how and when it was picked and the model's part and version, and when `mask.list`
/// reports it stale, why, with Recompute and Keep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelRow {
    /// `Object`.
    pub(crate) class: String,
    /// `picked from a point` or `picked from a stroke`; `None` for a selection with no prompt.
    pub(crate) picked: Option<&'static str>,
    /// When its raster was published, said against now: `2 minutes ago`.
    pub(crate) computed: Option<String>,
    /// The part of the setup that computed it and its version: `Object finder, version a2f0c592`.
    pub(crate) part: String,
    /// The first stale reason in plain words, while it is stale and Keep has not hidden it.
    pub(crate) stale: Option<String>,
    /// Every stale reason, in the order `mask.list` declares them; empty while current.
    pub(crate) reasons: Vec<ModelStale>,
    /// Why Recompute is not offered, when it is not: the experiment off, no stored prompt, or an
    /// edit the panel cannot take now.
    pub(crate) recompute_reason: Option<String>,
    /// A Recompute of this component is waiting or running.
    pub(crate) recomputing: bool,
    /// It holds the prompt it was picked from, so its pick and select can be copied.
    pub(crate) prompted: bool,
}

impl ModelRow {
    /// The row's first line after the class: `picked from a point · 2 minutes ago`.
    pub(crate) fn caption(&self) -> String {
        [self.picked.map(str::to_owned), self.computed.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" \u{b7} ")
    }
}

/// The stale note's reason in plain words, for the first reason `mask.list` gives.
pub(crate) fn stale_words(reason: ModelStale) -> &'static str {
    match reason {
        ModelStale::Source => "the original changed after this was picked",
        ModelStale::RepairPrefix => "an object was removed after this was picked",
        ModelStale::ModelVersion => "the object finder was updated after this was picked",
    }
}

/// One entry of the kind menus' Select group: a model class picked from the photograph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectOption {
    pub(crate) label: String,
    /// Its setup is not installed, so choosing it opens the setup flow.
    pub(crate) needs_setup: bool,
    /// The words beside it: `point at it`, `set up…` or `setting up…`.
    pub(crate) tag: &'static str,
}

/// Masks › Object while it picks, as the draft bar, the canvas notices and a captured frame read
/// it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ObjectModel {
    pub(crate) create: bool,
    pub(crate) mask: Option<MaskId>,
    /// The draft bar's lead: `New mask`, or the name of the mask the picks go into.
    pub(crate) title: String,
    /// The photograph is being analysed: `Finding objects…`.
    pub(crate) finding: bool,
    /// The numbered pins up, and how many are chosen.
    pub(crate) pins: Option<(usize, usize)>,
    /// A loose stroke found nothing.
    pub(crate) nothing: bool,
    /// Selections waiting, running or waiting to commit for this tool.
    pub(crate) selecting: usize,
}

/// One component kind's help sheet, as the open row offers it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComponentHelp {
    /// The kind's own title: `Colour range`.
    pub(crate) title: String,
    /// How picking into it works: the sheet's title, lead and steps.
    pub(crate) pick: &'static crate::range_pick::PickHelp,
    /// What the kind does not tell apart, and how to narrow it.
    pub(crate) limits: Option<&'static luxforge_core::mask::KindLimits>,
    /// The lines every value-based kind shares.
    pub(crate) notes: &'static [&'static str],
    /// The sheet is showing, opened from the help button.
    pub(crate) open: bool,
}

/// One sampled colour of a component that holds a list of them, as the panel lists it.
///
/// The swatch is the stored linear triple shown as the 8-bit codes a person can read; the panel
/// converts nothing else and invents nothing — the numbers are the ones `mask.list` reports.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SampleRow {
    pub(crate) index: usize,
    /// What the row reads: `Colour 1`.
    pub(crate) label: String,
    /// The stored linear-sRGB triple, formatted for the readout.
    pub(crate) text: String,
    /// The swatch as 8-bit sRGB, for the colour chip beside it.
    pub(crate) swatch: [u8; 3],
    pub(crate) delete_reason: Option<String>,
}

/// One stroke of a brush component, as the panel lists it.
///
/// A stroke is an object and not an event: it has a content address, a place in the order its
/// component composes in, and a delete of its own. **That delete is a forward edit** — it appends an
/// entry and removes only that stroke, leaving everything committed after it exactly where it is —
/// which is a different thing from undo, and the row says so rather than leaving the two to look
/// alike.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StrokeRow {
    /// The content address, which is what the delete addresses it by.
    pub(crate) stroke: String,
    pub(crate) index: usize,
    /// The stroke's name, `Stroke 1`, by its position in the fold: what a script and a tooltip call
    /// it.
    pub(crate) label: String,
    /// What the row reads: the settings the stroke was drawn with, as `mask.list` reports them from
    /// the stroke store — `480 px · feather 50`, `erase · 320 px · feather 30 · one colour` — with the size
    /// at the brush size's own display precision and the feather whole.
    pub(crate) summary: String,
    /// Why this stroke cannot be removed, when it cannot: a component with no stroke covers nothing,
    /// so its last stroke goes by removing the component.
    pub(crate) delete_reason: Option<String>,
}

impl MaskRow {
    pub(crate) fn can_move_up(&self) -> bool {
        self.up_reason.is_none()
    }

    pub(crate) fn can_move_down(&self) -> bool {
        self.down_reason.is_none()
    }
}

impl ComponentRow {
    pub(crate) fn can_move_up(&self) -> bool {
        self.up_reason.is_none()
    }

    pub(crate) fn can_move_down(&self) -> bool {
        self.down_reason.is_none()
    }
}

/// One registered component kind offered by New mask and by the Add row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KindOption {
    pub(crate) kind: String,
    pub(crate) label: String,
    /// This kind has a handle editor in this build. A registered kind without one is still listed,
    /// because its components are still editable through their number fields, and saying so is
    /// honest where hiding it would not be.
    pub(crate) drawable: bool,
    /// This kind is created by a button rather than by a gesture, because every field its geometry
    /// declares carries a default. A range selection is *typed*: there is nothing to drag, so it is
    /// created as the starting selection its defaults describe and narrowed afterwards through the
    /// number fields the same declarations generate.
    pub(crate) typed: bool,
    /// This kind is painted, so choosing it arms the brush rather than opening a handle gesture.
    pub(crate) paints: bool,
    /// The name of the kind's glyph, from the host's kind table, and the letter that starts it
    /// while a kind menu is open.
    pub(crate) icon: Option<&'static str>,
    pub(crate) letter: Option<char>,
    pub(crate) enabled: bool,
}

/// One declared geometry field of the open gesture, as the panel offers it.
///
/// Every handle has a number field, so no gesture is reachable only by pointer. While a gesture is
/// open the field nudges the draft itself — which is what makes the canvas follow it exactly as it
/// follows the pointer — rather than committing an edit of its own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DraftField {
    /// The declared parameter's name, which is what the request carries.
    pub(crate) name: String,
    /// Its label, as the host's own control declares it.
    pub(crate) label: String,
    /// The value, formatted to the declared precision.
    pub(crate) text: String,
    pub(crate) value: f64,
    /// The declared step one nudge moves by.
    pub(crate) step: f64,
    /// The declared range, steps and precision, which a slider for this field is drawn over.
    pub(crate) spec: Option<NumberSpec>,
    /// The declared unit (`frame`, `h`, `deg`, `%`), for the view to show or leave out.
    pub(crate) unit: Option<String>,
    /// The text as it is being typed into this field, and why it cannot be read when it cannot.
    pub(crate) typing: Option<String>,
    pub(crate) invalid: Option<String>,
}

/// The open shape gesture, as the panel and the draft bar read it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MaskDraftModel {
    pub(crate) creates: bool,
    /// The gesture's own declared fields, each editable as a number.
    pub(crate) fields: Vec<DraftField>,
    /// What releasing it commits, in words: `New mask`, `Subtract`, `Update`.
    pub(crate) title: String,
    /// The method the commit calls, which is what Copy as JSON request copies.
    pub(crate) method: String,
    pub(crate) conflicted: bool,
    pub(crate) apply_reason: Option<String>,
    /// This gesture is painted, so its numbers are the brush's own and the Brush section already
    /// offers them. The panel shows one set of fields rather than two identical ones.
    pub(crate) painted: bool,
}

/// What the canvas draws of the selected mask, as the panel's overlay control reads it.
///
/// The options are the host's own vocabulary, already spelled: the view renders the strings and
/// publishes the index that was chosen, so it names no mode and no colour of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OverlayModel {
    pub(crate) modes: Vec<String>,
    pub(crate) selected: usize,
    pub(crate) colours: Vec<String>,
    pub(crate) colour_selected: usize,
    /// The chosen mode is the tinted one, so the colour control applies.
    pub(crate) tinting: bool,
    /// The overlay is showing something: the mode is not `off` and a mask is selected.
    pub(crate) on: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MasksModel {
    pub(crate) masks: Vec<MaskRow>,
    /// What the list says in place of rows.
    pub(crate) caption: Option<String>,
    pub(crate) selected: Option<MaskId>,
    /// The open mask's components, in the order they compose.
    pub(crate) components: Vec<ComponentRow>,
    /// The whole-mask amount and inversion, generated from the host's own declarations.
    pub(crate) controls: Vec<ControlModel>,
    /// The kinds New mask offers, and the kinds the Add row offers under an open mask.
    pub(crate) kinds: Vec<KindOption>,
    /// The three modes a new component can take, in the order the host declares them, and the one
    /// the next Add gesture will use — chosen before the gesture rather than guessed from a modifier
    /// afterwards.
    pub(crate) modes: Vec<String>,
    pub(crate) add_mode: usize,
    /// Why nothing here can be run right now, in the words the status bar uses.
    pub(crate) disabled_reason: Option<String>,
    pub(crate) enabled: bool,
    pub(crate) draft: Option<MaskDraftModel>,
    /// The brush the next stroke will be drawn with, and what it can be put down on. It is its own
    /// section rather than a button in the Add row: the Add row offers the kinds that declare their
    /// geometry as numbers, and a brush declares none, so a Brush button there would be a button
    /// with no command behind it.
    pub(crate) brush: BrushModel,
    pub(crate) overlay: OverlayModel,
    /// Why a new mask cannot be created, when the recipe is full.
    pub(crate) create_reason: Option<String>,
    /// Why a component cannot be added to the open mask, when it is full.
    pub(crate) add_reason: Option<String>,
    /// The open mask's name, or the text replacing it while its row is renamed in place.
    pub(crate) name: String,
    /// The Masks band is collapsed: everything down to the adjustments is hidden. View state.
    pub(crate) collapsed: bool,
    /// The panel's own menu that is open, when one is.
    pub(crate) menu: Option<crate::state::MenuTarget>,
    /// The panel's one text field while it is open.
    pub(crate) typing: Option<MaskTyping>,
    /// A reorder by drag in progress.
    pub(crate) drag: Option<MaskDrag>,
    /// The masks the recipe holds against the host's limit: `2 of 16`.
    pub(crate) count: String,
    /// The Brush section is shown: a brush is armed or a brush component is selected.
    pub(crate) brush_visible: bool,
    /// The range picker while it is armed on a component of the open mask.
    pub(crate) picker: Option<PickerModel>,
    /// The kind menus' Select group: listed while the run offers `task.select-object` and the
    /// `ai.analysis` experiment is on.
    pub(crate) select: Vec<SelectOption>,
    /// Masks › Object while it picks.
    pub(crate) object: Option<ObjectModel>,
}

/// The armed range picker, as the pick bar and a captured frame read it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PickerModel {
    pub(crate) mask: MaskId,
    pub(crate) component: ComponentId,
    pub(crate) kind: String,
    /// What a click and a drag do: the bar's hint.
    pub(crate) hint: &'static str,
    /// The drag in progress, as output-stage pixels `[x0, y0, x1, y1]`, once it is one.
    pub(crate) rectangle: Option<[f64; 4]>,
    /// A pick waits for the one in flight, or for the photograph's coordinates.
    pub(crate) waiting: bool,
    /// The content map a press is placed through has arrived.
    pub(crate) mapped: bool,
}

impl Default for MasksModel {
    fn default() -> Self {
        Self {
            masks: Vec::new(),
            caption: None,
            selected: None,
            components: Vec::new(),
            controls: Vec::new(),
            kinds: Vec::new(),
            modes: Vec::new(),
            // The mode a new component takes unless one is chosen: the only mode a mask's first
            // component may have, so the default is never the one the host refuses.
            add_mode: 0,
            disabled_reason: None,
            enabled: false,
            draft: None,
            brush: BrushModel {
                fields: Vec::new(),
                erase: false,
                erase_label: String::new(),
                limit: false,
                limit_label: String::new(),
                refine: String::new(),
                erase_held: false,
                locked: false,
                armed: false,
                can_add: false,
                enabled: false,
            },
            overlay: OverlayModel {
                modes: Vec::new(),
                selected: 0,
                colours: Vec::new(),
                colour_selected: 0,
                tinting: false,
                on: false,
            },
            create_reason: None,
            add_reason: None,
            name: String::new(),
            collapsed: false,
            menu: None,
            typing: None,
            drag: None,
            count: String::new(),
            brush_visible: false,
            picker: None,
            select: Vec::new(),
            object: None,
        }
    }
}

impl MasksModel {
    /// The open row's help sheet, while it is showing, with the row it is about.
    pub(crate) fn help_sheet(&self) -> Option<(&ComponentRow, &ComponentHelp)> {
        self.components.iter().find_map(|component| {
            component
                .help
                .as_ref()
                .filter(|help| help.open)
                .map(|help| (component, help))
        })
    }

    /// Correlated evidence: what the panel showed when a frame was captured.
    pub(crate) fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "masks": self.masks.iter().map(|row| serde_json::json!({
                "id": row.id.as_str(),
                "index": row.index,
                "name": row.name,
                "amount": row.amount,
                "non_neutral": row.non_neutral,
                "inverted": row.inverted,
                "visible": row.visible,
                "selected": row.selected,
                "layers": row.layers,
                "unavailable": row.unavailable,
                "coverage_note": row.coverage_note,
                "renaming": row.renaming,
                "menu_open": row.menu_open,
                // Whether a thumbnail is drawn, its cells and the mean of its coverage, so a
                // captured row can be told apart from the placeholder and matched to its mask.
                "thumbnail": row.thumbnail.as_ref().map(|thumbnail| serde_json::json!({
                    "cells": [thumbnail.width, thumbnail.height],
                    "mean": (thumbnail.mean() * 1000.0).round() / 1000.0,
                })),
            })).collect::<Vec<_>>(),
            "selected": self.selected.as_ref().map(MaskId::as_str),
            "components": self.components.iter().map(|row| serde_json::json!({
                "id": row.id.as_str(),
                "index": row.index,
                "name": row.name,
                "kind": row.kind,
                "mode": row.mode.as_str(),
                "inverted": row.inverted,
                "available": row.available,
                "selected": row.selected,
                "hovered": row.hovered,
                "mode_options": row.mode_options,
                "delete_reason": row.delete_reason,
                "mode_reason": row.mode_reason,
                "up_reason": row.up_reason,
                "down_reason": row.down_reason,
                "painted": row.painted,
                "strokes_open": row.strokes_open,
                "strokes": row.strokes.iter().map(|stroke| serde_json::json!({
                    "stroke": stroke.stroke,
                    "index": stroke.index,
                    "summary": stroke.summary,
                    "delete_reason": stroke.delete_reason,
                })).collect::<Vec<_>>(),
                "samples": row.samples.iter().map(|sample| serde_json::json!({
                    "index": sample.index,
                    "text": sample.text,
                    "swatch": sample.swatch,
                })).collect::<Vec<_>>(),
                "picking": row.picking,
                "sample_caption": row.sample_caption,
                "pick_reason": row.pick_reason,
                // The kind's own number fields as the open row shows them, so a captured frame is
                // evidence of the geometry a person can read rather than of the payload behind it,
                // and the kind's help travels with it. Both are absent on a closed row, exactly as
                // the panel draws them.
                "fields": row.fields.iter().filter_map(|field| match field {
                    crate::state::tools::ControlModel::Slider(slider) =>
                        Some((slider.parameter.clone(), serde_json::json!(slider.value))),
                    _ => None,
                }).collect::<serde_json::Map<_, _>>(),
                "help": row.help.as_ref().map(|help| serde_json::json!({
                    "open": help.open,
                    "title": help.pick.title,
                    "steps": help.pick.steps.iter().map(|step| serde_json::json!({
                        "name": step.name,
                        "keys": step.hint.iter().filter_map(|part| match part {
                            crate::range_pick::Hint::Key(key) => Some(*key),
                            crate::range_pick::Hint::Text(_) => None,
                        }).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                    "alike": help.limits.map(|limits| {
                        limits.alike.iter().map(|alike| alike.label).collect::<Vec<_>>()
                    }),
                    "narrow": help.limits.map(|limits| {
                        limits.narrow.iter().map(|remedy| remedy.action).collect::<Vec<_>>()
                    }),
                    "notes": help.notes,
                })),
                "renaming": row.renaming,
                "menu_open": row.menu_open,
                "drafting": row.drafting,
                "model": row.model.as_ref().map(|model| serde_json::json!({
                    "class": model.class,
                    "picked": model.picked,
                    "computed": model.computed,
                    "part": model.part,
                    "stale": model.stale,
                    "reasons": model.reasons.iter().map(|reason| reason.as_str()).collect::<Vec<_>>(),
                    "recompute_reason": model.recompute_reason,
                    "recomputing": model.recomputing,
                })),
            })).collect::<Vec<_>>(),
            "brush": serde_json::json!({
                "fields": self.brush.fields.iter()
                    .map(|field| (field.name.clone(), serde_json::json!(field.value)))
                    .collect::<serde_json::Map<_, _>>(),
                "erase": self.brush.erase,
                "erase_held": self.brush.erase_held,
                "armed": self.brush.armed,
                "locked": self.brush.locked,
                "limit_to_colour": self.brush.limit,
            }),
            "kinds": self.kinds.iter().map(|kind| kind.kind.clone()).collect::<Vec<_>>(),
            "add_mode": self.modes.get(self.add_mode),
            "overlay": self.overlay.modes.get(self.overlay.selected),
            "overlay_colour": self.overlay.colours.get(self.overlay.colour_selected),
            "draft": self.draft.as_ref().map(|draft| serde_json::json!({
                "title": draft.title,
                "method": draft.method,
                "conflicted": draft.conflicted,
                // The gesture's numbers as the panel shows them; the bar's compact readout is the
                // frame's own `draft_bar`.
                "fields": draft.fields.iter()
                    .map(|field| (field.name.clone(), serde_json::json!(field.text)))
                    .collect::<serde_json::Map<_, _>>(),
            })),
            "name": self.name,
            "enabled": self.enabled,
            "disabled_reason": self.disabled_reason,
            // The panel's own view state, so a captured frame says which menu, field, drag and
            // section it drew.
            "collapsed": self.collapsed,
            "menu": self.menu.as_ref().map(menu_summary),
            "typing": self.typing.as_ref().map(|typing| serde_json::json!({
                "target": typing.target.summary(),
                "text": typing.text,
            })),
            "drag": self.drag.as_ref().map(|drag| serde_json::json!({
                "item": match &drag.item {
                    DragItem::Mask(mask) => serde_json::json!({"mask": mask}),
                    DragItem::Component(component) => serde_json::json!({"component": component}),
                },
                "over": drag.over,
            })),
            "count": self.count,
            "brush_visible": self.brush_visible,
            // The range picker as the panel and the canvas showed it: what it picks into, the drag
            // rectangle being drawn and whether a pick is waiting.
            "picker": self.picker.as_ref().map(|picker| serde_json::json!({
                "armed": true,
                "mask": picker.mask.as_str(),
                "component": picker.component.as_str(),
                "kind": picker.kind,
                "hint": picker.hint,
                "rectangle": picker.rectangle,
                "waiting": picker.waiting,
                "mapped": picker.mapped,
            })),
            "select": self.select.iter().map(|option| serde_json::json!({
                "label": option.label,
                "needs_setup": option.needs_setup,
                "tag": option.tag,
            })).collect::<Vec<_>>(),
            "object": self.object.as_ref().map(|object| serde_json::json!({
                "create": object.create,
                "mask": object.mask.as_ref().map(MaskId::as_str),
                "title": object.title,
                "finding": object.finding,
                "pins": object.pins.map(|(up, chosen)| serde_json::json!({"up": up, "chosen": chosen})),
                "nothing": object.nothing,
                "selecting": object.selecting,
            })),
        })
    }
}

/// One of the panel's own menus as a captured frame reports it, or `null` for any other menu.
fn menu_summary(menu: &crate::state::MenuTarget) -> serde_json::Value {
    use crate::state::MenuTarget;
    match menu {
        MenuTarget::Mask(mask) => serde_json::json!({"mask": mask}),
        MenuTarget::OpenMask(mask) => serde_json::json!({"open_mask": mask}),
        MenuTarget::MaskCopy(mask) => serde_json::json!({"mask_copy": mask}),
        MenuTarget::OpenMaskCopy(mask) => serde_json::json!({"open_mask_copy": mask}),
        MenuTarget::Component(component) => serde_json::json!({"component": component}),
        MenuTarget::ComponentCopy(component) => {
            serde_json::json!({"component_copy": component})
        }
        MenuTarget::ComponentHelp(component) => {
            serde_json::json!({"component_help": component})
        }
        MenuTarget::ComponentMode(component) => {
            serde_json::json!({"component_mode": component})
        }
        MenuTarget::AddMode => serde_json::json!("add_mode"),
        MenuTarget::NewMask => serde_json::json!("new_mask"),
        MenuTarget::AddComponent => serde_json::json!("add_component"),
        MenuTarget::Swatch { component, index } => {
            serde_json::json!({"swatch": {"component": component, "index": index}})
        }
        MenuTarget::Stroke { component, stroke } => {
            serde_json::json!({"stroke": {"component": component, "stroke": stroke}})
        }
        _ => serde_json::Value::Null,
    }
}

/// Whether `menu` is one of the Masks panel's own.
pub(crate) fn panel_menu(menu: &crate::state::MenuTarget) -> bool {
    !menu_summary(menu).is_null()
}

/// One mode's position in the host's own list of modes, which is the list the Add row offers and the
/// controller resolves a chosen index against.
pub(crate) fn mode_index(mode: ComponentMode) -> usize {
    rules::MODES
        .iter()
        .position(|known| *known == mode)
        .unwrap_or(0)
}

/// One of the overlay's modes or colours in words: `mask-on-black` is Mask on black.
pub(crate) fn overlay_title(names: &[String], index: usize) -> String {
    names
        .get(index)
        .map(|name| luxforge_core::mask::kind_title(name))
        .unwrap_or_default()
}

/// A host sentence as a line the panel shows on its own: its first letter capitalised, nothing else
/// changed.
pub(crate) fn sentence(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// A refusal's own words as a sentence, without the kind the API prefixes them with.
pub(crate) fn reason(refused: Result<(), luxforge_core::Error>) -> Option<String> {
    refused.err().map(|error| sentence(&error.detail))
}

/// A mask creation or a held gradient owns editing until its deliberate completion. Idle painting
/// on an existing brush remains compatible with adjustment controls between strokes.
pub(crate) fn interaction_refusal(draft: Option<&MaskDraft>) -> Option<String> {
    draft.filter(|draft| draft.owns_controls()).map(|draft| {
        format!(
            "Finish or cancel the {} gesture before using other controls",
            draft.op.label().to_lowercase()
        )
    })
}

/// The overlay control's options and the two selections it shows.
fn overlay_model(inputs: &Inputs<'_>) -> OverlayModel {
    let workspace = &inputs.session.workspace;
    let effective = effective_overlay(inputs.mask_draft, inputs.mask_panel, workspace.mask_overlay);
    OverlayModel {
        modes: MaskOverlayMode::ALL
            .iter()
            .map(|mode| mode.as_str().to_owned())
            .collect(),
        selected: MaskOverlayMode::ALL
            .iter()
            .position(|mode| *mode == effective)
            .unwrap_or(0),
        colours: MaskOverlayColour::ALL
            .iter()
            .map(|colour| colour.as_str().to_owned())
            .collect(),
        colour_selected: MaskOverlayColour::ALL
            .iter()
            .position(|colour| *colour == workspace.mask_overlay_colour)
            .unwrap_or(0),
        tinting: effective == MaskOverlayMode::Tint,
        on: effective != MaskOverlayMode::Off
            && (inputs.mask_draft.is_some() || inputs.mask_panel.selected_mask.is_some()),
    }
}

/// A deliberate visibility choice overrides automatic visibility for the held tool.
pub(crate) fn effective_overlay(
    draft: Option<&MaskDraft>,
    panel: &MaskPanel,
    stored: MaskOverlayMode,
) -> MaskOverlayMode {
    // An existing gradient's drag is not a tool start: its handles and the drafted picture show
    // what it moves, so a hidden overlay stays hidden rather than flashing on for every nudge.
    // The range picker is armed by a typed kind's create or by the row's Pick, each a tool start: a
    // pick is aimed at what the selection holds, so it shows Tint while it is armed.
    let picking = panel.picker.is_some();
    if (draft.is_some_and(|draft| !draft.direct()) || picking)
        && !panel.overlay_manual
        && stored == MaskOverlayMode::Off
    {
        MaskOverlayMode::Tint
    } else {
        stored
    }
}

/// The Masks panel for the displayed entry.
pub(crate) fn derive(inputs: &Inputs<'_>) -> MasksModel {
    // The model inputs' editability already carries the held tool's refusal.
    let disabled_reason = inputs.edit_refusal.clone();
    let enabled = disabled_reason.is_none();
    // The creation lock disables unrelated edits, not the fields needed to finish the tool.
    let tool_enabled = super::editable_refusal(inputs.document.state.as_ref(), inputs.session)
        .is_none()
        && !inputs.busy;
    let listing = inputs
        .document
        .masks
        .as_ref()
        .filter(|listing| Some(&listing.entry_id) == inputs.document.display_entry.as_ref());
    let reports: &[MaskReport] = listing
        .map(|listing| listing.masks.as_slice())
        .unwrap_or(&[]);
    // A selection that the stack no longer holds — undone away, deleted by another client — is
    // dropped rather than left pointing at nothing.
    let selected = inputs
        .mask_panel
        .selected_mask
        .as_ref()
        .filter(|id| reports.iter().any(|report| &&report.id == id))
        .cloned();
    let masks: Vec<MaskRow> = reports
        .iter()
        .map(|report| MaskRow {
            id: report.id.clone(),
            index: report.index,
            name: report.name.clone(),
            // The row reads the amount as the board draws it, a number without its unit; the
            // Amount slider under the open mask carries the declared unit.
            amount: format!("{:.0}", report.amount),
            // A mask with no layer bound to it changes nothing yet, and neither does one turned all
            // the way down: the dot says "this is doing something", not "this exists".
            non_neutral: !report.layers.is_empty() && report.amount > 0.0,
            inverted: report.invert,
            visible: !inputs.mask_panel.hidden.contains(&report.id),
            selected: selected.as_ref() == Some(&report.id),
            layers: report
                .layers
                .iter()
                .map(|layer| layer.title.clone().unwrap_or_else(|| layer.effect.clone()))
                .collect(),
            unavailable: unavailable(&report.components),
            coverage_note: inputs
                .mask_panel
                .coverage_refusal
                .clone()
                .filter(|_| selected.as_ref() == Some(&report.id)),
            up_reason: mask_move_reason(report, reports.len(), -1, disabled_reason.as_deref()),
            down_reason: mask_move_reason(report, reports.len(), 1, disabled_reason.as_deref()),
            thumbnail: inputs.mask_panel.thumbnails.get(&report.id).cloned(),
            renaming: renaming(
                inputs,
                &TypingTarget::RenameMask(report.id.as_str().to_owned()),
            ),
            menu_open: matches!(
                inputs.view_state.menu.as_ref(),
                Some(crate::state::MenuTarget::Mask(id) | crate::state::MenuTarget::MaskCopy(id))
                    if id == report.id.as_str()
            ),
            duplicate_reason: reason(rules::room_for_mask(reports.len())),
        })
        .collect();
    let open = selected
        .as_ref()
        .and_then(|id| reports.iter().find(|report| &report.id == id));
    let components: Vec<ComponentRow> = open
        .map(|report| component_rows(report, inputs, enabled))
        .unwrap_or_default();
    let brush = brush_model(inputs, tool_enabled, open);
    // The Brush section is the brush's while it is in hand or while a painted component is the
    // one being looked at, and nobody's otherwise. Another shape being drawn is what is looked at.
    let drawing_another = inputs
        .mask_draft
        .is_some_and(|draft| draft.brush().is_none());
    let brush_visible = brush.armed
        || !drawing_another
            && components
                .iter()
                .any(|component| component.selected && component.painted);
    let name = match inputs.mask_panel.typing.as_ref() {
        Some(MaskTyping {
            target: TypingTarget::RenameMask(mask),
            text,
        }) if open.is_some_and(|report| report.id.as_str() == mask) => text.clone(),
        _ => open.map(|report| report.name.clone()).unwrap_or_default(),
    };
    MasksModel {
        caption: caption(inputs, listing.is_some(), reports.is_empty()),
        create_reason: reason(rules::room_for_mask(reports.len())),
        add_reason: open.and_then(|report| {
            reason(rules::room_for_component(
                &report.name,
                report.components.len(),
            ))
        }),
        masks,
        selected,
        controls: mask_controls(inputs, enabled && open.is_some()),
        components,
        kinds: kinds(enabled),
        modes: rules::MODES
            .iter()
            .map(|mode| mode.as_str().to_owned())
            .collect(),
        add_mode: mode_index(inputs.mask_panel.mode),
        disabled_reason,
        enabled,
        draft: draft_model(inputs, tool_enabled),
        brush,
        name,
        overlay: overlay_model(inputs),
        collapsed: inputs.mask_panel.collapsed,
        menu: inputs
            .view_state
            .menu
            .as_ref()
            .filter(|menu| panel_menu(menu))
            .cloned(),
        typing: inputs.mask_panel.typing.clone(),
        drag: inputs.mask_panel.drag.clone(),
        // The limit is news only to someone close to it.
        count: if reports.len() + 4 >= luxforge_core::MASKS_PER_RECIPE {
            format!("{} of {}", reports.len(), luxforge_core::MASKS_PER_RECIPE)
        } else {
            String::new()
        },
        brush_visible,
        picker: picker_model(inputs, open),
        select: select_options(inputs),
        object: object_model(inputs, reports),
    }
}

/// The Select group's Object entry.
pub(crate) const OBJECT_ENTRY: &str = "Object\u{2026}";

/// The kind menus' Select group: Object… while the run offers `task.select-object` and the
/// experiment is on, marked when its setup is not installed.
fn select_options(inputs: &Inputs<'_>) -> Vec<SelectOption> {
    if crate::object_pick::select_module(
        inputs.modules,
        inputs.settings.flags.as_ref(),
        inputs.layout,
    )
    .is_none()
    {
        return Vec::new();
    }
    let line = crate::object_pick::setup_line(
        inputs.modules,
        inputs.capabilities,
        crate::object_pick::SetupId::MaskObject.as_str(),
    );
    let installed = line.as_ref().is_some_and(|line| line.installed);
    let installing = line.as_ref().is_some_and(|line| {
        line.state == Some(luxforge_core::capabilities::setups::SetupState::Installing)
    });
    vec![SelectOption {
        label: OBJECT_ENTRY.to_owned(),
        needs_setup: !installed,
        tag: if installed {
            "point at it"
        } else if installing {
            "setting up\u{2026}"
        } else {
            "set up\u{2026}"
        },
    }]
}

/// Masks › Object while it picks.
fn object_model(inputs: &Inputs<'_>, reports: &[MaskReport]) -> Option<ObjectModel> {
    let object = inputs.mask_panel.object.as_ref()?;
    let session = inputs
        .object_pick
        .filter(|session| session.purpose == crate::object_pick::PickUse::Mask)?;
    let title = object
        .mask
        .as_ref()
        .and_then(|mask| reports.iter().find(|report| &report.id == mask))
        .map_or_else(|| "New mask".to_owned(), |report| report.name.clone());
    let selects = inputs.object_selects;
    let selecting = selects.queued.len()
        + usize::from(selects.running.is_some())
        + usize::from(selects.answered.is_some());
    Some(ObjectModel {
        create: object.create,
        mask: object.mask.clone(),
        title,
        finding: session.finding_objects(),
        pins: session
            .pins
            .as_ref()
            .map(|pins| (pins.pins.len(), pins.chosen())),
        nothing: session.nothing.is_some(),
        selecting,
    })
}

/// A `model` component's row, from what `mask.list` reports of it.
fn model_row(
    inputs: &Inputs<'_>,
    mask: &MaskId,
    component: &ComponentReport,
    refusal: Option<&str>,
) -> Option<ModelRow> {
    use crate::object_pick::SelectFor;
    let model = component.model.as_ref()?;
    let reasons = model.stale.clone().unwrap_or_default();
    let kept = inputs.mask_panel.kept.get(&component.id) == Some(&reasons);
    let stale = reasons
        .first()
        .filter(|_| !kept)
        .map(|reason| format!("Needs recompute \u{b7} {}", stale_words(*reason)));
    let offered = crate::object_pick::select_module(
        inputs.modules,
        inputs.settings.flags.as_ref(),
        inputs.layout,
    )
    .is_some();
    let recompute_reason = if !offered {
        Some("Turn on AI object picking to recompute".to_owned())
    } else if model.prompt.is_none() {
        Some("This object was picked without a record of how, so it can't be recomputed".to_owned())
    } else {
        refusal.map(str::to_owned)
    };
    let selects = inputs.object_selects;
    let recomputing = selects
        .running
        .iter()
        .map(|(purpose, _)| purpose)
        .chain(selects.queued.iter().map(|(purpose, _, _)| purpose))
        .chain(selects.answered.iter().map(|(purpose, _)| purpose))
        .any(|purpose| {
            matches!(purpose, SelectFor::Recompute { mask: held, component: id }
                if held == mask && id == &component.id)
        });
    Some(ModelRow {
        class: sentence(&model.class),
        picked: model.prompt.as_ref().map(|prompt| match prompt {
            luxforge_core::mask::ObjectPrompt::Point { .. } => "picked from a point",
            luxforge_core::mask::ObjectPrompt::Stroke { .. } => "picked from a stroke",
        }),
        computed: model.computed_ms.map(|at| {
            crate::state::update::ago(crate::state::settings::now_ms().saturating_sub(at))
        }),
        part: model_part(inputs, &model.model, &model.model_version),
        stale,
        reasons,
        recompute_reason,
        recomputing,
        prompted: model.prompt.is_some(),
    })
}

/// The part of a setup whose resources hold `model`, by its name in the feature's words, and the
/// version's last segment: `Object finder, version a2f0c592`. The model's own identity stands in
/// when no setup names it.
fn model_part(inputs: &Inputs<'_>, model: &str, version: &str) -> String {
    let part = inputs
        .modules
        .iter()
        .flat_map(|module| module.setups.iter())
        .flat_map(|setup| setup.parts.iter())
        .find(|part| part.resources.iter().any(|resource| resource == model))
        .map_or(model, |part| part.name.as_str());
    let version = version.rsplit('-').next().unwrap_or(version);
    format!("{part}, version {version}")
}

/// The armed range picker, while it is armed on a component of the open mask.
fn picker_model(inputs: &Inputs<'_>, open: Option<&MaskReport>) -> Option<PickerModel> {
    let picker = inputs.mask_panel.picker.as_ref()?;
    let report = open.filter(|report| report.id == picker.mask)?;
    report
        .components
        .iter()
        .any(|component| component.id == picker.component)
        .then_some(())?;
    Some(PickerModel {
        mask: picker.mask.clone(),
        component: picker.component.clone(),
        kind: picker.kind.clone(),
        hint: picker.hint(),
        rectangle: picker.rectangle(),
        waiting: picker.waiting.is_some(),
        mapped: picker.map.is_some(),
    })
}

/// The text a row shows in place of its name while it is renamed, when `target` is the rename.
fn renaming(inputs: &Inputs<'_>, target: &TypingTarget) -> Option<String> {
    inputs
        .mask_panel
        .typing
        .as_ref()
        .filter(|typing| &typing.target == target)
        .map(|typing| typing.text.clone())
}

/// The text one typed field shows while it is being typed.
fn typed(inputs: &Inputs<'_>, target: &TypingTarget) -> Option<String> {
    renaming(inputs, target)
}

fn caption(inputs: &Inputs<'_>, listed: bool, empty: bool) -> Option<String> {
    if inputs.document.state.is_none() {
        return Some("No photo is open".into());
    }
    if !listed {
        return Some("Reading masks…".into());
    }
    empty.then(|| "No masks yet".to_owned())
}

/// The first component kind this mask holds that this build cannot evaluate, named. A retained kind
/// is reported everywhere rather than hidden, exactly as a layer with no provider is.
fn unavailable(components: &[ComponentReport]) -> Option<String> {
    components
        .iter()
        .find(|component| !component.available)
        .map(|component| rules::unknown_kind(&component.kind).detail)
}

/// Every kind the Add row and New mask can actually create, as they offer it. That is the kinds
/// whose geometry is declared as numbers, not every kind the build can evaluate: a drawn kind like
/// the brush is parsed, evaluated and retained but generates no `mask.create-<kind>`, so offering it
/// here would put up a button with no command behind it. The list is still the host's, so
/// registering a kind with declared geometry is what puts it here.
///
/// Such a kind reaches the panel one of two ways, and the host's own declarations decide which. A
/// kind this build draws handles for starts a **gesture**; a kind whose geometry is entirely
/// defaulted is **typed** and is created straight away, as the selection its defaults describe, then
/// narrowed through the number fields its own declarations generate. A kind that is neither says so
/// on its button rather than offering an action that would do nothing.
///
/// The painted kind is listed too, in the host's table order: it declares no geometry and so has no
/// `mask.create-<kind>`, but choosing it arms the brush, whose first stroke creates the mask or adds
/// the component through `mask.add-stroke`. A kind that is neither drawn nor typed is not listed at
/// all, because a menu item has nowhere to say that nothing would happen.
fn kinds(enabled: bool) -> Vec<KindOption> {
    luxforge_core::mask::component_kinds()
        .filter_map(|kind| {
            let drawable = crate::mask_draft::drawable(kind);
            // A stored kind's artifact has no default, so it is never typed: it is made by a task.
            let typed = luxforge_core::mask::component_geometry_is_defaulted(kind);
            (drawable || typed).then(|| KindOption {
                kind: kind.to_owned(),
                label: luxforge_core::mask::kind_menu_title(kind),
                drawable,
                typed,
                paints: crate::mask_draft::paintable(kind),
                icon: luxforge_core::mask::kind_icon(kind),
                letter: crate::mask_draft::kind_letter(kind),
                enabled,
            })
        })
        .collect()
}

/// The whole-mask controls: the amount slider and the inversion toggle, generated from the host's
/// own declarations exactly as a module's are.
fn mask_controls(inputs: &Inputs<'_>, enabled: bool) -> Vec<ControlModel> {
    host_controls(inputs, enabled, |action| {
        action == "mask.set-amount" || action == "mask.set-invert"
    })
}

/// The host controls whose action `wanted` accepts, in declared order, modelled through the same
/// generic path a module's controls take.
fn host_controls(
    inputs: &Inputs<'_>,
    enabled: bool,
    wanted: impl Fn(&str) -> bool,
) -> Vec<ControlModel> {
    luxforge_core::mask::commands::controls()
        .iter()
        .enumerate()
        .filter(|(_, control)| control_action(control).is_some_and(&wanted))
        .map(|(index, control)| {
            control_model(ControlOwner::Host, control, inputs, enabled, &[index])
        })
        .collect()
}

/// The action one declared control submits, for the filters above. A control kind that submits none
/// belongs to no mask command and is never offered here.
fn control_action(control: &Control) -> Option<&str> {
    match control {
        Control::Number(number) => Some(&number.action),
        Control::Toggle(toggle) => Some(&toggle.action),
        Control::Choice(choice) => Some(&choice.action),
        Control::QueryChoice(choice) => Some(&choice.action),
        Control::Color(color) => Some(&color.action),
        Control::Curve(curve) => Some(&curve.action),
        Control::Range(range) => Some(&range.action),
        Control::Wheel(wheel) => Some(&wheel.action),
        Control::Action(button) => Some(&button.action),
        Control::Presets(presets) => Some(&presets.action),
        Control::Stored(stored) => Some(&stored.action),
        // A group, a picker and a module worker task submit no mask command, so none is offered here.
        Control::Group(_) | Control::View(_) | Control::Picker(_) | Control::Task(_) => None,
    }
}

/// The open mask's component list, with each row's refusals resolved from the command family's own
/// rules rather than discovered by sending a request that will be rejected.
fn component_rows(report: &MaskReport, inputs: &Inputs<'_>, enabled: bool) -> Vec<ComponentRow> {
    let modes = declared_modes();
    // Why nothing in a row can run: the one editability rule, so a row names a historical preview
    // as that and not as a request in flight.
    let refusal = inputs.edit_refusal.as_deref();
    let component_modes: Vec<ComponentMode> = report
        .components
        .iter()
        .map(|component| component.mode)
        .collect();
    report
        .components
        .iter()
        .map(|component| {
            let first = component.index == 0;
            let selected = inputs.mask_panel.selected_component.as_ref() == Some(&component.id);
            // A mask's first component is always `add`: nothing precedes it to subtract from or
            // intersect with, so the mode control is not offered rather than offered and refused,
            // and the rule is stated in the host's words.
            let mode_reason = first.then(|| sentence(rules::FIRST_COMPONENT_IS_ADD));
            // A mask never exists empty, so its last component is removed by removing the mask.
            let delete_reason = reason(rules::delete_component(
                &report.name,
                report.components.len(),
            ));
            ComponentRow {
                // Moving a row into or out of the leading position is refused whenever it would
                // leave a component that is not an add at the front, which is the same rule the
                // host checks; the panel states it here instead of offering the move.
                up_reason: move_reason(report, &component_modes, component.index, -1, refusal),
                down_reason: move_reason(report, &component_modes, component.index, 1, refusal),
                // The first component's mode is fixed by the composition, so its control is not
                // offered; every other row carries its own, showing that component's mode.
                mode_options: if first { Vec::new() } else { modes.clone() },
                mode_selected: modes
                    .iter()
                    .position(|option| option == component.mode.as_str())
                    .unwrap_or(0),
                invert_label: control_label("mask.set-component-invert", "invert"),
                fields: if selected {
                    kind_fields(inputs, &component.kind, enabled && component.available)
                } else {
                    Vec::new()
                },
                id: component.id.clone(),
                index: component.index,
                name: component.name.clone(),
                kind_title: luxforge_core::mask::kind_title(&component.kind),
                kind: component.kind.clone(),
                mode: component.mode.as_str().to_owned(),
                inverted: component.invert,
                available: component.available,
                selected,
                hovered: inputs.mask_panel.hovered_component.as_ref() == Some(&component.id),
                mode_reason,
                delete_reason,
                can_paint_more: enabled
                    && component.available
                    && crate::mask_draft::paintable(&component.kind),
                painted: crate::mask_draft::paintable(&component.kind),
                strokes_open: inputs.mask_panel.strokes_open.as_ref() == Some(&component.id),
                strokes: if selected {
                    stroke_rows(
                        &component.strokes,
                        &component.name,
                        refusal,
                        content_size(inputs.document),
                    )
                } else {
                    Vec::new()
                },
                samples: if selected {
                    sample_rows(&component.payload, &component.kind, refusal)
                } else {
                    Vec::new()
                },
                can_pick: commands::pick(&component.kind).is_some(),
                sample_caption: selected.then(|| sample_caption(component)).flatten(),
                picking: inputs.mask_panel.picker.as_ref().is_some_and(|picker| {
                    picker.mask == report.id && picker.component == component.id
                }),
                pick_label: PICK_LABEL.to_owned(),
                pick_title: pick_title(&component.kind),
                pick_reason: pick_reason(component, refusal),
                help: selected
                    .then(|| {
                        component_help(
                            &component.kind,
                            matches!(
                                inputs.view_state.menu.as_ref(),
                                Some(crate::state::MenuTarget::ComponentHelp(id))
                                    if id == component.id.as_str()
                            ),
                        )
                    })
                    .flatten(),
                sample_limit: luxforge_core::mask::component_sample_limit(&component.kind)
                    .unwrap_or(0),
                icon: luxforge_core::mask::kind_icon(&component.kind),
                renaming: renaming(
                    inputs,
                    &TypingTarget::RenameComponent(component.id.as_str().to_owned()),
                ),
                menu_open: matches!(
                    inputs.view_state.menu.as_ref(),
                    Some(
                        crate::state::MenuTarget::Component(id)
                            | crate::state::MenuTarget::ComponentCopy(id)
                    ) if id == component.id.as_str()
                ),
                drafting: inputs.mask_draft.is_some_and(|draft| {
                    draft.brush().is_none() && draft.component.as_ref() == Some(&component.id)
                }),
                model: model_row(inputs, &report.id, component, refusal),
            }
        })
        .collect()
}

/// One kind's help sheet, for a kind the range picker picks into: the picker's steps, and what the
/// kind does not tell apart, read from the host's own kind table rather than from a list here.
///
/// A kind registered later carries its own statement without this being touched, which is the whole
/// reason the sentences live in the table.
fn component_help(kind: &str, open: bool) -> Option<ComponentHelp> {
    Some(ComponentHelp {
        title: luxforge_core::mask::kind_title(kind),
        pick: crate::range_pick::help(kind)?,
        limits: luxforge_core::mask::component_kind_limits(kind),
        notes: luxforge_core::mask::component_kind_notes(kind),
        open,
    })
}

/// What a sampling kind's swatch line says at its end: how many colours it holds of the most it
/// holds, or that it holds none yet. None for a kind that samples nothing.
fn sample_caption(component: &ComponentReport) -> Option<String> {
    let limit = luxforge_core::mask::component_sample_limit(&component.kind)?;
    let held = component.payload[luxforge_core::mask::SAMPLES_FIELD]
        .as_array()
        .map_or(0, Vec::len);
    Some(if held == 0 {
        "No colour yet".to_owned()
    } else {
        format!("{held} of {limit}")
    })
}

/// What a Pick button reads, as the range-masks board draws it.
const PICK_LABEL: &str = "Pick";

/// The host's own title for one kind's pick, from the area pick it declares for the kind's pick
/// command: the Pick button's tooltip.
fn pick_title(kind: &str) -> String {
    commands::pick(kind)
        .and_then(|command| commands::canvas_pick(command.method))
        .and_then(|declared| match declared {
            luxforge_core::CanvasInteraction::AreaPick { title, .. } => Some(title.clone()),
            _ => None,
        })
        .unwrap_or_else(|| PICK_LABEL.to_owned())
}

/// Why this component cannot be picked into right now. A full colour range can still be picked
/// into: a click replaces its colours, and only a Shift-pick past its limit is refused, by the host,
/// once the pixel is read, since a colour it already holds is not a refusal.
fn pick_reason(component: &ComponentReport, refusal: Option<&str>) -> Option<String> {
    if let Some(reason) = refusal {
        return Some(reason.to_owned());
    }
    (!component.available).then(|| rules::unknown_kind(&component.kind).detail)
}

/// The colours one component's stored payload holds, read through the host's own reserved field so
/// the panel parses no payload of its own.
fn sample_rows(payload: &serde_json::Value, kind: &str, refusal: Option<&str>) -> Vec<SampleRow> {
    if luxforge_core::mask::component_sample_limit(kind).is_none() {
        return Vec::new();
    }
    let held = payload[luxforge_core::mask::SAMPLES_FIELD]
        .as_array()
        .cloned()
        .unwrap_or_default();
    held.iter()
        .enumerate()
        .filter_map(|(index, sample)| {
            let channels: Vec<f64> = sample
                .as_array()?
                .iter()
                .filter_map(serde_json::Value::as_f64)
                .collect();
            let [r, g, b] = <[f64; 3]>::try_from(channels).ok()?;
            Some(SampleRow {
                index,
                label: format!("Colour {}", index + 1),
                text: format!("{r:.3}, {g:.3}, {b:.3}"),
                swatch: [code(r), code(g), code(b)],
                delete_reason: refusal.map(str::to_owned),
            })
        })
        .collect()
}

/// One linear-sRGB channel as the 8-bit code a swatch draws, through the delivered encode so the chip
/// shows the colour the value means rather than a guess at it.
fn code(linear: f64) -> u8 {
    let encoded = luxforge_core::colour::srgb::encode(linear.max(0.0));
    (255.0 * encoded.clamp(0.0, 1.0) + 0.5).floor() as u8
}

/// The strokes one component references, as `mask.list` reports them: each with its content
/// address and the settings the stroke store holds for it. A component that references none — every
/// gradient — gives no rows.
fn stroke_rows(
    held: &[luxforge_core::mask::commands::StrokeReport],
    component: &str,
    refusal: Option<&str>,
    content: Option<(u32, u32)>,
) -> Vec<StrokeRow> {
    held.iter()
        .enumerate()
        .map(|(index, stroke)| StrokeRow {
            stroke: stroke.id.as_str().to_owned(),
            index,
            label: format!("Stroke {}", index + 1),
            summary: stroke_summary(stroke.settings.as_ref(), content),
            delete_reason: refusal
                .map(str::to_owned)
                .or_else(|| reason(rules::delete_stroke(component, held.len()))),
        })
        .collect()
}

/// One stroke's settings as its row reads them: `360 px · feather 50`, the size as the brush's
/// ([`size_text`]), with `erase` first for an erasing stroke, `flow 80` when it was drawn below full flow and `one colour` when it is limited to a colour. A reference
/// the store does not hold says so rather than inventing settings.
fn stroke_summary(
    settings: Option<&luxforge_core::mask::commands::StrokeSettings>,
    content: Option<(u32, u32)>,
) -> String {
    let Some(settings) = settings else {
        return "stroke data missing".to_owned();
    };
    let mut parts = vec![
        size_text(settings.size, content),
        format!("feather {:.0}", settings.feather),
    ];
    if settings.erase {
        parts.insert(0, "erase".to_owned());
    }
    if settings.flow < 100.0 {
        parts.push(format!("flow {:.0}", settings.flow));
    }
    if settings.colour.is_some() {
        parts.push("one colour".to_owned());
    }
    parts.join(" \u{b7} ")
}

/// The brush's size, as `mask.add-stroke` names it.
pub(crate) const SIZE: &str = "size";

/// The radii the Size slider spans, in mask-space units: a few pixels across to twice the
/// photograph's height. The command takes a wider range, which a typed size reaches.
pub(crate) const SIZE_RAIL: (f64, f64) = (0.001, 1.0);

/// The open photograph's content size, which a brush's size is measured in.
pub(crate) fn content_size(document: &super::document::Document) -> Option<(u32, u32)> {
    document
        .state
        .as_ref()
        .map(|state| (state.asset.width, state.asset.height))
}

/// A typed brush size as a radius: a diameter in the photograph's pixels, as [`size_text`] shows
/// it, with or without `px`.
pub(crate) fn typed_size(text: &str, content: Option<(u32, u32)>) -> Result<f64, String> {
    let typed = parse_number(text.trim().trim_end_matches("px"))
        .ok_or_else(|| "Type a number".to_owned())?;
    let Some((_, height)) = content else {
        return Err("Open a photograph first".to_owned());
    };
    let (min, max) = luxforge_core::mask::commands::find(ADD_STROKE)
        .and_then(|command| NumberSpec::of(command.action.parameter(SIZE)?))
        .map_or(SIZE_RAIL, |spec| (spec.min, spec.max));
    let pixels = 2.0 * f64::from(height);
    let (least, most) = ((min * pixels).ceil().max(1.0), (max * pixels).floor());
    if (least..=most).contains(&typed) {
        Ok((typed / pixels).clamp(min, max))
    } else {
        Err(format!("Range is {least:.0} to {most:.0} px"))
    }
}

/// The brush the next stroke will be drawn with, as the panel offers it.
///
/// Every field is generated from `mask.add-stroke`'s own declarations — its name, its range, its
/// step and its precision — so the panel names no setting of its own and a key and a nudge move by
/// the same declared amount. **There is no density**: its Lightroom meaning needs a build-up model
/// along one stroke, which would make coverage depend on stamp spacing and therefore on resolution,
/// so it is left out and the [user guide](../../../../docs/user-guide.md) says why rather than the
/// panel implying it exists.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BrushModel {
    pub(crate) fields: Vec<DraftField>,
    pub(crate) erase: bool,
    pub(crate) erase_label: String,
    /// The next stroke is held to the colour under the brush where it begins. It is **not** Auto
    /// Mask: a per-pixel colour test with no notion of an edge, which the label and the guide say.
    pub(crate) limit: bool,
    pub(crate) limit_label: String,
    /// The limit's refine value as the toggle's hint reads it: `refine 50`.
    pub(crate) refine: String,
    /// The erase modifier is held down, so the next stroke erases whatever the toggle says.
    pub(crate) erase_held: bool,
    /// A stroke is on the photograph, so the brush is frozen for the rest of its life.
    pub(crate) locked: bool,
    /// A painted gesture is open and waiting for the pointer.
    pub(crate) armed: bool,
    /// Painting on the open mask is possible: one is open.
    pub(crate) can_add: bool,
    pub(crate) enabled: bool,
}

/// The brush settings and what they can be put down on.
fn brush_model(inputs: &Inputs<'_>, enabled: bool, open: Option<&MaskReport>) -> BrushModel {
    let brush = inputs.mask_panel.brush;
    let painting = inputs
        .mask_draft
        .and_then(MaskDraft::brush)
        .is_some_and(|stroke| stroke.painting());
    let declared = luxforge_core::mask::commands::find(ADD_STROKE);
    let content = content_size(inputs.document);
    let fields = brush
        .values()
        .into_iter()
        .map(|(name, value)| {
            let spec = declared
                .and_then(|command| command.action.parameter(name))
                .and_then(NumberSpec::of);
            let target = TypingTarget::Brush(name.to_owned());
            let (typing, invalid) = if name == SIZE {
                let typing = typed(inputs, &target);
                let invalid = typing
                    .as_deref()
                    .and_then(|text| typed_size(text, content).err());
                (typing, invalid)
            } else {
                typed_field(inputs, target, spec.as_ref())
            };
            DraftField {
                label: luxforge_core::mask::kind_title(name),
                text: match spec {
                    _ if name == SIZE => size_text(value, content),
                    Some(spec) => spec.format(value),
                    None => format!("{value:.4}"),
                },
                step: spec.map_or(0.01, |spec| spec.step),
                name: name.to_owned(),
                value,
                spec,
                unit: declared
                    .and_then(|command| command.action.parameter(name))
                    .and_then(|parameter| parameter.unit.clone()),
                typing,
                invalid,
            }
        })
        .collect();
    BrushModel {
        fields,
        erase: brush.erase,
        erase_label: luxforge_core::mask::kind_title("erase"),
        limit: brush.limit_to_colour,
        limit_label: luxforge_core::mask::kind_title("limit_to_colour"),
        refine: format!("Refine {:.0}", brush.colour_refine),
        erase_held: inputs.mask_panel.erase_held,
        locked: painting,
        armed: inputs
            .mask_draft
            .is_some_and(|draft| draft.brush().is_some()),
        can_add: open.is_some(),
        enabled,
    }
}

/// The one host command every stroke commits through.
const ADD_STROKE: &str = luxforge_core::mask::commands::ADD_STROKE;

/// The mode tokens the host's own `mask.set-component-mode` declares, in declared order. The panel
/// offers exactly these and invents none: a mode a control shows is a mode the command accepts.
fn declared_modes() -> Vec<String> {
    luxforge_core::mask::commands::find("mask.set-component-mode")
        .and_then(|command| command.action.parameter("mode"))
        .and_then(|declared| match &declared.kind {
            luxforge_core::ParameterKind::Enum { options } => Some(options.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The label the host's own control declares for one command's parameter.
fn control_label(action: &str, parameter: &str) -> String {
    crate::state::tools::labelled_control(
        luxforge_core::mask::commands::controls(),
        action,
        parameter,
    )
    .unwrap_or(parameter)
    .to_owned()
}

/// Why one mask cannot move by `step` places in a list of `len`, or `None` when it can.
fn mask_move_reason(
    report: &MaskReport,
    len: usize,
    step: i64,
    refusal: Option<&str>,
) -> Option<String> {
    if let Some(reason) = refusal {
        return Some(reason.to_owned());
    }
    let Ok(target) = u64::try_from(report.index as i64 + step) else {
        return Some(format!("{} is already at the top of the list", report.name));
    };
    (target >= len as u64).then(|| format!("{} is already at the bottom of the list", report.name))
}

/// Why one component cannot move by `step` places, or `None` when it can: the host's own refusal of
/// that reorder, for the modes the listing reports.
fn move_reason(
    report: &MaskReport,
    modes: &[ComponentMode],
    index: usize,
    step: i64,
    refusal: Option<&str>,
) -> Option<String> {
    if let Some(reason) = refusal {
        return Some(reason.to_owned());
    }
    let name = || {
        report
            .components
            .get(index)
            .map_or_else(String::new, |component| component.name.clone())
    };
    let Ok(target) = u64::try_from(index as i64 + step) else {
        return Some(format!("{} is already at the top of the list", name()));
    };
    if target >= modes.len() as u64 {
        return Some(format!("{} is already at the bottom of the list", name()));
    }
    reason(rules::reorder_component(&report.name, modes, index, target))
}

/// One kind's declared geometry fields, which are the host controls whose action is that kind's own
/// patch method. The panel names no field: registering a kind brings its fields with it.
fn kind_fields(inputs: &Inputs<'_>, kind: &str, enabled: bool) -> Vec<ControlModel> {
    let Some(command) = luxforge_core::mask::commands::geometry(
        luxforge_core::mask::commands::GeometryOp::Set,
        kind,
    ) else {
        return Vec::new();
    };
    host_controls(inputs, enabled, |action| action == command.method)
}

/// The text one typed number field holds while it is typed, and why it cannot be read when it
/// cannot: not a number, or outside the range its parameter declares.
fn typed_field(
    inputs: &Inputs<'_>,
    target: TypingTarget,
    spec: Option<&NumberSpec>,
) -> (Option<String>, Option<String>) {
    let Some(text) = typed(inputs, &target) else {
        return (None, None);
    };
    let invalid = match (parse_number(&text), spec) {
        (None, _) => Some("Type a number".to_owned()),
        (Some(value), Some(spec)) if !(spec.min..=spec.max).contains(&value) => Some(format!(
            "Range is {} to {}",
            spec.format(spec.min),
            spec.format(spec.max)
        )),
        _ => None,
    };
    (Some(text), invalid)
}

/// A typed number, accepting the true minus sign the panel writes as well as a hyphen.
pub(crate) fn parse_number(text: &str) -> Option<f64> {
    text.trim()
        .replace('\u{2212}', "-")
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn draft_model(inputs: &Inputs<'_>, enabled: bool) -> Option<MaskDraftModel> {
    let draft: &MaskDraft = inputs.mask_draft?;
    let apply_reason = if let Some(reason) = draft.placement_refusal() {
        Some(reason)
    } else if inputs.gesture_conflicted {
        Some("Changed elsewhere: discard the draft or reapply it".into())
    } else if !enabled {
        inputs.edit_refusal.clone()
    } else if draft.method().is_none() {
        Some(format!(
            "This build cannot draw a {} component",
            draft.kind()
        ))
    } else {
        None
    };
    // The fields the open gesture offers, from the same declarations its commit is validated
    // against: the panel names no field and no step of its own. A painted gesture's fields are its
    // command's, because a brush has no patch method to read them from.
    let patch = if draft.brush().is_some() {
        luxforge_core::mask::commands::find(ADD_STROKE)
    } else {
        luxforge_core::mask::commands::geometry(
            luxforge_core::mask::commands::GeometryOp::Set,
            draft.kind(),
        )
    };
    let fields = draft
        .values()
        .into_iter()
        .map(|(name, value)| {
            let spec = patch
                .and_then(|command| command.action.parameter(name))
                .and_then(NumberSpec::of);
            let (typing, invalid) = typed_field(
                inputs,
                TypingTarget::DraftField(name.to_owned()),
                spec.as_ref(),
            );
            DraftField {
                name: name.to_owned(),
                label: crate::state::tools::labelled_control(
                    luxforge_core::mask::commands::controls(),
                    patch.map(|command| command.method).unwrap_or_default(),
                    name,
                )
                .map(str::to_owned)
                .unwrap_or_else(|| luxforge_core::mask::kind_title(name)),
                text: spec.map_or_else(|| format!("{value:.4}"), |spec| spec.format(value)),
                value,
                step: spec.map_or(0.01, |spec| spec.step),
                typing,
                invalid,
                spec,
                unit: patch
                    .and_then(|command| command.action.parameter(name))
                    .and_then(|parameter| parameter.unit.clone()),
            }
        })
        .collect();
    Some(MaskDraftModel {
        creates: draft.owns_creation(),
        fields,
        title: draft.op.label().to_owned(),
        method: draft.method().unwrap_or_default().to_owned(),
        conflicted: inputs.gesture_conflicted,
        apply_reason,
        painted: draft.brush().is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_core::mask::commands::{StrokeColour, StrokeSettings};

    #[test]
    fn a_stroke_row_reads_its_stored_settings() {
        let content = Some((6000, 4000));
        let add = StrokeSettings {
            erase: false,
            // A stored radius is a grid step, a hair off the number the brush showed.
            size: 0.05999755859375,
            feather: 50.0,
            flow: 100.0,
            colour: None,
        };
        assert_eq!(
            stroke_summary(Some(&add), content),
            "480 px \u{b7} feather 50"
        );
        let erase = StrokeSettings {
            erase: true,
            size: 0.04,
            feather: 30.0,
            flow: 80.0,
            colour: Some(StrokeColour {
                seed: [10, 20, 30],
                refine: 50.0,
            }),
        };
        assert_eq!(
            stroke_summary(Some(&erase), content),
            "erase \u{b7} 320 px \u{b7} feather 30 \u{b7} flow 80 \
             \u{b7} one colour"
        );
        assert_eq!(stroke_summary(None, content), "stroke data missing");
    }

    /// The brush's size is typed as it is shown, a diameter in the photograph's pixels, and the
    /// rail reaches a fine brush and one that covers the frame evenly.
    #[test]
    fn a_brush_size_is_typed_in_pixels_and_its_rail_is_logarithmic() {
        let content = Some((6000, 4000));
        assert_eq!(typed_size("800", content), Ok(0.1));
        assert_eq!(typed_size(" 800 px ", content), Ok(0.1));
        assert_eq!(size_text(0.1, content), "800 px");
        assert_eq!(typed_size("wide", content), Err("Type a number".to_owned()));
        assert_eq!(
            typed_size("0", content),
            Err("Range is 1 to 16000 px".to_owned())
        );
        let (min, max) = SIZE_RAIL;
        assert_eq!(crate::brush::size_fraction(SIZE_RAIL, min), 0.0);
        assert_eq!(crate::brush::size_fraction(SIZE_RAIL, max), 1.0);
        let middle = crate::brush::size_at(SIZE_RAIL, 0.5);
        assert!((middle - (min * max).sqrt()).abs() < 1e-12, "{middle}");
    }
}
