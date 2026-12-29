//! The canvas model: the photograph, the mode strip, the draft bar and the notices over it.
use crate::{
    mask_draft::{MaskDraft, MaskDraftOp},
    state::{
        Inputs, MenuTarget,
        module_layout::{self, LetterClaim, StripMenu},
        number::number_text,
        tools::{PresetChip, applies, canvas_pick, crop_frame, pick_reachable, preset_chips},
    },
};
pub(crate) use luxforge_core::CropGuides;
use luxforge_core::{
    Availability, CanvasInteraction, ComponentMode, ErrorKind, MASK_MODE, ModuleDescriptor,
    POINTER_MODE, PREVIEW_PROGRESS_QUIET, PreviewProgress, Toolset, Zoom,
    mask::commands::MaskListing, preferences::CanvasBackground,
};
use std::time::{Duration, Instant};

/// The shortest render, start to finish, that the bar over the photograph is shown for: a shorter
/// one is over before a bar would tell anyone anything.
pub(crate) const RENDER_BAR_PROJECTED: Duration = Duration::from_secs(1);

/// The bar over the photograph: the preview job whose exact phase it follows, and the finished
/// share of that phase's spatial tiles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RenderBar {
    pub(crate) generation: u64,
    pub(crate) fraction: f32,
}

/// The bar over the photograph after the preview worker reported `progress`, given the bar
/// `shown` before it. A render's exact phase earns the bar when it is projected to take at least
/// [`RENDER_BAR_PROJECTED`]: its time so far over its finished share of the spatial tiles it
/// planned, trusted only once it has run [`PREVIEW_PROGRESS_QUIET`], and a phase that has
/// finished nothing by then is projected long. Once shown the bar stays for that phase, whatever
/// later projections say, until the phase ends, so it never flickers. A phase with no spatial
/// tiles has no truthful extent, and shows none.
pub(crate) fn render_bar(
    progress: Option<PreviewProgress>,
    shown: Option<RenderBar>,
) -> Option<RenderBar> {
    let progress = progress?;
    let fraction = progress.counts.fraction()?;
    let kept = shown.is_some_and(|shown| shown.generation == progress.generation);
    let long = progress.elapsed >= PREVIEW_PROGRESS_QUIET
        && (fraction <= 0.0
            || progress.elapsed.as_secs_f64() / fraction >= RENDER_BAR_PROJECTED.as_secs_f64());
    (kept || long).then_some(RenderBar {
        generation: progress.generation,
        fraction: fraction as f32,
    })
}

/// How long a comparison waits for a picture it needs before the canvas says it is loading: one
/// ready sooner shows no bar, so a quick comparison never flickers.
pub(crate) const COMPARE_LOADING_DELAY: Duration = Duration::from_millis(150);

/// Whether a comparison is waiting for a picture it needs: the After frame a slider waits for
/// before it begins (`after_waits`), or, once comparing, the Original (`original`) not yet the
/// entry presented (`presented`). Before is drawn from the presented frame, so until the Original
/// is presented the comparison is still being prepared. No comparison waits for nothing.
pub(crate) fn comparison_pending(
    after_waits: bool,
    comparing: bool,
    original: Option<&luxforge_core::EntryId>,
    presented: Option<&luxforge_core::EntryId>,
) -> bool {
    after_waits || (comparing && original.is_some() && presented != original)
}

/// When the comparison began waiting, kept from one derivation to the next so the canvas shows
/// its loading bar only once the wait has outlasted [`COMPARE_LOADING_DELAY`], and hides it the
/// moment the wait ends, whether the picture is ready or the comparison was left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CompareLoading {
    since: Option<Instant>,
}

impl CompareLoading {
    /// Follow whether the comparison is pending at `now`: a wait starts its clock once and keeps
    /// it while it lasts; anything else clears it.
    pub(crate) fn observe(&mut self, pending: bool, now: Instant) {
        self.since = match (pending, self.since) {
            (false, _) => None,
            (true, None) => Some(now),
            (true, since) => since,
        };
    }

    /// The bar is shown at `now`: the wait has lasted the delay.
    pub(crate) fn shown(&self, now: Instant) -> bool {
        self.since
            .is_some_and(|since| now.saturating_duration_since(since) >= COMPARE_LOADING_DELAY)
    }

    /// A wait whose bar is not shown yet, so one wake-up after the delay is due to show it.
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.since.is_some() && !self.shown(now)
    }
}

/// How the photograph is sized on the surface. The view never reads the session itself.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum ZoomView {
    #[default]
    Fit,
    Percent(f32),
}

/// What the surface shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PhotoView {
    /// Nothing is open: the invitation to open a photograph, over the empty canvas's art.
    #[default]
    Closed,
    /// A photograph is open but has no picture to show: this line says why.
    Empty(String),
    Plain,
    /// The crop layer's input stage under the draft's frame.
    Draft,
}

/// What a drag on the image does right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SurfaceMode {
    #[default]
    Frame,
    /// Space is held: the drag scrolls the surrounding scrollable.
    Pan,
    /// The Straighten toggle is on: the drag draws a levelling guide.
    Guide,
}

/// One entry of the floating mode strip: the pointer, or a module that declares a canvas
/// interaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModeEntry {
    pub(crate) id: String,
    pub(crate) label: String,
    /// The icon's name in the shared icon vocabulary: the host's own for the pointer and Mask, the
    /// module's declared one for a module's mode. An entry without one shows its label.
    pub(crate) icon: Option<String>,
    pub(crate) shortcut: Option<String>,
    /// Whose the letter the module declares is, when a host entry or an earlier module holds it:
    /// `R is Mask's`. The tool gets no letter rather than a substitute, and its tooltip says this.
    pub(crate) letter_note: Option<String>,
    pub(crate) selected: bool,
    pub(crate) enabled: bool,
}

/// The bar over the top of the canvas while a mode has a draft open. Its Apply and Cancel are the
/// one draft lifecycle's, whichever gesture is open, since a client holds only one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DraftBar {
    /// The crop draft's declared ratio shortcuts, empty for every other gesture.
    pub(crate) crop_ratios: Vec<PresetChip>,
    /// What the crop frame's guides are called, on the crop's own bar.
    pub(crate) guides: Option<&'static str>,
    pub(crate) crop_enabled: bool,
    /// The lead, in the accent: the crop mode's title, or the name of the mask a gesture edits.
    pub(crate) title: String,
    /// What a mask gesture edits, after the lead: its component and that component's mode,
    /// `Radial 1 · Add`. `None` for the crop, whose title already says what it edits.
    pub(crate) subject: Option<String>,
    /// The component kind the subject names.
    pub(crate) kind: Option<&'static str>,
    /// The name of that kind's glyph, from the host's kind table, which the view draws beside the
    /// subject.
    pub(crate) icon: Option<&'static str>,
    /// One line of the draft's own numbers, e.g. `300 × 200 px · 0°`.
    pub(crate) readout: String,
    pub(crate) can_apply: bool,
    pub(crate) conflicted: bool,
    /// Why Apply is refused, when it is; the bar shows it in place of nothing.
    pub(crate) apply_reason: Option<String>,
    /// The gesture commits each stroke on release, so the bar ends it with Done — put the brush
    /// down — rather than with an Apply that would have nothing left to commit.
    pub(crate) done: bool,
    /// The gesture commits on release, so the bar offers only Cancel.
    pub(crate) cancel_only: bool,
}

/// What an open mask gesture is about, in the words the draft bar and the status line both use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GestureNames {
    /// The mask's name, or `New mask` while the gesture will create one: the host names a mask
    /// when it is committed, not before.
    pub(crate) mask: String,
    /// The component's name, or its kind's title while the gesture will add one, for the same
    /// reason: a component's ordinal is spent by the commit that makes it.
    pub(crate) component: String,
    /// The component's mode: the one the gesture will add it with, or the stored one it has.
    pub(crate) mode: &'static str,
}

/// Name what the open gesture edits from the masks the listing holds. A mask or component the
/// listing does not hold yet (a create in flight, a listing a step behind) is named by what the
/// gesture will make rather than left blank.
pub(crate) fn gesture_names(draft: &MaskDraft, listing: Option<&MaskListing>) -> GestureNames {
    let report = draft.mask.as_ref().and_then(|id| {
        listing.and_then(|listing| listing.masks.iter().find(|report| &report.id == id))
    });
    let component = draft.component.as_ref().and_then(|id| {
        report.and_then(|report| {
            report
                .components
                .iter()
                .find(|component| &component.id == id)
        })
    });
    let mode = match (draft.op, component) {
        (MaskDraftOp::Add(mode), _) => mode,
        (_, Some(component)) => component.mode,
        // A mask's first component is always an add, which is what a create makes.
        (MaskDraftOp::Create | MaskDraftOp::Set, None) => ComponentMode::Add,
    };
    GestureNames {
        mask: match (&draft.mask, report) {
            (_, Some(report)) => report.name.clone(),
            (None, None) => MaskDraftOp::Create.label().to_owned(),
            (Some(_), None) => "Mask".to_owned(),
        },
        component: component
            .map(|component| component.name.clone())
            .unwrap_or_else(|| luxforge_core::mask::kind_title(draft.kind())),
        mode: MaskDraftOp::Add(mode).label(),
    }
}

/// A notice's tone: whether it only says what happened, needs a decision, or reports a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeTone {
    Neutral,
    Warning,
    Error,
}

/// A notice's leading icon: the spark for a change another client made, the information mark for
/// a question that warns of nothing (a consent notice), the triangle for the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeIcon {
    Spark,
    Information,
    Triangle,
}

/// What a notice's button does. Every one is an existing operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NoticeAction {
    /// The two decisions a conflicted draft waits for, whichever gesture holds it.
    DiscardGesture,
    ReapplyGesture,
    ReturnCurrent,
    /// Grant exactly the scope the open consent notice names, then retry what was refused.
    AllowConsent,
    /// Record that the person did not allow that scope.
    DenyConsent,
    /// Locate original…: point the open photograph at a file the person chooses (`source.locate`),
    /// then open it again from that file.
    LocateOriginal,
    /// Export anyway: send the export held for its stale frozen patches again, acknowledging
    /// exactly the entry and patches the notice names.
    ExportAnyway,
    /// Let the export held for its stale frozen patches go.
    DismissExport,
    /// Use the numbered objects chosen among a loose stroke's pins.
    UseObjects,
    /// Put a loose stroke's pins or its Nothing found away, as Escape does.
    DismissObjects,
    /// Corrections › Object's Nothing found: Remove the painted area, as Return does.
    RemovePainted,
    /// Install module…: Settings › Modules' system file picker, for a missing or failed external
    /// module the stale preview names.
    InstallModule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Notice {
    pub(crate) tone: NoticeTone,
    pub(crate) icon: NoticeIcon,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) actions: Vec<(String, NoticeAction)>,
}

/// The canvas background the person chose, as the view draws it: each names one of the theme's
/// canvas tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CanvasFill {
    Dark,
    Black,
    Grey,
    /// The active theme's surround.
    #[default]
    Theme,
}

impl From<CanvasBackground> for CanvasFill {
    fn from(background: CanvasBackground) -> Self {
        match background {
            CanvasBackground::Dark => Self::Dark,
            CanvasBackground::Black => Self::Black,
            CanvasBackground::Grey => Self::Grey,
            CanvasBackground::Theme => Self::Theme,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CanvasModel {
    pub(crate) photo: PhotoView,
    pub(crate) zoom: ZoomView,
    pub(crate) scale_factor: f32,
    /// The colour around the photograph, which fills the canvas region, the photo surface outside
    /// the photograph and the compare canvas.
    pub(crate) background: CanvasFill,
    pub(crate) dimensions: Option<(u32, u32)>,
    pub(crate) modes: Vec<ModeEntry>,
    /// The ⋯ menu at the strip's end: every strip tool, on or off, and Customize tools….
    pub(crate) strip_menu: StripMenu,
    pub(crate) thirds: bool,
    /// The guides inside the crop frame, and which way round they are drawn.
    pub(crate) crop_guides: (CropGuides, u8),
    pub(crate) information: Option<super::information::Information>,
    pub(crate) draft_bar: Option<DraftBar>,
    pub(crate) notices: Vec<Notice>,
    /// A module declares a pick and the current state can be edited. The view's whole share of the
    /// work is turning a reported point into a pixel of the raster on screen; the core maps that
    /// to the content stage.
    pub(crate) picking: bool,
    /// The pick is a drag up or down, which moves the slider of the colour under the press.
    pub(crate) drag_pick: bool,
    /// What a drag over the photograph does to the view.
    pub(crate) drag: PhotoDrag,
    pub(crate) surface_mode: SurfaceMode,
    /// Option is held, so a handle scales about the centre.
    pub(crate) option: bool,
    /// Mask mode is active, so the tools panel shows the Masks panel and the canvas draws the
    /// selected mask's handles and overlay.
    pub(crate) masking: bool,
    /// The tools panel shows the Masks panel: Mask mode, or one of the host's picks, which is
    /// entered from that panel and must not hide it.
    pub(crate) mask_panel: bool,
    /// The share of a long render finished, drawn as a bar along the bottom of the photograph
    /// ([`render_bar`]). Only over the plain photograph the reference renderer draws: a crop draft
    /// draws its own stage, and over a GPU frame the exact phase is not the picture, only the
    /// histogram and the reference frame behind it.
    pub(crate) render_bar: Option<f32>,
    /// A comparison has waited longer than [`COMPARE_LOADING_DELAY`] for a picture it needs, drawn
    /// as an indeterminate bar along the top of the photograph ([`CompareLoading`]).
    pub(crate) compare_loading: bool,
    /// Something is open over the canvas — the palette, the Settings sheet, a menu or a
    /// copy-settings sheet — so a press there closes it rather than reaching the photograph, and a
    /// brush's own cursor gives way to the system's ([`super::Workspace::covers_canvas`]) — or Space
    /// is held, which puts the hand there. Set once the whole workspace is derived.
    pub(crate) covered: bool,
}

/// Whether the workspace is on a mask: Mask mode, which the range picker is a sub-state of, so
/// picking from the photograph keeps the Masks panel, the maskable sections and the mask each
/// adjustment is bound to on screen. The tools panel, the sections and the bound mask all read this.
/// A module's pick taken on a mask keeps the panel through the sections' target instead.
pub(crate) fn mask_workspace(mode: &str) -> bool {
    mode == MASK_MODE
}

pub(crate) fn derive(inputs: &Inputs<'_>) -> CanvasModel {
    let editable = inputs.edit_refusal.is_none();
    let drafting = inputs.drafting;
    // Pointer first, then one entry per available module that takes the whole canvas over — a
    // declared crop frame — in registry order, and the view overlays after them. A pick mode is
    // not a canvas takeover: it belongs beside the controls its pick fills, so its module declares
    // a picker control in its own panel and the strip does not list it. Developer modules stay out
    // of the strip unless the run asked for them.
    let mut modes = vec![
        ModeEntry {
            id: POINTER_MODE.into(),
            label: "Pointer".into(),
            icon: Some("pointer".into()),
            shortcut: Some("V".into()),
            letter_note: None,
            selected: inputs.session.workspace.mode == POINTER_MODE,
            enabled: true,
        },
        // Mask is a host mode, not a module's: a mask is a host object in the recipe, so no module
        // declares its canvas and the strip offers it whatever is registered. Its icon is the
        // host's declaration for the same reason.
        ModeEntry {
            id: MASK_MODE.into(),
            label: "Mask".into(),
            icon: Some("mask".into()),
            shortcut: Some("M".into()),
            letter_note: None,
            selected: inputs.session.workspace.mode == MASK_MODE,
            enabled: editable,
        },
    ];
    // The module tools follow Mask in the person's `tools` order: by default a declared brush
    // workspace first, as the Corrections design places it, then the crop frames in registry order.
    // A module the person turned off offers no entry.
    let layout = inputs.layout;
    let shown = |module: &&ModuleDescriptor| {
        module.is_available()
            && applies(module, inputs.document.state.as_ref())
            && (!module.developer || inputs.developer)
            && layout.enabled(&module.id)
    };
    let entry = |module: &ModuleDescriptor, canvas: &CanvasInteraction| {
        let claim = layout.letter(&module.id);
        ModeEntry {
            id: module.id.clone(),
            label: canvas.title().to_owned(),
            icon: canvas.icon().map(str::to_owned),
            shortcut: claim
                .and_then(LetterClaim::held)
                .map(|letter| letter.to_string()),
            letter_note: claim.and_then(LetterClaim::note),
            selected: inputs.session.workspace.mode == module.id,
            enabled: editable,
        }
    };
    let mut tools: Vec<ModeEntry> = inputs
        .modules
        .iter()
        .filter(shown)
        .filter(|module| super::corrections::is_brush_mode(inputs.modules, &module.id))
        .filter_map(|module| Some(entry(module, module.canvas.as_ref()?)))
        .collect();
    tools.extend(inputs.modules.iter().filter(shown).filter_map(|module| {
        match module.canvas.as_ref() {
            Some(canvas @ CanvasInteraction::CropFrame { .. }) => Some(entry(module, canvas)),
            // A declared brush is listed above, after Mask.
            Some(CanvasInteraction::PointPick { .. })
            | Some(CanvasInteraction::SampleApply { .. })
            | Some(CanvasInteraction::DrawLines { .. })
            | Some(CanvasInteraction::AreaPick { .. })
            | Some(CanvasInteraction::BrushMask { .. })
            | None => None,
        }
    }));
    layout.sort(Toolset::Tools, &mut tools, |tool| &tool.id);
    modes.extend(tools);
    let strip_menu = module_layout::strip_menu(
        layout,
        inputs.modules,
        inputs.developer,
        inputs.view_state.menu == Some(MenuTarget::Strip),
        crate::state::settings::manager_on(inputs.settings.flags.as_ref()),
    );
    let photo = photo_view(inputs, drafting);
    CanvasModel {
        photo: photo.clone(),
        zoom: match inputs.session.preview.view.zoom {
            Zoom::Fit => ZoomView::Fit,
            Zoom::Percent { value } => ZoomView::Percent(value),
        },
        scale_factor: inputs.view_state.scale_factor,
        background: inputs.view_state.canvas_background.into(),
        dimensions: inputs.dimensions,
        modes,
        strip_menu,
        thirds: inputs.session.workspace.thirds,
        crop_guides: (
            inputs.session.workspace.crop_guides,
            inputs.session.workspace.crop_guides_turn,
        ),
        information: super::information::derive(inputs),
        draft_bar: draft_bar(inputs),
        notices: notices(inputs),
        // A click on the photograph belongs to the canvas mode that is on screen, so the surface
        // takes picks only while a mode declaring one is active, and only while the module whose
        // mode it is applies to the photo's source kind and a resolved picker names that mode for
        // the photo and target. A host mode belongs to no module and applies to every photo.
        picking: editable
            && canvas_pick(inputs.modules, &inputs.session.workspace.mode).is_some()
            && pick_reachable(
                inputs.modules,
                inputs.document.state.as_ref(),
                inputs.target,
                &inputs.session.workspace.mode,
            ),
        drag_pick: matches!(
            canvas_pick(inputs.modules, &inputs.session.workspace.mode),
            Some(crate::state::tools::CanvasPick::Sample { drag: true, .. })
        ),
        drag: photo_drag(inputs, &photo),
        surface_mode: if inputs.crop_section.space {
            SurfaceMode::Pan
        } else if inputs.crop_section.guide {
            SurfaceMode::Guide
        } else {
            SurfaceMode::Frame
        },
        option: inputs.crop_section.option,
        masking: inputs.session.workspace.mode == MASK_MODE,
        // A pick taken on a mask keeps its Masks panel on screen, bound to that mask.
        mask_panel: mask_workspace(&inputs.session.workspace.mode) || inputs.target.is_some(),
        render_bar: inputs
            .render_bar
            .filter(|_| photo == PhotoView::Plain && inputs.gpu_frame_us.is_none())
            .map(|bar| bar.fraction),
        compare_loading: inputs.compare_loading,
        covered: false,
    }
}

/// What a drag over the photograph does to the view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PhotoDrag {
    /// Every press belongs to what is on the canvas.
    #[default]
    None,
    /// A press nothing on the canvas takes pans.
    Free,
    /// The pan key is held: every press pans, whatever tool is under it.
    Held,
}

/// The drag this state gives the photograph. In the pointer mode no tool takes a press, so a
/// drag pans; in Mask mode and Corrections it does while Space is held. The crop's canvas pans its
/// own stage with Space ([`SurfaceMode::Pan`]), a pick keeps its presses, and so does a comparison,
/// whose divider follows a press anywhere on the photograph.
fn photo_drag(inputs: &Inputs<'_>, photo: &PhotoView) -> PhotoDrag {
    let mode = &inputs.session.workspace.mode;
    if *photo != PhotoView::Plain {
        PhotoDrag::None
    } else if mask_workspace(mode) || super::corrections::is_brush_mode(inputs.modules, mode) {
        if inputs.view_state.pan_held {
            PhotoDrag::Held
        } else {
            PhotoDrag::None
        }
    } else if mode == POINTER_MODE && inputs.document.compare_return.is_none() {
        PhotoDrag::Free
    } else {
        PhotoDrag::None
    }
}

/// What the surface shows when there is no photograph to draw: a photo (this frame or the last
/// one still on the GPU), the crop draft's own frame, or, failing both, a placeholder line. A
/// photograph that is open but whose last render failed says so and names the short reason,
/// rather than asking to open one that already is.
fn photo_view(inputs: &Inputs<'_>, drafting: bool) -> PhotoView {
    if drafting {
        return PhotoView::Draft;
    }
    if inputs.photo && inputs.dimensions.is_some() {
        return PhotoView::Plain;
    }
    if inputs.document.state.is_some()
        && let Some(error) = inputs.render_error
    {
        let reason = render_notice(inputs.modules, inputs.layout, error, true)
            .map(|notice| notice.body)
            .unwrap_or_else(|| error.detail.clone());
        return PhotoView::Empty(format!("Preview unavailable: {reason}"));
    }
    // A photograph of the filmstrip opening with no preview decoded for it yet.
    if let Some(name) = &inputs.develop.switching {
        return PhotoView::Empty(format!("Opening {name}\u{2026}"));
    }
    PhotoView::default()
}

/// What Masks › Object's bar says after its lead: how to pick.
pub(crate) const OBJECT_HINT: &str = "click an object \u{b7} drag loosely to find one";

/// Masks › Object's bar while it picks in Mask mode: `New mask · Object · click an object · drag
/// loosely to find one · Cancel esc`, led by the mask's name once the picks go into one. Each pick
/// commits on its own, so the bar offers only Cancel, which leaves picking.
fn object_draft_bar(inputs: &Inputs<'_>) -> Option<DraftBar> {
    let object = inputs.mask_panel.object.as_ref()?;
    inputs.object_pick?;
    if inputs.session.workspace.mode != MASK_MODE {
        return None;
    }
    let title = object
        .mask
        .as_ref()
        .and_then(|mask| {
            inputs
                .document
                .masks
                .as_ref()?
                .masks
                .iter()
                .find(|report| &report.id == mask)
        })
        .map_or_else(|| "New mask".to_owned(), |report| report.name.clone());
    Some(DraftBar {
        crop_ratios: Vec::new(),
        guides: None,
        crop_enabled: false,
        title,
        subject: Some("Object".into()),
        kind: None,
        icon: luxforge_core::mask::kind_icon("model"),
        readout: OBJECT_HINT.into(),
        can_apply: false,
        conflicted: false,
        apply_reason: None,
        done: false,
        cancel_only: true,
    })
}

/// The bar over the open mask shape gesture or crop draft: its title, its own numbers, and whether
/// Apply can run, which is the app's one release refusal and never a rule of the bar's own.
fn draft_bar(inputs: &Inputs<'_>) -> Option<DraftBar> {
    if let Some(draft) = inputs.mask_draft {
        return Some(mask_draft_bar(inputs, draft));
    }
    if let Some(bar) = object_draft_bar(inputs) {
        return Some(bar);
    }
    // A correction's bar names it in the accent and says what the gesture does; its release
    // commits, so it offers only Cancel.
    if let Some(draft) = &inputs.correction_draft {
        let subject = [draft.verb.as_str(), draft.source.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" \u{b7} ");
        return Some(DraftBar {
            crop_ratios: Vec::new(),
            guides: None,
            crop_enabled: false,
            title: draft.name.clone(),
            subject: Some(subject),
            kind: None,
            icon: None,
            readout: "release commits one entry".into(),
            can_apply: false,
            conflicted: inputs.gesture_conflicted,
            apply_reason: None,
            done: false,
            cancel_only: true,
        });
    }
    let (title, readout) = match inputs.draft {
        Some(draft) => (
            inputs
                .modules
                .iter()
                .find(|module| module.id == inputs.session.workspace.mode)
                .and_then(|module| module.canvas.as_ref())
                .map(CanvasInteraction::title)
                .unwrap_or("Crop")
                .to_owned(),
            match draft.output() {
                Ok(rect) => format!(
                    "{} × {} px · {}°",
                    rect.width,
                    rect.height,
                    number_text((draft.stage.angle * 100.0).round() / 100.0)
                ),
                Err(error) => error.detail.clone(),
            },
        ),
        None => return None,
    };
    Some(DraftBar {
        guides: Some(guides_label(inputs.session.workspace.crop_guides)),
        crop_ratios: crop_frame(inputs.modules)
            .zip(inputs.draft)
            .map(|(frame, draft)| preset_chips(&frame.presets(), &draft.preset))
            .unwrap_or_default(),
        crop_enabled: inputs.edit_refusal.is_none(),
        title,
        subject: None,
        kind: None,
        icon: None,
        readout,
        can_apply: inputs.apply_refusal.is_none(),
        conflicted: inputs.gesture_conflicted,
        apply_reason: inputs.apply_refusal.clone(),
        done: false,
        cancel_only: false,
    })
}

/// The crop frame's guides as its bar names them.
fn guides_label(guides: CropGuides) -> &'static str {
    match guides {
        CropGuides::Thirds => "Thirds",
        CropGuides::GoldenRatio => "Golden ratio",
        CropGuides::Diagonals => "Diagonals",
        CropGuides::Triangles => "Triangles",
        CropGuides::GoldenSpiral => "Spiral",
        CropGuides::Grid => "Grid",
        CropGuides::None => "None",
    }
}

/// The bar over an open mask gesture: the mask in the accent, the component and its mode beside its
/// kind's icon, then the kind's own readout. Every mask gesture ends with Done, because each stroke
/// and each gradient drag commits on its own release; its Apply refusal is not stated, because it
/// offers no Apply.
fn mask_draft_bar(inputs: &Inputs<'_>, draft: &MaskDraft) -> DraftBar {
    let names = gesture_names(draft, inputs.document.masks.as_ref());
    let done = true;
    DraftBar {
        crop_ratios: Vec::new(),
        guides: None,
        crop_enabled: false,
        title: names.mask,
        subject: Some(format!("{} \u{b7} {}", names.component, names.mode)),
        kind: Some(draft.kind()),
        icon: luxforge_core::mask::kind_icon(draft.kind()),
        readout: match draft.brush().filter(|stroke| !stroke.painting()) {
            Some(stroke) => format!(
                "{} \u{b7} {}",
                crate::state::corrections::size_text(
                    stroke.brush.size,
                    crate::state::masks::content_size(inputs.document),
                ),
                draft.readout()
            ),
            None => draft.readout(),
        },
        can_apply: done || inputs.apply_refusal.is_none(),
        conflicted: inputs.gesture_conflicted,
        apply_reason: inputs.apply_refusal.clone().filter(|_| !done),
        done,
        cancel_only: false,
    }
}

/// The cards over the top of the canvas. Each one names its cause and carries only the actions the
/// core allows; a render failure is turned into a notice here rather than in the view, because the
/// mapping from an error kind to a cause is editing knowledge.
fn notices(inputs: &Inputs<'_>) -> Vec<Notice> {
    let mut notices = Vec::new();
    // A capability operation the desktop started was refused for want of consent: the person
    // decides here, and nothing else on screen waits for the answer.
    notices.extend(crate::state::capabilities::consent_notice(inputs));
    // Every gesture's draft conflicts the same way and offers the same two decisions, so there is
    // one notice, naming the gesture that is open. Only one draft exists at a time.
    if inputs.gesture_conflicted
        && let Some(gesture) = inputs.gesture
    {
        let revision = inputs.document.state.as_ref().map(|state| state.revision);
        notices.push(Notice {
            tone: NoticeTone::Warning,
            icon: NoticeIcon::Spark,
            title: "Changed elsewhere".into(),
            body: match revision {
                Some(revision) => format!(
                    "Another client committed revision {revision} while your {gesture} was open. Your {gesture} is kept."
                ),
                None => format!(
                    "Another client committed while your {gesture} was open. Your {gesture} is kept."
                ),
            },
            actions: vec![
                ("Discard draft".into(), NoticeAction::DiscardGesture),
                ("Reapply".into(), NoticeAction::ReapplyGesture),
            ],
        });
    }
    // The Corrections workspace's two notices: an add waiting for a source keeps its stroke and is
    // finished with `⌥`-click or cancelled; a press at the limit was refused before any draft.
    if super::corrections::is_brush_mode(inputs.modules, &inputs.session.workspace.mode) {
        match &inputs.corrections.notice {
            Some(super::corrections::CorrectionNotice::NoSource { reason }) => {
                notices.push(Notice {
                    tone: NoticeTone::Warning,
                    icon: NoticeIcon::Spark,
                    title: "No automatic source fits".into(),
                    body: super::corrections::notice_detail(reason),
                    actions: vec![("Cancel".into(), NoticeAction::DiscardGesture)],
                });
            }
            Some(super::corrections::CorrectionNotice::Limit { text, code }) => {
                notices.push(Notice {
                    tone: NoticeTone::Neutral,
                    icon: NoticeIcon::Triangle,
                    title: text.clone(),
                    body: code.clone(),
                    actions: Vec::new(),
                });
            }
            None => {}
        }
    }
    notices.extend(object_notice(inputs));
    // An export refused for its entry's stale frozen patches waits here for the person's answer:
    // nothing is acknowledged without Export anyway, which acknowledges what this card names.
    if let Some(stale) = inputs.export_held {
        notices.push(stale_export_notice(stale));
    }
    if inputs.draft.is_some() && !super::at_current(inputs.document.state.as_ref(), inputs.session)
    {
        notices.push(Notice {
            tone: NoticeTone::Neutral,
            icon: NoticeIcon::Triangle,
            title: "Draft paused".into(),
            body: "A historical state is shown; return to current to keep editing.".into(),
            actions: vec![("Return to current".into(), NoticeAction::ReturnCurrent)],
        });
    }
    if let Some(error) = inputs.render_error {
        let manager = crate::state::settings::manager_on(inputs.settings.flags.as_ref());
        notices.extend(
            render_notice(
                inputs.modules,
                inputs.layout,
                error,
                inputs.document.state.is_some(),
            )
            .map(|mut notice| {
                // Install module… is the module manager's: off, the notice still names the module.
                if !manager {
                    notice
                        .actions
                        .retain(|(_, action)| *action != NoticeAction::InstallModule);
                }
                notice
            }),
        );
    }
    notices
}

/// What a tool picking objects says over the canvas: `Finding objects…` until the photograph is
/// analysed, the numbered pins' question while a loose stroke found several, and `Nothing found
/// here` while one found none, which Corrections › Object offers to remove as painted.
fn object_notice(inputs: &Inputs<'_>) -> Option<Notice> {
    use crate::object_pick::PickUse;
    let session = inputs.object_pick?;
    let shown = match session.purpose {
        PickUse::Mask => inputs.session.workspace.mode == MASK_MODE,
        PickUse::Object => inputs.remove.chosen && inputs.remove.object,
    };
    if !shown {
        return None;
    }
    if session.finding_objects() {
        return Some(Notice {
            tone: NoticeTone::Neutral,
            icon: NoticeIcon::Information,
            title: crate::object_pick::FINDING_OBJECTS.into(),
            body: "The object under the pointer is outlined once the photo is read.".into(),
            actions: Vec::new(),
        });
    }
    if let Some(pins) = &session.pins {
        let chosen = pins.chosen();
        return Some(Notice {
            tone: NoticeTone::Neutral,
            icon: NoticeIcon::Information,
            title: format!("{} objects found", pins.pins.len()),
            body: "Click the numbers to choose, then press Return.".into(),
            actions: vec![
                (format!("Use {chosen}"), NoticeAction::UseObjects),
                ("Cancel".into(), NoticeAction::DismissObjects),
            ],
        });
    }
    let removes = session.purpose == PickUse::Object;
    session.nothing.as_ref().map(|_| Notice {
        tone: NoticeTone::Neutral,
        icon: NoticeIcon::Triangle,
        title: crate::object_pick::NOTHING_FOUND.into(),
        body: if removes {
            "Remove the painted area as it is, or draw loosely around the object again.".into()
        } else {
            "Click the object, or draw loosely around it again.".into()
        },
        actions: if removes {
            vec![
                (
                    "Remove the painted area \u{21b5}".into(),
                    NoticeAction::RemovePainted,
                ),
                ("Cancel".into(), NoticeAction::DismissObjects),
            ]
        } else {
            vec![("Cancel".into(), NoticeAction::DismissObjects)]
        },
    })
}

/// The card an export held for its stale frozen patches shows: each patch by name with what
/// changed since it was generated, and the two answers.
pub(crate) fn stale_export_notice(stale: &[luxforge_core::StaleCorrection]) -> Notice {
    let mut lines: Vec<String> = stale
        .iter()
        .map(|patch| {
            let changed: Vec<&str> = patch
                .reasons
                .iter()
                .map(|reason| super::corrections::stale_phrase(reason.as_str()))
                .collect();
            format!(
                "{}: {} since it was generated.",
                patch.name,
                changed.join(", ")
            )
        })
        .collect();
    lines.push("Export anyway writes them as they were accepted.".into());
    Notice {
        tone: NoticeTone::Warning,
        icon: NoticeIcon::Triangle,
        title: if stale.len() == 1 {
            "1 out-of-date patch in this export".into()
        } else {
            format!("{} out-of-date patches in this export", stale.len())
        },
        body: lines.join("\n"),
        actions: vec![
            ("Export anyway".into(), NoticeAction::ExportAnyway),
            ("Cancel".into(), NoticeAction::DismissExport),
        ],
    }
}

/// The notice one failed preview produces, when its kind is one the workspace explains. What the
/// failure is comes from its kind and data, never from its message, which is only shown. An
/// original that is not there offers Locate original… while a photograph is `open`.
fn render_notice(
    modules: &[ModuleDescriptor],
    layout: &super::module_layout::EffectiveLayout,
    error: &luxforge_core::Error,
    open: bool,
) -> Option<Notice> {
    let detail = &error.detail;
    // A stack whose provider is missing is reported, never rendered without the effect. A missing
    // or failed external module is named, and Install module… offered: installing a version that
    // loads restores the preview without touching the photo.
    if let Some(effect) = error.unavailable_effect_id() {
        let (body, external) = unavailable_body(modules, layout, effect);
        return Some(Notice {
            tone: NoticeTone::Neutral,
            icon: NoticeIcon::Triangle,
            title: "Preview is out of date".into(),
            body,
            actions: if external {
                vec![("Install module\u{2026}".into(), NoticeAction::InstallModule)]
            } else {
                Vec::new()
            },
        });
    }
    match error.kind {
        // The notice names the cause and offers to point the photograph at its original's new
        // place: the same Locate as Missing originals' rows.
        ErrorKind::SourceUnavailable | ErrorKind::FileAccess => Some(Notice {
            tone: NoticeTone::Error,
            icon: NoticeIcon::Triangle,
            title: "Original not found".into(),
            body: detail.to_owned(),
            actions: if open {
                vec![(
                    "Locate original\u{2026}".into(),
                    NoticeAction::LocateOriginal,
                )]
            } else {
                Vec::new()
            },
        }),
        ErrorKind::ResourceLimit => Some(Notice {
            tone: NoticeTone::Error,
            icon: NoticeIcon::Triangle,
            title: "Rendering limit".into(),
            body: detail.to_owned(),
            actions: Vec::new(),
        }),
        _ => None,
    }
}

/// The module that provides the effect the failure names, reported by title and reason, and
/// whether it is an external module, which Install module… can restore. The effect identity is the
/// fallback, so a layer whose provider was never registered is still named: an external module's
/// effect as its module, *not installed*, or *didn't load* when this launch read it and did not
/// register it.
fn unavailable_body(
    modules: &[ModuleDescriptor],
    layout: &super::module_layout::EffectiveLayout,
    effect: &str,
) -> (String, bool) {
    use luxforge_core::module_layout::ModuleOrigin;
    const KEPT: &str = "This photo keeps its edit, but can't be previewed or exported with it \
         until a version that loads is installed.";
    let module = modules
        .iter()
        .find(|module| module.effects.iter().any(|known| known.id == effect));
    match module {
        Some(module) => {
            let external = layout.origin(&module.id) != ModuleOrigin::BuiltIn;
            let body = match &module.availability {
                Availability::Unavailable { reason } if external => {
                    format!("{} didn't load: {reason}. {KEPT}", module.title)
                }
                Availability::Unavailable { reason } => {
                    format!("{} is unavailable: {reason}", module.title)
                }
                Availability::Available => format!("{} did not provide this layer", module.title),
            };
            (body, external)
        }
        None => {
            let id = super::external_modules::missing_module(effect);
            match layout.failure(id) {
                Some((title, reason)) => (format!("{title} didn't load: {reason}. {KEPT}"), true),
                None if id != effect => (format!("{id} is not installed. {KEPT}"), true),
                None => (format!("No registered module provides {effect}"), false),
            }
        }
    }
}

#[cfg(test)]
mod compare_loading_tests {
    use super::*;
    use luxforge_core::EntryId;

    /// A comparison waits for the After frame it begins over, or for the Original to be the
    /// presented entry; once the Original is presented, or with no comparison, nothing waits.
    #[test]
    fn a_comparison_is_pending_until_the_original_is_presented() {
        let (original, edited) = (EntryId::new(), EntryId::new());
        assert!(comparison_pending(true, false, None, None), "After's frame");
        assert!(comparison_pending(
            false,
            true,
            Some(&original),
            Some(&edited)
        ));
        assert!(!comparison_pending(
            false,
            true,
            Some(&original),
            Some(&original)
        ));
        assert!(!comparison_pending(
            false,
            false,
            Some(&original),
            Some(&edited)
        ));
        assert!(
            !comparison_pending(false, true, None, Some(&edited)),
            "no Original to wait for"
        );
    }

    /// Pending shows the bar only once the delay has passed; ready hides it at once; and a
    /// comparison left while waiting hides it too, and a new wait starts its own clock.
    #[test]
    fn the_bar_shows_after_the_delay_and_hides_when_ready_or_cancelled() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut loading = CompareLoading::default();
        loading.observe(false, at(0));
        assert!(
            !loading.shown(at(1_000)) && !loading.due(at(1_000)),
            "nothing waits"
        );

        loading.observe(true, at(0));
        assert!(!loading.shown(at(0)) && loading.due(at(0)));
        loading.observe(true, at(100));
        assert!(!loading.shown(at(149)), "a quick comparison never shows it");
        assert!(loading.shown(at(150)) && !loading.due(at(150)));
        loading.observe(true, at(400));
        assert!(
            loading.shown(at(400)),
            "the clock is kept while the wait lasts"
        );

        // The picture is ready.
        loading.observe(false, at(500));
        assert!(!loading.shown(at(500)) && !loading.due(at(500)));

        // A new wait starts its own clock; leaving the comparison ends it before it shows.
        loading.observe(true, at(600));
        assert!(!loading.shown(at(700)));
        loading.observe(false, at(700));
        assert!(!loading.shown(at(2_000)) && !loading.due(at(2_000)));
    }
}

#[cfg(test)]
mod render_bar_tests {
    use super::*;
    use luxforge_core::ProgressCounts;

    fn reading(generation: u64, elapsed_ms: u64, done: u64, planned: u64) -> PreviewProgress {
        PreviewProgress {
            generation,
            elapsed: Duration::from_millis(elapsed_ms),
            counts: ProgressCounts { done, planned },
        }
    }

    /// The bar is earned by a projection of at least a second, made only once the phase has run
    /// the quiet interval; a phase with nothing planned never earns it.
    #[test]
    fn a_render_earns_the_bar_when_it_is_projected_to_take_a_second() {
        let quiet = PREVIEW_PROGRESS_QUIET.as_millis() as u64;
        assert_eq!(render_bar(None, None), None, "nothing renders");
        assert_eq!(
            render_bar(Some(reading(1, 5_000, 0, 0)), None),
            None,
            "no spatial tiles: no truthful extent"
        );
        assert_eq!(
            render_bar(Some(reading(1, quiet - 1, 0, 100)), None),
            None,
            "too early to project"
        );
        assert_eq!(
            render_bar(Some(reading(1, quiet, 0, 100)), None),
            Some(RenderBar {
                generation: 1,
                fraction: 0.0
            }),
            "no batch finished by the quiet interval is projected long"
        );
        // 300 ms for 20% projects 1.5 s; 300 ms for 50% projects 0.6 s.
        assert_eq!(
            render_bar(Some(reading(1, 300, 20, 100)), None),
            Some(RenderBar {
                generation: 1,
                fraction: 0.2
            })
        );
        assert_eq!(render_bar(Some(reading(1, 300, 50, 100)), None), None);
        // Exactly a second is enough.
        assert!(render_bar(Some(reading(1, 500, 50, 100)), None).is_some());
    }

    /// Once shown, the bar follows its phase to the end even when a later reading projects less
    /// than a second, and it goes with the phase; a newer phase earns its own.
    #[test]
    fn the_bar_stays_with_its_phase_until_the_phase_ends() {
        let shown = render_bar(Some(reading(7, 300, 10, 100)), None);
        assert!(shown.is_some());
        // The rest ran quickly: 400 ms for 90% projects 0.44 s, and the bar stays.
        assert_eq!(
            render_bar(Some(reading(7, 400, 90, 100)), shown),
            Some(RenderBar {
                generation: 7,
                fraction: 0.9
            })
        );
        assert_eq!(render_bar(None, shown), None, "the phase ended");
        assert_eq!(
            render_bar(Some(reading(8, 300, 60, 100)), shown),
            None,
            "a newer, short phase does not inherit it"
        );
    }
}
