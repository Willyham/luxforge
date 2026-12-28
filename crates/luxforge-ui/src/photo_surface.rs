//! The photograph's own surface: a shader primitive that owns its textures and writes the frames it
//! draws into them during the same frame that draws them.
//!
//! Everything the canvas shows of the picture is drawn here, in one primitive: the displayed frame —
//! the photograph, or the crop layer's input stage while a crop draft shows it — and the bounded
//! overlays laid over the photograph, the clipping overlay and a mask's coverage. Each is a
//! [`Frame`], and each has its own texture in the one pipeline. The interaction canvases (the crop
//! frame and its handles, a mask's handles and strokes) stay canvases stacked above.
//!
//! The toolkit's image widget reaches the GPU through an allocation round trip: the desktop hands
//! the runtime a handle, the runtime answers with an allocation on a later turn of the event loop,
//! and only then can the view draw it. That answer costs one runtime hop — about one display frame
//! on the owner's Mac — on every frame and every overlay, which is exactly the hop the
//! instant-preview design removes
//! ([docs/design/instant-preview.md](../../../docs/design/instant-preview.md), "One frame per
//! hop"). Here a frame is plain data the view borrows: `prepare` writes it into the pipeline's own
//! texture just before `draw` samples that texture, so a frame reaches the screen in the redraw that
//! follows the update that handed it over and nothing waits on the runtime.
//!
//! Bytes are reproduced exactly as the toolkit's image widget reproduces them, because every choice
//! that touches a byte is the toolkit's own:
//!
//! - **Format.** The toolkit stores image pixels in an `Rgba8UnormSrgb` atlas when it gamma
//!   corrects, and it gamma corrects exactly when it picked an sRGB surface format. So every
//!   texture here is `Rgba8UnormSrgb` when the target format is sRGB and `Rgba8Unorm` when it is
//!   not: the hardware decodes a texel to linear on the sample and encodes it back on the write,
//!   which is the identity on an opaque texel drawn one-to-one.
//! - **Filtering.** The photograph and the crop stage are sampled with a linear sampler clamped to
//!   the edge, the image widget's `FilterMethod::Linear` default. The overlays are cell grids and
//!   are sampled with the nearest texel, which is how they were drawn as images. The linear
//!   sampler also filters between mip levels, which only a photograph drawn under half its size
//!   has: see [`mips`].
//! - **Blending.** The image pipeline's own blend state, so an overlay's translucent cells and the
//!   crop stage's dimmed part composite exactly as the image widget composited them; a photograph's
//!   raster is opaque, where that blend is the identity. The image shader applies an opacity by
//!   scaling the sampled alpha, and so does this one.
//! - **Geometry.** The photograph's rectangle is computed with [`iced::ContentFit`] and centred
//!   exactly as `iced_widget::image::drawing_bounds` computes it, then snapped to the physical
//!   pixel grid in the vertex shader with WGSL's own `round`, which is what the image shader does
//!   with `snap: true`. It is sized by the exact stage the photograph shows when the caller gives
//!   one, so a display proxy lands on the exact render's pixels rather than its own rounded
//!   ratio's. The overlays are drawn into that same snapped rectangle, so they can never
//!   drift from the picture they describe. The crop stage is placed where the crop canvas puts it,
//!   unsnapped as the canvas drew it, and turned about its own centre by the draft angle.
//!
//! Two GPU limits bound what one primitive may do, and both are the device's limits rather than the
//! GPU's: Iced asks wgpu for its default limits, so on the owner's Mac a texture and a render pass
//! viewport may be at most 8192 px a side, and a viewport may start no further than twice that
//! from the frame's origin.
//!
//! - **The viewport.** The renderer sets the render pass's viewport to the rectangle a primitive is
//!   drawn with. At a percentage zoom the widget is the photograph's whole displayed box inside a
//!   scrollable, which for a 24 MP photograph at 800% is 48000 physical pixels wide, so the widget
//!   draws its primitive with the intersection of its bounds and the viewport it is given — never
//!   larger than the window — and the primitive carries the picture's rectangle relative to that
//!   intersection's origin. The scrollable translates the intersection when it draws, the relative
//!   rectangle moves with it, and the rasterizer clips whatever of the picture lies outside it. At
//!   Fit the whole widget is visible and the intersection is its bounds.
//! - **The texture.** A frame wider or taller than the limit — a 60 MP photograph or crop stage is
//!   9504 or 10000 pixels wide — is held in a grid of tiles, each its own texture within the limit
//!   and drawn as its own quad. Every tile's quad is cut from the same destination, and a turned
//!   stage turns every corner about that destination's centre, so the tiles meet without a gap at
//!   any angle; each texture carries one extra pixel on every side that has a neighbour, so the
//!   linear filter reads across a seam exactly as it reads inside one texture. A frame within the
//!   limit — every display proxy, every overlay, and every exact render up to 8192 pixels a side,
//!   about 45 MP at 3:2 — is one tile, which is the single texture it would otherwise be.
//!
//! Surfaces: Iced keeps one pipeline per primitive type, shared by every photo surface on screen, so
//! the pipeline keys its textures by the [`SurfaceId`] each primitive carries. Every surface has
//! its own slots and uniforms, so two surfaces drawn in one frame neither overwrite each other's
//! textures nor re-upload an unchanged frame. A surface that a frame did not draw is
//! no longer shown: Iced's end-of-frame `trim` releases its slots by id, and the same id drawn
//! again later starts with empty slots.
//!
//! Memory: one full photograph slot per surface. It reserves a bounded size bucket so a refit can
//! reuse its texture; only the active rectangle is written and sampled. A surface's full
//! replacement may overlap one retiring full allocation of its own, each capped at 512 MiB. The
//! ceiling behind those caps — 1 GiB of full allocations, resident or retiring — is one budget
//! shared by every surface: a second surface draws from it rather than doubling it, and an
//! allocation that would pass it is deferred, leaving every surface's current picture in place,
//! until a retirement or a released surface makes room. The mip levels of a photograph drawn under
//! half its size ([`mips`]) are part of the slot that holds them, a third more than its base, and
//! counted with it. The crop stage and overlays have separate textures outside that budget. The
//! crop stage's is reserved at exactly its frame's size: the display-size proxy a draft shows at
//! Fit, and a full-size exact stage only at a percentage zoom that needs one, never kept for the
//! proxy after it. The pixels are borrowed from desktop frames, and uploads read their rows
//! directly from those buffers.
//!
//! The GPU stage ([`gpu_preview`]) gives a whole-frame photograph one more slot: a held
//! `rgba16float` boundary, the output its programs write and the buffers they read, all charged to
//! the separate GPU-preview budget and retired through the same worker. While a surface is handed
//! a GPU plan it draws that output in place of its frame, and its frame stays the fallback. When a
//! settle hands it the CPU frame with a [`Dissolve`] instead, it dissolves from the GPU output it
//! last drew to that frame, asking for redraws only while the dissolve runs.

mod mips;
mod overview;

pub use mips::admissible as mips_admissible;
pub use overview::{
    OVERVIEW_GPU_BUDGET, OverviewFigures, OverviewImage, OverviewShown, OverviewSurface,
    OverviewUpload, OverviewWant, overview_image,
};

use iced::{
    ContentFit, Element, Event, Length, Point, Rectangle, Size, Vector,
    advanced::{Clipboard, Layout, Shell, Widget, layout, mouse, renderer, widget::Tree},
    widget::shader::{self, Viewport},
    window,
};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock,
    atomic::{AtomicU8, AtomicU64, Ordering},
};
use std::time::Instant;

pub mod gpu_preview;
pub use gpu_preview::{
    AxisCoverage, BoundaryFormat, ClipMarks, CountsOutcome, Coverage, CoverageComponent,
    CoverageMode, DISSOLVE_DURATION, Derivation, Dissolve, DrawingPath, DrawnDissolve,
    EvaluationFigures, GPU_PREVIEW_BUDGET, GpuBoundary, GpuChange, GpuFallback, GpuPlan,
    GpuProgram, GpuRegion, GpuRest, GpuSource, GpuStageState, GpuStep, GpuTail, GpuWarm,
    MaskedColour, OutputEncoding, PIPELINE_CACHE, PRELUDE, PositionMap, REST_TILES_PER_FRAME,
    REST_VIEW_PIXELS, Reduction, RestFigures, RestLightSweep, RestReduction, RestStages, RestSweep,
    SourceFigures, SourceKind, TexelMap, TickCounts, WarmUpFigures, install_output_encoding,
    output_encoding, refuse_gpu_stage, validate_step,
};

/// Which photo surface a primitive draws. The pipeline keeps one set of textures per id, so two
/// surfaces on screen at once must carry different ids, and a surface keeps its textures — and an
/// unchanged frame is not uploaded again — only while every frame draws it with the same id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceId(u64);

impl SurfaceId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// What one [`PhotoPipeline`] counts of its own texture work, shared with its retirement worker.
struct SurfaceFigures {
    /// How many photograph frames the pipeline has written into its texture. Diagnostics only: an
    /// evidence run records it beside each captured frame, which is how a run proves that
    /// redrawing an unchanged photograph — at any zoom, however often the view is rebuilt — writes
    /// nothing. The crop stage and the overlays have textures of their own and are not counted.
    writes: AtomicU64,
    upload_bytes: AtomicU64,
    /// How many mip chains the pipeline has generated.
    mip_generations: AtomicU64,
    diagnostics: Mutex<SurfaceDiagnostics>,
    /// Only surfaces still drawn by the pipeline; trim removes a closed surface's identity.
    draws: Mutex<HashMap<SurfaceId, SurfaceDiagnostics>>,
    /// The clock of the GPU frame each surface drew last, read live: the queue reports a pass
    /// complete after the draw that drew it.
    clocks: Mutex<HashMap<SurfaceId, Arc<gpu_preview::PassClock>>>,
    /// The GPU-preview budget and what is charged to it, which its retirements discharge.
    signals: Arc<luxforge_gpu::Signals>,
    /// The histogram and clipping counts each surface's GPU stage last took, read live
    /// ([`surface_counts`]): a readback completes on the retirement worker's poll, between draws.
    counts: Mutex<HashMap<SurfaceId, HeldCounts>>,
}

impl Default for SurfaceFigures {
    fn default() -> Self {
        Self {
            writes: AtomicU64::default(),
            upload_bytes: AtomicU64::default(),
            mip_generations: AtomicU64::default(),
            diagnostics: Mutex::default(),
            draws: Mutex::default(),
            clocks: Mutex::default(),
            counts: Mutex::default(),
            signals: Arc::new(luxforge_gpu::Signals::new(wake_surface)),
        }
    }
}

/// The counts a surface last took: its picture at rest's, by version, and its gesture's last
/// tick's, by boundary and revision.
#[derive(Clone, Debug, Default)]
struct HeldCounts {
    rest: Option<(u64, gpu_preview::RestCounts)>,
    tick: Option<gpu_preview::TickCounted>,
}

/// The histogram and clipping counts a surface's GPU stage took (`docs/design/gpu-first.md`, stage
/// 2), as [`surface_counts`] reads them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceCounts {
    /// The last picture at rest's version and its tiles' counts, the whole output stage's
    /// ([`PhotoSurface::gpu_rest`]).
    pub rest: Option<(u64, CountsOutcome)>,
    /// The last gesture tick counted: the counts of the frame it drew, the frame on screen in
    /// motion.
    pub tick: Option<TickCounts>,
}

/// The counts `surface`'s GPU stage last took, read now and without a wait: a readback still on
/// its way answers [`CountsOutcome::Counting`], and its arrival wakes the desktop.
pub fn surface_counts(surface: SurfaceId) -> SurfaceCounts {
    let held = process_figures()
        .counts
        .lock()
        .expect("surface counts lock")
        .get(&surface)
        .cloned()
        .unwrap_or_default();
    SurfaceCounts {
        rest: held
            .rest
            .map(|(version, counts)| (version, counts.outcome())),
        tick: held.tick.as_ref().map(gpu_preview::TickCounted::read),
    }
}

impl std::ops::Deref for SurfaceFigures {
    type Target = luxforge_gpu::Signals;
    fn deref(&self) -> &Self::Target {
        &self.signals
    }
}

impl SurfaceFigures {
    fn diagnostics(&self) -> MutexGuard<'_, SurfaceDiagnostics> {
        self.diagnostics.lock().expect("surface diagnostics lock")
    }

    fn diagnostics_for(&self, surface: SurfaceId) -> SurfaceDiagnostics {
        let mut overall = *self.diagnostics();
        let gpu = self.signals.diagnostics();
        overall.gpu_source = gpu.gpu_source;
        overall.gpu_source_refused = gpu.gpu_source_refused;
        overall.gpu_window = gpu.gpu_window;
        overall.gpu_window_refused = gpu.gpu_window_refused;
        overall.gpu_retirement_failures += gpu.gpu_retirement_failures;
        drop(gpu);
        let draws = self.draws.lock().expect("surface draw identities lock");
        let drawn = draws.get(&surface).copied().unwrap_or_default();
        overall.drawn_content = drawn.drawn_content;
        overall.drawn_full_version = drawn.drawn_full_version;
        overall.drawn_full_version_frame = drawn.drawn_full_version_frame;
        overall.drawn_clipping_version = drawn.drawn_clipping_version;
        overall.drawn_photo_blank = drawn.drawn_photo_blank;
        overall.drawn_photo_uncovered = drawn.drawn_photo_uncovered;
        overall.drawn_gpu_lapse = drawn.drawn_gpu_lapse;
        overall.drawn_stale_photo = drawn.drawn_stale_photo;
        overall.drawn_fallback_content = drawn.drawn_fallback_content;
        overall.drawn_path = drawn.drawn_path;
        overall.gpu_fallback = drawn.gpu_fallback;
        overall.drawn_gpu_boundary = drawn.drawn_gpu_boundary;
        overall.drawn_gpu_tag = drawn.drawn_gpu_tag;
        overall.gpu_ready_boundary = drawn.gpu_ready_boundary;
        overall.gpu_evaluated_serial = drawn.gpu_evaluated_serial;
        overall.gpu_preview_frame_us = drawn.gpu_preview_frame_us;
        overall.gpu_evaluation = drawn.gpu_evaluation;
        overall.drawn_dissolve = drawn.drawn_dissolve;
        overall.drawn_rest = drawn.drawn_rest;
        overall.drawn_backdrop = drawn.drawn_backdrop;
        overall.drawn_rest_dissolve = drawn.drawn_rest_dissolve;
        overall.gpu_rest = drawn.gpu_rest;
        overall.gpu_overview = drawn.gpu_overview;
        overall.drawn_clipping_marks = drawn.drawn_clipping_marks;
        overall.first_drawn = drawn.first_drawn;
        overall.view_drawn = drawn.view_drawn;
        // Read live: a lost device's callback changes it between draws.
        overall.gpu_stage = self.preview.stage_state();
        // Read live, as the budget is: the queue reports the drawn GPU frame's pass complete at a
        // later submit or poll.
        overall.gpu_preview_pass = self
            .clocks
            .lock()
            .expect("surface pass clocks lock")
            .get(&surface)
            .and_then(|clock| clock.own());
        overall.gpu_preview_done_us = self
            .clocks
            .lock()
            .expect("surface pass clocks lock")
            .get(&surface)
            .and_then(|clock| clock.figure());
        // Read live: a retirement discharges the budget on the worker, between draws.
        overall.gpu_preview_budget_bytes = self.preview.budget();
        overall.gpu_preview_in_use_bytes = self.preview.in_use();
        overall.gpu_preview_scratch_bytes = self.preview.scratch();
        overall.gpu_preview_overview_bytes = self.preview.overview();
        overall.gpu_preview_peak_bytes = self.preview.peak();
        overall.gpu_preview_passes = self.preview.passes();
        overall.gpu_preview_spatial_passes = self.preview.spatial_passes();
        overall.gpu_preview_staged_bytes = self.preview.staged();
        overall.gpu_source_derived = self.preview.derived();
        overall.gpu_preview_compiles = self.preview.compiles();
        (
            overall.gpu_preview_compiled,
            overall.gpu_preview_compile_max_us,
            overall.gpu_preview_compile_last_us,
        ) = self.preview.compile_us();
        (
            overall.gpu_preview_compile_pending,
            overall.gpu_preview_warmed,
        ) = self.preview.compile_pending();
        overall.gpu_warm_up = self.preview.warm_up();
        overall
    }
}

/// The figures of the pipeline Iced creates for the application, which the free functions below
/// read. They are process-wide because the desktop has no handle on that pipeline: Iced keeps one
/// per renderer in its own storage, shared by every photo surface on screen. A pipeline a test
/// builds counts into figures of its own ([`PhotoPipeline::with_stage`]).
static PROCESS_FIGURES: OnceLock<Arc<SurfaceFigures>> = OnceLock::new();

fn process_figures() -> &'static Arc<SurfaceFigures> {
    PROCESS_FIGURES.get_or_init(Arc::default)
}

type SurfaceWaker = Arc<dyn Fn() + Send + Sync>;

static RETIREMENT_WAKER: OnceLock<Mutex<Option<SurfaceWaker>>> = OnceLock::new();

/// One full-photo allocation's cap.
const FULL_BUDGET: u64 = luxforge_gpu::FULL_OUTPUT_BUCKET_BUDGET;
/// Every surface's full allocations, resident and retiring: the owner's provisional one current
/// and one retiring allocation, shared by all surfaces rather than granted to each.
const FULL_CEILING: u64 = 2 * FULL_BUDGET;

/// What the shared budget says about a new allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    Admit,
    /// Wait for a retirement or a released surface; the surface keeps drawing what it has.
    Defer,
    /// Larger than one allocation may ever be.
    Reject,
}

/// Whether a surface may replace its full allocation with one of `bytes`. `own_current` is the
/// allocation it would retire, `own_retiring` how many of its own are still retiring, and
/// `elsewhere` every other surface's resident full bytes plus every retiring full allocation.
/// With one surface this is the rule it always had: at most its current and one retiring
/// allocation, each within 512 MiB.
fn full_admission(bytes: u64, own_current: u64, own_retiring: u64, elsewhere: u64) -> Admission {
    if bytes > FULL_BUDGET {
        Admission::Reject
    } else if own_retiring > 0 || elsewhere + own_current + bytes > FULL_CEILING {
        Admission::Defer
    } else {
        Admission::Admit
    }
}

/// Register the desktop's existing buffered wake channel for deferred GPU texture admission.
/// The callback may run on any thread; it should only enqueue a wake, never touch UI state.
pub fn set_surface_waker(waker: Arc<dyn Fn() + Send + Sync>) {
    *RETIREMENT_WAKER
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("surface waker lock") = Some(waker);
}

/// Whether a redraw must remain subscribed to the surface's GPU retirement wake.
pub fn surface_retirement_pending() -> bool {
    process_figures().retirement_pending.load(Ordering::Acquire) != 0
}

/// Whether the GPU stage of the pipeline Iced creates for the photo surfaces can draw at all, read
/// live and without the rest of [`surface_diagnostics`]: `Unchecked` until the first photograph is
/// drawn, which creates the pipeline, and the stage's own wake tells the desktop when that answer
/// comes or changes ([`GpuStageState`]).
pub fn gpu_stage() -> GpuStageState {
    process_figures().preview.stage_state()
}

/// Whether every program each of `plans` draws with is compiled and ready in the GPU stage's cache,
/// so a frame of them draws at once: what decides whether an open's first picture is the GPU's
/// (`docs/design/gpu-preview.md`, "Warming at launch and open"). `false` before the first
/// photograph's surface has created the stage. Asks for no compile; read live, under the cache's
/// lock.
pub fn gpu_programs_ready<'a>(plans: impl IntoIterator<Item = &'a GpuPlan>) -> bool {
    let preview = &process_figures().preview;
    plans.into_iter().all(|plan| preview.programs_ready(plan))
}

/// The compile thread's warm-up running, or its last ([`WarmUpFigures`]), read live: one lock, no
/// other diagnostic, so the desktop can follow it after every message.
pub fn gpu_warm_up() -> Option<WarmUpFigures> {
    process_figures().preview.warm_up()
}

/// The frame a surface draws now, and when the surface first drew it: what evidence times an input
/// to the draw of the frame that carries it by ([`SurfaceDiagnostics::first_drawn`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FirstDrawn {
    pub path: DrawingPath,
    /// The CPU frame's picture: the full photograph's version. `None` on the GPU path.
    pub picture: Option<u64>,
    /// The GPU path's boundary version and its plan's tag, the draft revision it was drawn for.
    pub boundary: Option<u64>,
    pub tag: Option<u64>,
    /// When the draw that first drew it was encoded: before the frame is submitted and presented,
    /// so not display scanout.
    pub at: Instant,
    /// A plan's output: what the evaluation in the frame that first drew it did — refits, rebinds,
    /// links run, lights — which a tick's latency is attributed by. `None` for a CPU frame and a
    /// picture at rest.
    pub evaluation: Option<gpu_preview::EvaluationFigures>,
}

/// Where a surface draws its picture now, and when the surface first drew it there: what evidence
/// times a pan to the draw that shows it by ([`SurfaceDiagnostics::view_drawn`]). A pan that
/// scrolls a picture already on the surface draws no new frame, so [`FirstDrawn`] does not mark it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewDrawn {
    /// The picture's point at the top-left of its visible part, in logical pixels, rounded: a
    /// percentage view's scroll offset, its pan, on an axis where the picture is larger than the
    /// view; zero or negative where it sits inside the view.
    pub origin: [i32; 2],
    /// When the draw that first drew the picture there was encoded: not display scanout.
    pub at: Instant,
}

impl ViewDrawn {
    /// The stamp of a draw placing its picture at `offset` from the visible part's origin: the
    /// previous stamp kept while the picture stays where it was, a new one at `now` once it moves.
    fn stamp(previous: Option<Self>, offset: Vector, now: impl FnOnce() -> Instant) -> Self {
        let origin = [(-offset.x).round() as i32, (-offset.y).round() as i32];
        previous
            .filter(|drawn| drawn.origin == origin)
            .unwrap_or_else(|| Self { origin, at: now() })
    }
}

/// A snapshot of actual texture work and draw encoding, distinct from desktop frame adoption.
/// Residency includes textures whose GPU submission has not yet retired. Overlay textures and
/// backend-owned upload staging are outside these photograph-slot byte counts. Counts and
/// resident bytes cover every surface; [`surface_diagnostics`] returns the requested surface's
/// own drawn identity, so a second comparison image cannot overwrite the first one's evidence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceDiagnostics {
    pub photo_writes: u64,
    pub upload_bytes: u64,
    pub full_resident_bytes: u64,
    /// The part of `full_resident_bytes` that is mip levels beyond the first: a photograph drawn
    /// under half its size has them, in the slot that holds it.
    pub mip_resident_bytes: u64,
    /// How many mip chains have been generated: once per photograph written while drawn that small.
    pub mip_generations: u64,
    /// The crop draft's input-stage texture: a display-size proxy's at Fit, the exact stage's only
    /// at a percentage zoom that needs it, and nothing once the draft ends.
    pub stage_resident_bytes: u64,
    pub retiring_bytes: u64,
    pub deferred_uploads: u64,
    pub rejected_full_uploads: u64,
    pub gpu_retirement_failures: u64,
    /// A photo primitive was encoded with no drawable photograph.
    pub blank_photo_draws: u64,
    /// A previous coherent photograph was encoded while the requested one awaits admission.
    pub stale_photo_draws: u64,
    /// A percentage view's photograph was drawn short of the part of it the view shows, the canvas
    /// showing through the rest: a region's frame placed where an earlier view put it.
    pub uncovered_photo_draws: u64,
    /// A surface whose last draw drew the GPU's picture, still handed a plan it draws unheld or a
    /// picture at rest, drew the CPU frame or nothing instead, with no dissolve: the GPU's picture
    /// lapsed for that frame.
    pub gpu_lapsed_draws: u64,
    /// A percentage view drew its backdrop ([`Self::drawn_backdrop`]).
    pub backdrop_draws: u64,
    pub drawn_frames: u64,
    pub drawn_photo_blank: bool,
    pub drawn_photo_uncovered: bool,
    pub drawn_gpu_lapse: bool,
    pub drawn_stale_photo: bool,
    /// Actual previous content when `drawn_stale_photo` is true. `drawn_content` then stays None,
    /// so a consumer cannot mistake a fallback picture for the requested version.
    pub drawn_fallback_content: Option<u64>,
    pub drawn_content: Option<u64>,
    pub drawn_full_version: Option<u64>,
    /// `drawn_frames` as it stood after the draw that first drew `drawn_full_version`: which frame
    /// a photograph handed to the surface first reached the screen in, however late it is read.
    pub drawn_full_version_frame: u64,
    /// Clipping frame whose draw call was encoded with the photograph, if any.
    pub drawn_clipping_version: Option<u64>,
    /// Which path drew the last photograph: the GPU stage's output in place of the CPU frame, or
    /// the CPU frame, alone or over a dissolving GPU frame. `None` when none was drawn.
    pub drawn_path: Option<DrawingPath>,
    /// Why the last draw that was handed a GPU plan drew the CPU frame instead.
    pub gpu_fallback: Option<GpuFallback>,
    /// The boundary version whose GPU-stage output the last draw drew, in place of the CPU frame
    /// or under a dissolve.
    pub drawn_gpu_boundary: Option<u64>,
    /// The tag of the plan whose output the last draw drew ([`PhotoSurface::gpu_tag`]): the draft
    /// revision a gesture's plan was drawn for.
    pub drawn_gpu_tag: Option<u64>,
    /// The boundary version of the plan the last prepare evaluated, whether the draw then drew its
    /// output or held it behind the CPU frame ([`PhotoSurface::gpu_hold`]): the plan's pipeline is
    /// ready and its slot holds that boundary, so the next tick can be drawn from it.
    pub gpu_ready_boundary: Option<u64>,
    /// The serial of the plan whose values the GPU-preview slot holds, when its caller gave one
    /// ([`GpuChange`]): what the caller measures the next plan's change from.
    pub gpu_evaluated_serial: Option<u64>,
    /// The interface thread's time, in microseconds, to prepare the GPU frame the last draw drew:
    /// writing its words and blocks, uploading a new boundary, encoding and submitting its pass.
    /// The device Iced creates has no timestamp queries, so the GPU's own time is not in it.
    pub gpu_preview_frame_us: Option<u64>,
    /// What the evaluation in the frame of the GPU output the last draw drew did: refits, rebinds,
    /// links run, lights encoded or restored, the window's texels ([`FirstDrawn::evaluation`]).
    pub gpu_evaluation: Option<gpu_preview::EvaluationFigures>,
    /// The time, in microseconds, from the start of the preparation of the newest GPU-frame pass
    /// the queue has reported complete, of the slot the last draw drew, to when the interface
    /// learned the GPU had finished it: at the first submit or poll after it finished
    /// (`gpu_preview::timing`). Read live; `None` before one is reported. Evidence only, an upper
    /// bound on when the GPU finished: the wait for the next submit is most of it.
    pub gpu_preview_done_us: Option<u64>,
    /// The newest pass of that slot the GPU has finished and what it took on its own, in
    /// microseconds ([`gpu_preview::PassClock::own`]): what a drag's pace is read from. Read live.
    pub gpu_preview_pass: Option<(u64, u64)>,
    /// The settle dissolve the last draw drew, with its identities and progress.
    pub drawn_dissolve: Option<DrawnDissolve>,
    /// The frame the last draw drew and when it was first drawn: kept across redraws of the same
    /// frame, stamped anew when the path, the CPU picture or the GPU plan's boundary or tag change.
    pub first_drawn: Option<FirstDrawn>,
    /// Where the last draw placed its picture and when it was first drawn there: kept across
    /// redraws in place, stamped anew when a pan or a layout moves it.
    pub view_drawn: Option<ViewDrawn>,
    /// The classes, shadows and highlights, of the clipping marks the GPU output the last draw
    /// drew in place of the photograph carried ([`ClipMarks`]): approximate, and in place of the
    /// CPU frame's overlay, which marks another frame's pixels.
    pub drawn_clipping_marks: Option<[bool; 2]>,
    /// The GPU-preview budget, beside the photo-texture figures above but not part of them.
    pub gpu_preview_budget_bytes: u64,
    /// Every surface's GPU-preview textures and buffers, resident or retiring.
    pub gpu_preview_in_use_bytes: u64,
    /// Of `gpu_preview_in_use_bytes`, the pools of scratch textures every link of a slot's chain
    /// takes its scratch planes from in turn, resident or retiring: one pool a slot, charged once
    /// however many links share it.
    pub gpu_preview_scratch_bytes: u64,
    /// Of `gpu_preview_in_use_bytes`, the minimap overview's storage on every surface, resident,
    /// in progress and retiring, within [`OVERVIEW_GPU_BUDGET`].
    pub gpu_preview_overview_bytes: u64,
    /// The most `gpu_preview_in_use_bytes` has been.
    pub gpu_preview_peak_bytes: u64,
    /// How many passes the GPU stage has encoded: a redraw of an unchanged plan encodes none.
    pub gpu_preview_passes: u64,
    /// How many compute passes the GPU stage's spatial steps have dispatched: a pass runs only when
    /// what its plane holds changed, so a tick that moves only an apply's word dispatches none.
    pub gpu_preview_spatial_passes: u64,
    /// Bytes of boundary texels the GPU stage has written into wgpu's staging, over every frame: a
    /// new boundary's at most [`luxforge_gpu::UPLOAD_PER_FRAME`] a frame.
    pub gpu_preview_staged_bytes: u64,
    /// Program sequences handed to the compile thread, and how many have finished compiling.
    pub gpu_preview_compiles: u64,
    pub gpu_preview_compiled: u64,
    /// The longest and the last compile's wall-clock time on the compile thread, in microseconds.
    pub gpu_preview_compile_max_us: u64,
    pub gpu_preview_compile_last_us: u64,
    /// Sequences queued for the compile thread or compiling, warmed or asked for by a frame: zero
    /// once everything handed to it has compiled.
    pub gpu_preview_compile_pending: u64,
    /// The newest warm list's version the GPU stage has queued ([`PhotoSurface::gpu_warm`]).
    pub gpu_preview_warmed: Option<u64>,
    /// The compile thread's warm-up running, or its last: read live, as the compile figures are.
    pub gpu_warm_up: Option<WarmUpFigures>,
    /// Whether the GPU stage can draw at all on the pipeline's device ([`gpu_stage`]).
    pub gpu_stage: GpuStageState,
    /// The prepared source the pipeline holds on the GPU, which every derived boundary is drawn
    /// from ([`PhotoSurface::gpu_source`]): its version, what it is charged and how much of it is
    /// uploaded. `None` while no surface hands one.
    pub gpu_source: Option<gpu_preview::SourceFigures>,
    /// The version of the last source handed that could not be held, and why: past the budget,
    /// more tiles than a pass binds, or no derivation passes on the device. Cleared by the next
    /// source held.
    pub gpu_source_refused: Option<(u64, GpuFallback)>,
    /// The window held beside the source ([`PhotoSurface::gpu_window`]), and the last that could
    /// not be held, and why.
    pub gpu_window: Option<gpu_preview::SourceFigures>,
    pub gpu_window_refused: Option<(u64, GpuFallback)>,
    /// How many boundaries the GPU stage has derived from the source it holds, over every frame.
    pub gpu_source_derived: u64,
    /// The picture at rest this surface draws in tiles: how far it has got, or why it stopped
    /// ([`PhotoSurface::gpu_rest`]).
    pub gpu_rest: Option<RestFigures>,
    /// The version of the picture at rest the last draw drew in place of the photograph's frame.
    pub drawn_rest: Option<u64>,
    /// The version of the picture at rest a percentage view's last draw drew as its backdrop: under
    /// the region's GPU frame where that frame does not cover the view, or in place of any frame
    /// while the view has no picture of its current content to draw.
    pub drawn_backdrop: Option<u64>,
    /// The picture at rest's dissolve the last draw drew, from the plan's output under it to the
    /// rest output its last tile completed: `from` the plan's boundary, `to` the rest's version.
    pub drawn_rest_dissolve: Option<DrawnDissolve>,
    /// The minimap overviews this surface holds, one it could not reserve, and its builds and
    /// uploads, as its last draw found them ([`PhotoSurface::gpu_overview`]); `None` before it
    /// drew. Its `bytes` are the pipeline's overview bytes then.
    pub gpu_overview: Option<OverviewFigures>,
}

/// Aggregate resource counters with the requested surface's own last draw identity.
pub fn surface_diagnostics(surface: SurfaceId) -> SurfaceDiagnostics {
    process_figures().diagnostics_for(surface)
}

/// The number of photograph texture writes so far; see [`SurfaceFigures::writes`].
pub fn texture_writes() -> u64 {
    process_figures().writes.load(Ordering::Relaxed)
}

/// How the photograph is placed inside the widget's bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Scaled to fit inside the bounds, keeping its aspect ratio, and centred: the Fit view.
    Contain,
    /// Stretched to the whole bounds: a percentage zoom, where the widget is already sized to the
    /// exact box the picture belongs in and the raster may be a smaller display proxy.
    Fill,
}

impl Placement {
    fn content_fit(self) -> ContentFit {
        match self {
            Placement::Contain => ContentFit::Contain,
            Placement::Fill => ContentFit::Fill,
        }
    }
}

/// Where a crop draft's input stage is drawn: the unrotated stage at `rect`, turned by `angle`
/// about that rectangle's centre, at full opacity inside `bright` and at `dim` elsewhere. Both
/// rectangles are in the widget's own logical coordinates, `bright` is axis-aligned on screen, and
/// the rotation is the crop contract's matrix: in y-down pixels a positive angle turns clockwise,
/// `(x, y) ↦ (x cos θ − y sin θ, x sin θ + y cos θ)` about the centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub rect: Rectangle,
    /// Radians.
    pub angle: f32,
    pub bright: Rectangle,
    pub dim: f32,
}

/// One frame as the surface draws it: an RGBA8 buffer, its size, and a version.
///
/// The photograph, the crop stage and both overlays are all frames. The version is the only thing
/// that decides whether a frame is written to its texture, so it must change whenever the pixels do
/// and never otherwise. The desktop gives each layer a counter it increments each time it hands a
/// frame over; any monotone key with that property works.
///
/// The buffer is whatever already holds the pixels, shared as it is — a render's own
/// `Arc<Vec<u8>>`, or the `Vec` an overlay was painted into — so making a frame copies nothing.
#[derive(Clone)]
pub struct Frame {
    pixels: Arc<dyn AsRef<[u8]> + Send + Sync>,
    width: u32,
    height: u32,
    version: u64,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("version", &self.version)
            .finish()
    }
}

impl Frame {
    /// A frame of `width` × `height` RGBA8 pixels, or `None` when the buffer does not hold exactly
    /// that many bytes. A surface never draws a buffer it cannot account for. The frame holds the
    /// caller's own `Arc`, so a buffer already shared is not wrapped again.
    pub fn new<P: AsRef<[u8]> + Send + Sync + 'static>(
        pixels: Arc<P>,
        width: u32,
        height: u32,
        version: u64,
    ) -> Option<Self> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))?;
        (width > 0 && height > 0 && (*pixels).as_ref().len() == expected).then(|| Self {
            pixels,
            width,
            height,
            version,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// The RGBA8 bytes, borrowed from the buffer the frame shares.
    pub fn pixels(&self) -> &[u8] {
        (*self.pixels).as_ref()
    }
}

/// A grid painted over `rect` of a percentage view's photograph in `stage` coordinates: a mask's
/// coverage of the region a GPU region plan draws, laid over that region's frame. Its frame may be
/// a much smaller grid, so its raster dimensions deliberately differ from the rectangle's size.
#[derive(Clone, Debug)]
pub struct RegionOverlay {
    pub frame: Frame,
    /// End-exclusive rectangle in `stage` coordinates.
    pub rect: [u32; 4],
    pub stage: (u32, u32),
    pub full_stage: (u32, u32),
    pub content_id: u64,
    pub generation: u64,
}

impl RegionOverlay {
    pub fn new(
        frame: Frame,
        rect: [u32; 4],
        stage: (u32, u32),
        full_stage: (u32, u32),
        content_id: u64,
        generation: u64,
    ) -> Option<Self> {
        RegionKey::valid(rect, stage, full_stage).then_some(Self {
            frame,
            rect,
            stage,
            full_stage,
            content_id,
            generation,
        })
    }

    fn key(&self) -> RegionKey {
        RegionKey {
            rect: self.rect,
            stage: self.stage,
            full_stage: self.full_stage,
            content_id: self.content_id,
            generation: self.generation,
        }
    }
}

/// Where a region of a percentage view's photograph is placed: a GPU region frame's output, or a
/// grid laid over it ([`RegionOverlay`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionKey {
    rect: [u32; 4],
    stage: (u32, u32),
    full_stage: (u32, u32),
    content_id: u64,
    generation: u64,
}

impl RegionKey {
    fn valid(rect: [u32; 4], stage: (u32, u32), full_stage: (u32, u32)) -> bool {
        rect[0] < rect[2]
            && rect[1] < rect[3]
            && rect[2] <= stage.0
            && rect[3] <= stage.1
            && full_stage.0 > 0
            && full_stage.1 > 0
    }

    fn placement(self, tile: TileLayout, raster: (u32, u32)) -> [f32; 4] {
        let [x0, y0, x1, y1] = tile.content;
        let [rx, ry, right, bottom] = self.rect;
        let width = (right - rx) as f32;
        let height = (bottom - ry) as f32;
        [
            (rx as f32 + x0 as f32 * width / raster.0 as f32) / self.stage.0 as f32,
            (ry as f32 + y0 as f32 * height / raster.1 as f32) / self.stage.1 as f32,
            (rx as f32 + x1 as f32 * width / raster.0 as f32) / self.stage.0 as f32,
            (ry as f32 + y1 as f32 * height / raster.1 as f32) / self.stage.1 as f32,
        ]
    }
}

/// The textures one pipeline holds, one set per layer, in the order a primitive draws them: the
/// displayed frame (the photograph or the crop stage), then the clipping overlay, then the mask
/// coverage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layer {
    Photo,
    Stage,
    Clipping,
    Coverage,
}

impl Layer {
    fn index(self) -> usize {
        self as usize
    }

    /// The overlays are cell grids, drawn a cell to a block of screen pixels.
    fn nearest(self) -> bool {
        matches!(self, Layer::Clipping | Layer::Coverage)
    }
}

/// How the displayed frame is placed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Base {
    Photo(Placement),
    Stage(Turn),
}

/// The photograph — or the crop stage — with the overlays over it, drawn by a primitive that owns
/// its textures.
///
/// `width`/`height` are the widget's own sizing rule: `Fill`/`Fill` at Fit, where the photograph is
/// placed `Contain` and centred inside whatever the widget is given, and the exact displayed box at
/// a percentage, where it is placed `Fill` and the widget may be far larger than the window.
pub struct PhotoSurface {
    id: SurfaceId,
    base: Base,
    /// The displayed frame first, then each overlay present, in draw order.
    layers: Vec<(Layer, Frame)>,
    viewport: Option<ViewportFrames>,
    region_overlays: [Option<RegionOverlay>; 2],
    /// The exact stage a whole-frame photograph stands for, when its texture may be a display
    /// proxy of it; see [`PhotoSurface::exact_stage`].
    exact_stage: Option<(u32, u32)>,
    reveal_from: f32,
    /// What the GPU stage evaluates in place of the photograph's frame; see
    /// [`PhotoSurface::gpu_preview`].
    gpu: Option<GpuPlan>,
    /// What the GPU stage is asked beside the plan: [`PhotoSurface::gpu_hold`],
    /// [`PhotoSurface::gpu_tag`] and [`PhotoSurface::gpu_warm`].
    gpu_options: gpu_preview::GpuOptions,
    /// A settle's dissolve from the GPU frame to this frame; see [`PhotoSurface::dissolve`].
    dissolve: Option<Dissolve>,
    /// The prepared source the pipeline holds on the GPU; see [`PhotoSurface::gpu_source`].
    source: Option<GpuSource>,
    /// A window held beside it; see [`PhotoSurface::gpu_window`].
    window: Option<GpuSource>,
    /// The picture at rest the GPU stage draws in tiles; see [`PhotoSurface::gpu_rest`].
    rest: Option<GpuRest>,
    /// Whether it stands in under a plan's output; see [`PhotoSurface::gpu_rest_under`].
    rest_under: bool,
    /// The minimap overviews the surface may keep; see [`PhotoSurface::gpu_overview`].
    overview: Option<OverviewWant>,
    /// The time of the redraw this widget last saw, which its draw takes the dissolve's share at.
    clock: Option<Instant>,
    width: Length,
    height: Length,
}

#[derive(Clone, Debug)]
struct ViewportFrames {
    full: Option<(Frame, u64)>,
    current_content: u64,
    full_stage: (u32, u32),
}

impl ViewportFrames {
    /// The version of the CPU frame this view draws the current content from: its whole frame of
    /// that content.
    fn drawn_version(&self) -> Option<u64> {
        self.full
            .as_ref()
            .filter(|(_, content)| *content == self.current_content)
            .map(|(frame, _)| frame.version())
    }
}

/// The photograph, placed by `placement`, on surface `id`.
pub fn photo_surface(
    id: SurfaceId,
    frame: &Frame,
    placement: Placement,
    width: Length,
    height: Length,
) -> PhotoSurface {
    PhotoSurface {
        id,
        base: Base::Photo(placement),
        layers: vec![(Layer::Photo, frame.clone())],
        viewport: None,
        region_overlays: [None, None],
        exact_stage: None,
        reveal_from: 0.0,
        gpu: None,
        gpu_options: Default::default(),
        dissolve: None,
        source: None,
        window: None,
        rest: None,
        rest_under: false,
        overview: None,
        clock: None,
        width,
        height,
    }
}

/// A percentage-zoom photograph of 100% or more: its retained whole frame, of the content it
/// was rendered for, and the GPU region plan drawn in its place ([`PhotoSurface::gpu_preview`]).
/// Matching content is preferred; a coherent previous picture stays visible while admission is
/// deferred.
pub fn viewport_surface(
    id: SurfaceId,
    full: Option<(&Frame, u64)>,
    current_content: u64,
    full_stage: (u32, u32),
    placement: Placement,
    width: Length,
    height: Length,
) -> PhotoSurface {
    PhotoSurface {
        id,
        base: Base::Photo(placement),
        layers: Vec::new(),
        viewport: Some(ViewportFrames {
            full: full.map(|(frame, content)| (frame.clone(), content)),
            current_content,
            full_stage,
        }),
        region_overlays: [None, None],
        exact_stage: None,
        reveal_from: 0.0,
        gpu: None,
        gpu_options: Default::default(),
        dissolve: None,
        source: None,
        window: None,
        rest: None,
        rest_under: false,
        overview: None,
        clock: None,
        width,
        height,
    }
}

/// A crop draft's input stage, turned and dimmed as `turn` says. It has a texture of its own, so the
/// photograph's stays written while the draft is open, provided the draft draws on the photograph's
/// surface `id`.
pub fn stage_surface(
    id: SurfaceId,
    frame: &Frame,
    turn: Turn,
    width: Length,
    height: Length,
) -> PhotoSurface {
    PhotoSurface {
        id,
        base: Base::Stage(turn),
        layers: vec![(Layer::Stage, frame.clone())],
        viewport: None,
        region_overlays: [None, None],
        exact_stage: None,
        reveal_from: 0.0,
        gpu: None,
        gpu_options: Default::default(),
        dissolve: None,
        source: None,
        window: None,
        rest: None,
        rest_under: false,
        overview: None,
        clock: None,
        width,
        height,
    }
}

impl PhotoSurface {
    /// Reveal the right-hand fraction of the photograph without resampling or rewriting a texel.
    /// Placement continues to use the whole image rectangle, including inside a scrollable.
    pub fn reveal_from(mut self, position: f32) -> Self {
        self.reveal_from = position.clamp(0.0, 1.0);
        self
    }
    /// Lay the clipping overlay and then a mask's coverage over the picture, each stretched over
    /// exactly the rectangle the picture is drawn into. Either may be absent.
    pub fn overlays(mut self, clipping: Option<&Frame>, coverage: Option<&Frame>) -> Self {
        for (layer, frame) in [(Layer::Clipping, clipping), (Layer::Coverage, coverage)] {
            if let Some(frame) = frame {
                self.layers.push((layer, frame.clone()));
            }
        }
        self
    }

    /// A viewport-bounded clipping grid and mask coverage, each tied to the region a GPU region
    /// plan draws, laid over that region's frame. A stale identity or generation cannot cover a
    /// newer region.
    pub fn region_overlays(
        mut self,
        clipping: Option<&RegionOverlay>,
        coverage: Option<&RegionOverlay>,
    ) -> Self {
        self.region_overlays = [clipping.cloned(), coverage.cloned()];
        self
    }

    /// Place the photograph as the exact `stage` it shows, whatever its texture measures. A display
    /// proxy's whole-pixel size keeps the stage's ratio only to within a pixel, and `Contain` sizes
    /// the picture by that ratio: at Fit the difference can move a snapped edge by a whole physical
    /// pixel, so a proxy would land off the rectangle the exact render — and the editor's own
    /// record of where the photograph is — lands on. With the stage given, a proxy is stretched
    /// into exactly the stage's box, as `Fill` stretches it at a percentage.
    pub fn exact_stage(mut self, stage: (u32, u32)) -> Self {
        self.exact_stage = Some(stage);
        self
    }

    /// Draw the photograph from the GPU stage's evaluation of `plan` while one is given: the
    /// boundary is uploaded when its version changes, the programs run in the frame that draws
    /// them, and the output is placed, snapped and filtered exactly as the photograph's frame is.
    /// The frame the surface was built with stays its fallback: a frame the stage cannot draw
    /// draws that one and names why in [`SurfaceDiagnostics::gpu_fallback`]. Without a plan the
    /// surface's GPU-preview slot is released. A whole-frame photograph ([`photo_surface`]) runs a
    /// whole frame's plan, at Fit and as the percentage view below 100% that draws its display
    /// proxy filling the view's box, through the placement that frame has; a percentage view of
    /// 100% or more ([`viewport_surface`]) runs a region's plan ([`GpuPlan::region`]) of its own
    /// stage, drawn as that region of the photograph; a crop stage ignores a plan.
    pub fn gpu_preview(mut self, plan: Option<&GpuPlan>) -> Self {
        self.gpu = plan.cloned();
        self
    }

    /// Keep the GPU stage's slot for the plan, but draw the photograph's frame: the CPU frame of
    /// the content the plan draws has arrived, and it is the reference. The next plan of a new
    /// value draws again with no upload, because the boundary stays held.
    pub fn gpu_hold(mut self, hold: bool) -> Self {
        self.gpu_options.hold = hold;
        self
    }

    /// Report the plan's output under `tag` ([`SurfaceDiagnostics::drawn_gpu_tag`]), so evidence
    /// correlates each GPU frame with the input that produced it.
    pub fn gpu_tag(mut self, tag: Option<u64>) -> Self {
        self.gpu_options.tag = tag;
        self
    }

    /// Where the plan draws other values than the plan handed under an earlier tag: when the slot
    /// last evaluated that one, it evaluates only that part of this one again
    /// ([`GpuChange`]).
    pub fn gpu_change(mut self, change: Option<GpuChange>) -> Self {
        self.gpu_options.change = change;
        self
    }

    /// Compile `warm`'s sequences ahead of the gesture that needs them, on the compile thread.
    pub fn gpu_warm(mut self, warm: Option<&GpuWarm>) -> Self {
        self.gpu_options.warm = warm.cloned();
        self
    }

    /// Dissolve from the GPU frame this surface last drew to its frame, which must be the version
    /// `dissolve` names, over [`DISSOLVE_DURATION`] in linear light ([`gpu_preview::Dissolve`]). A
    /// percentage view dissolves from its region's GPU frame into the whole frame it draws its
    /// current content from.
    /// The widget asks for redraws only while it runs. It runs with no plan, or behind a plan held
    /// behind the CPU frame ([`PhotoSurface::gpu_hold`]); a plan drawn beside it cancels it, and a
    /// surface whose last frame was not the GPU stage's draws its frame alone.
    pub fn dissolve(mut self, dissolve: Option<Dissolve>) -> Self {
        self.dissolve = dissolve;
        self
    }

    /// Hold `source` on the GPU, the prepared source every boundary derived from it is drawn from
    /// ([`GpuBoundary::derived`]): the pipeline holds one source for every surface, uploads a new
    /// version a frame's rows at a time, charged to the GPU-preview budget, and retires it at the
    /// end of a frame in which no surface hands one. While it uploads, the widget asks for the
    /// next frame.
    pub fn gpu_source(mut self, source: Option<&GpuSource>) -> Self {
        self.source = source.cloned();
        self
    }

    /// Hold `window` beside the source: a window of a source too large to hold whole, already
    /// read — a paged derived source's level 0 around a view at 100% and above, the source then
    /// its resident level — which boundaries derived from it are drawn from as from the source.
    /// Charged to the GPU-preview budget and uploaded as the source is; retired at the end of a
    /// frame in which no surface hands it.
    pub fn gpu_window(mut self, window: Option<&GpuSource>) -> Self {
        self.window = window.cloned();
        self
    }

    /// Draw the picture at rest on the GPU, process-first ([`GpuRest`]): its tiles a frame at a
    /// time through a slot of the surface's own, reduced into the view's size, and, once the last
    /// is in, the photograph drawn from the rest output in place of its frame, through the same
    /// placement, whenever no gesture's plan is drawn. A percentage view of 100% or more draws it,
    /// stretched over the whole photograph, as the backdrop of its region's GPU frame: under that
    /// frame wherever it does not cover the view — a pan's newly revealed edge before the region's
    /// plan lands — and in place of any frame while the view has no picture of its current content.
    /// Another version starts over, and none lets it go. While tiles remain the widget asks for
    /// the next frame.
    pub fn gpu_rest(mut self, rest: Option<&GpuRest>) -> Self {
        self.rest = rest.cloned();
        self
    }

    /// The picture at rest handed ([`PhotoSurface::gpu_rest`]), drawn whole already, stands in
    /// for the photograph's frame, which is an earlier picture than it: a whole-frame photograph
    /// draws it only where no plan's output is drawn, under a gesture's frames rather than over
    /// them, and a percentage view draws its backdrop in place of that frame wherever its region's
    /// frame is not. Neither draws that frame while the picture can stand in for it, and no
    /// picture at rest dissolves in over a plan's output.
    pub fn gpu_rest_under(mut self, under: bool) -> Self {
        self.rest_under = under;
        self
    }

    /// Keep the minimap overviews `want` names, and upload the reference overview it hands, once
    /// ([`overview`]): the settled version and the one awaited, which a picture at rest handed
    /// with an overview ([`GpuRest::overview`]) reduces as it draws its tiles. Without a want the
    /// surface lets every overview go, so every frame that draws the photograph at a minimap's zoom
    /// hands it. [`overview_image`] draws a version the surface holds.
    pub fn gpu_overview(mut self, want: Option<&OverviewWant>) -> Self {
        self.overview = want.cloned();
        self
    }

    /// The picture at rest this surface draws: a whole-frame photograph's; a percentage view's,
    /// drawn for its counts alone, which puts nothing on screen, or reduced to the backdrop its
    /// region is drawn over ([`PhotoSurface::gpu_rest`]); and a crop stage's, the layer prefix
    /// reduced to the stage's display bounds, drawn in place of the stage's frame, turned and
    /// dimmed as it is.
    fn rest_drawn(&self) -> Option<&GpuRest> {
        match (&self.base, &self.viewport) {
            (Base::Photo(_), _) => self.rest.as_ref(),
            (Base::Stage(_), _) => self.rest.as_ref().filter(|rest| rest.reduction.is_some()),
        }
    }

    /// Whether the GPU stage is part way through a still picture it draws a submission a frame
    /// ([`GpuFallback::Drawing`]), or still uploading the boundary of the plan this surface is
    /// handed: its last frame said so, and the plan still names that boundary with its texels. The
    /// widget then asks for the next frame, whose `prepare` goes on with it; either's start wakes
    /// the desktop, whose update draws the frame that asks.
    fn uploading(&self) -> bool {
        let diagnostics = surface_diagnostics(self.id);
        let boundary = self
            .gpu
            .as_ref()
            .is_some_and(|plan| plan.boundary.holds_texels())
            && matches!(
                diagnostics.gpu_fallback,
                Some(GpuFallback::BoundaryUploading { .. })
            )
            || matches!(diagnostics.gpu_fallback, Some(GpuFallback::Drawing)) && self.gpu.is_some();
        // The source this surface hands, still being uploaded a frame's rows at a time, on a
        // stage that can hold it.
        let source = self.source.as_ref().is_some_and(|source| {
            source.holds_pixels()
                && diagnostics.gpu_stage == GpuStageState::Available
                && diagnostics
                    .gpu_source
                    .is_none_or(|held| held.version != source.version() || !held.ready)
                && diagnostics
                    .gpu_source_refused
                    .is_none_or(|(version, _)| version != source.version())
        }) || self.window.as_ref().is_some_and(|window| {
            window.holds_pixels()
                && diagnostics.gpu_stage == GpuStageState::Available
                && diagnostics
                    .gpu_window
                    .is_none_or(|held| held.version != window.version() || !held.ready)
                && diagnostics
                    .gpu_window_refused
                    .is_none_or(|(version, _)| version != window.version())
        });
        // A picture at rest whose tiles remain, the next one ready to draw: one a frame until the
        // last, and then each frame of its dissolve. A tile that waits for its sequence to compile
        // or for a retirement asks for nothing, the compile's or the retirement's end waking the
        // desktop.
        let rest = self.rest_drawn().is_some_and(|rest| {
            diagnostics.gpu_stage == GpuStageState::Available
                && diagnostics.gpu_rest.is_none_or(|figures| {
                    figures.version != rest.version
                        || figures.dissolving
                        || (!figures.done && !figures.waiting && figures.fallback.is_none())
                })
        });
        boundary || source || rest
    }

    /// The dissolve this surface draws at `now`, if one runs: into a whole-frame photograph's
    /// frame, or the frame a percentage view draws its current content from.
    fn dissolving(&self, now: Instant) -> Option<gpu_preview::DissolveFrame> {
        let photo =
            matches!(self.base, Base::Photo(_)) && (self.gpu.is_none() || self.gpu_options.hold);
        let version = match &self.viewport {
            None => self
                .layers
                .first()
                .filter(|(layer, _)| *layer == Layer::Photo)
                .map(|(_, frame)| frame.version()),
            Some(view) => view.drawn_version(),
        };
        gpu_preview::dissolving(self.dissolve, photo, version, now)
    }

    /// The size the picture is placed by: a percentage view's full stage, the exact stage a
    /// whole-frame photograph was given, or else the displayed frame's own size.
    fn placed_size(&self) -> Option<(u32, u32)> {
        match &self.viewport {
            Some(viewport) => Some(viewport.full_stage),
            None => match self.base {
                Base::Photo(_) => self
                    .exact_stage
                    .or_else(|| self.layers.first().map(|(_, frame)| frame.size())),
                Base::Stage(_) => self.layers.first().map(|(_, frame)| frame.size()),
            },
        }
    }

    /// The visible part of the widget laid out at `bounds` and drawn in `viewport`, with the picture
    /// placed as [`PhotoSurface::placed_size`] says: what `draw` hands the renderer.
    fn visible(&self, bounds: Rectangle, viewport: Rectangle) -> Option<Visible> {
        let mut visible = visible_placement(self.base, self.placed_size()?, bounds, viewport)?;
        if self.reveal_from > 0.0 {
            let destination =
                Rectangle::new(visible.clip.position() + visible.offset, visible.size);
            let reveal = Rectangle {
                x: destination.x + destination.width * self.reveal_from,
                width: destination.width * (1.0 - self.reveal_from),
                ..destination
            };
            let clip = visible.clip.intersection(&reveal)?;
            if clip.width <= 0.0 || clip.height <= 0.0 {
                return None;
            }
            visible.offset = destination.position() - clip.position();
            visible.clip = clip;
        }
        Some(visible)
    }

    /// The primitive `draw` hands the renderer for the visible part `visible`: the frames, where
    /// the picture goes relative to that part, and the GPU plan the surface runs, if it runs one.
    fn primitive(&self, visible: Visible) -> PhotoPrimitive {
        let (angle, snap) = match self.base {
            // The photograph is snapped as the image widget snaps it.
            Base::Photo(_) => (0.0, true),
            // The stage is placed where the crop canvas drew it, unsnapped, as the canvas's images
            // were drawn.
            Base::Stage(turn) => (turn.angle, false),
        };
        PhotoPrimitive {
            surface: self.id,
            layers: self.layers.clone(),
            viewport: self.viewport.clone(),
            region_overlays: self.region_overlays.clone(),
            // A whole frame's plan draws a whole-frame photograph, at Fit or below 100% filling the
            // view's box, through the same placement as the frame it stands in for; a region's
            // draws the percentage view of the same stage; a crop stage runs none.
            gpu: match self.base {
                Base::Photo(_) => {
                    self.gpu
                        .clone()
                        .filter(|plan| match (&self.viewport, plan.region) {
                            (None, None) => true,
                            (Some(view), Some(region)) => region.full_stage == view.full_stage,
                            _ => false,
                        })
                }
                _ => None,
            },
            gpu_options: self.gpu_options.clone(),
            dissolve: self.dissolving(self.clock.unwrap_or_else(Instant::now)),
            source: self.source.clone(),
            window: self.window.clone(),
            rest: self.rest_drawn().cloned(),
            rest_under: self.rest_under,
            overview: self.overview.clone(),
            overview_draw: None,
            offset: visible.offset,
            size: visible.size,
            bright: visible.bright,
            angle,
            snap,
        }
    }
}

impl<'a, Message: 'a> From<PhotoSurface> for crate::Element<'a, Message> {
    fn from(surface: PhotoSurface) -> Self {
        Element::new(surface)
    }
}

/// Where the toolkit draws a fitted raster inside `bounds`, in the bounds' own coordinate frame:
/// [`ContentFit`] sized and centred, which is `iced_widget::image::drawing_bounds` for an image
/// with no crop, no rotation and unit scale.
fn placement_rect(
    placement: Placement,
    (width, height): (u32, u32),
    bounds: Rectangle,
) -> Option<Rectangle> {
    let content = Size::new(width as f32, height as f32);
    if !(content.width > 0.0
        && content.height > 0.0
        && bounds.width > 0.0
        && bounds.height > 0.0
        && bounds.x.is_finite()
        && bounds.y.is_finite())
    {
        return None;
    }
    let size = placement.content_fit().fit(content, bounds.size());
    (size.width > 0.0 && size.height > 0.0).then(|| {
        Rectangle::new(
            Point::new(
                bounds.center_x() - size.width / 2.0,
                bounds.center_y() - size.height / 2.0,
            ),
            size,
        )
    })
}

/// Where the displayed frame goes inside `bounds`, in the layout's coordinates.
fn destination(base: Base, raster: (u32, u32), bounds: Rectangle) -> Option<Rectangle> {
    match base {
        Base::Photo(placement) => placement_rect(placement, raster, bounds),
        Base::Stage(turn) => {
            let rect = turn.rect;
            (raster.0 > 0
                && raster.1 > 0
                && rect.width > 0.0
                && rect.height > 0.0
                && rect.x.is_finite()
                && rect.y.is_finite()
                && rect.width.is_finite()
                && rect.height.is_finite())
            .then(|| Rectangle::new(bounds.position() + Vector::new(rect.x, rect.y), rect.size()))
        }
    }
}

/// What one frame of the picture needs from the layout: the visible part of the widget, which the
/// primitive is drawn with, and where the picture — and its bright part, for a turned stage — goes
/// relative to that part's origin.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Visible {
    /// The widget's bounds clipped to the viewport it was drawn in, in the layout's coordinates.
    clip: Rectangle,
    /// The picture's top-left corner minus `clip`'s, in logical pixels. It is a difference of two
    /// points in the same frame, so any translation applied to `clip` later leaves it valid.
    offset: Vector,
    /// The picture's size in logical pixels.
    size: Size,
    /// The part drawn at full opacity, relative to `clip`'s origin like `offset`, and the opacity
    /// everywhere else. `None` draws everything at full opacity.
    bright: Option<(Rectangle, f32)>,
}

/// The visible part of a surface laid out at `bounds` and drawn in `viewport`, both in the layout's
/// own coordinates, with the picture placed by `base` inside the whole of `bounds`. `None` when
/// nothing of the widget is visible or there is no picture to place.
fn visible_placement(
    base: Base,
    raster: (u32, u32),
    bounds: Rectangle,
    viewport: Rectangle,
) -> Option<Visible> {
    let destination = destination(base, raster, bounds)?;
    let clip = bounds.intersection(&viewport)?;
    let bright = match base {
        Base::Photo(_) => None,
        Base::Stage(turn) => Some((
            Rectangle::new(
                Point::ORIGIN
                    + (bounds.position() - clip.position())
                    + Vector::new(turn.bright.x, turn.bright.y),
                turn.bright.size(),
            ),
            turn.dim,
        )),
    };
    Some(Visible {
        clip,
        offset: destination.position() - clip.position(),
        size: destination.size(),
        bright,
    })
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer> for PhotoSurface
where
    Renderer: iced_wgpu::primitive::Renderer,
{
    fn size(&self) -> Size<Length> {
        Size::new(self.width, self.height)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, self.width, self.height)
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        // Inside a scrollable, `viewport` is already in the content's own coordinates — the
        // scrollable shifts it by the scroll offset before handing it down — so it and the layout
        // bounds are in one frame and their intersection is the part on screen.
        let Some(visible) = self.visible(layout.bounds(), *viewport) else {
            return;
        };
        renderer.draw_primitive(visible.clip, self.primitive(visible));
    }

    /// Each redraw's own time is the dissolve's clock: the widget keeps it for its draw and asks
    /// for the next frame only while a dissolve still runs at it, so the redraw that finds the
    /// dissolve ended asks for nothing.
    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            self.clock = Some(*now);
            if self.dissolving(*now).is_some() || self.uploading() {
                shell.request_redraw();
            }
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        // The photograph is not a control: every pointer event belongs to the mouse area or the
        // canvas around it, which is what the image widget reports too.
        mouse::Interaction::None
    }
}

/// The frames and where they go, as the renderer receives them for one frame. The placement is
/// relative to the rectangle the primitive is drawn with, which the renderer hands to `prepare`
/// after applying whatever translation a scrollable put it under.
#[derive(Debug)]
pub struct PhotoPrimitive {
    /// Whose textures `prepare` writes and `draw` samples.
    surface: SurfaceId,
    layers: Vec<(Layer, Frame)>,
    viewport: Option<ViewportFrames>,
    region_overlays: [Option<RegionOverlay>; 2],
    /// A whole-frame photograph's GPU plan, drawn in place of its frame when the stage can.
    gpu: Option<GpuPlan>,
    gpu_options: gpu_preview::GpuOptions,
    /// A whole-frame photograph's dissolve from the GPU frame last drawn, at this frame's share.
    dissolve: Option<gpu_preview::DissolveFrame>,
    /// The prepared source the pipeline holds for every surface ([`PhotoSurface::gpu_source`]).
    source: Option<GpuSource>,
    /// A window held beside it ([`PhotoSurface::gpu_window`]).
    window: Option<GpuSource>,
    /// A whole-frame photograph's picture at rest on the GPU ([`PhotoSurface::gpu_rest`]).
    rest: Option<GpuRest>,
    /// The picture at rest stands in under a plan's output ([`PhotoSurface::gpu_rest_under`]).
    rest_under: bool,
    /// The minimap overviews the surface keeps ([`PhotoSurface::gpu_overview`]).
    overview: Option<OverviewWant>,
    /// An overview widget's primitive: the overview version it draws of the surface, and nothing
    /// else ([`overview_image`]).
    overview_draw: Option<u64>,
    offset: Vector,
    size: Size,
    bright: Option<(Rectangle, f32)>,
    angle: f32,
    snap: bool,
}

impl PhotoPrimitive {
    /// Whether `surface` holds, in its textures, the CPU frame a dissolve into version `to` lays
    /// over the GPU frame: a whole-frame photograph's own frame, or a percentage view's whole
    /// frame of that version.
    fn dissolve_ready(&self, surface: &SurfaceSlots, to: u64) -> bool {
        match &self.viewport {
            None => self.photo_ready(surface),
            Some(_) => surface.slots[Layer::Photo.index()]
                .as_ref()
                .is_some_and(|picture| picture.version == to && picture.region_key.is_none()),
        }
    }

    /// Whether `surface`'s photograph texture holds exactly the frame this primitive draws, or it
    /// draws none.
    fn photo_ready(&self, surface: &SurfaceSlots) -> bool {
        self.layers
            .iter()
            .find(|(layer, _)| *layer == Layer::Photo)
            .is_none_or(|(_, frame)| {
                surface.slots[Layer::Photo.index()]
                    .as_ref()
                    .is_some_and(|picture| {
                        picture.matching_frame(frame, None, None)
                            && picture.width == frame.width
                            && picture.height == frame.height
                    })
            })
    }
}

/// The uniform block's first two rectangles, in physical pixels of the whole frame: the render
/// pass's viewport, which the renderer sets to `bounds` — the visible part of the widget, where it
/// now is on screen — scaled exactly as it scales them, and the picture at its offset from that
/// part's origin. The picture may extend far outside the viewport; the rasterizer clips it.
fn physical_rects(
    bounds: Rectangle,
    offset: Vector,
    size: Size,
    scale: f32,
) -> ([f32; 4], [f32; 4]) {
    (
        [
            bounds.x * scale,
            bounds.y * scale,
            bounds.width * scale,
            bounds.height * scale,
        ],
        [
            (bounds.x + offset.x) * scale,
            (bounds.y + offset.y) * scale,
            size.width * scale,
            size.height * scale,
        ],
    )
}

/// The part of a picture of `size`, placed at `offset` from the visible part `bounds` of its
/// widget, that `bounds` shows, as fractions of the picture `[x0, y0, x1, y1]`; `None` when it shows
/// none of it.
fn visible_part(bounds: Rectangle, offset: Vector, size: Size) -> Option<[f32; 4]> {
    if size.width <= 0.0 || size.height <= 0.0 {
        return None;
    }
    let x0 = (-offset.x).max(0.0) / size.width;
    let y0 = (-offset.y).max(0.0) / size.height;
    let x1 = (bounds.width - offset.x).min(size.width) / size.width;
    let y1 = (bounds.height - offset.y).min(size.height) / size.height;
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

/// Whether a region's frame placed at `key`'s rectangle covers `visible`, the part of the
/// photograph the view shows ([`visible_part`]), to within a pixel of the region's stage.
fn region_covers(key: RegionKey, visible: [f32; 4]) -> bool {
    let (width, height) = (key.stage.0 as f32, key.stage.1 as f32);
    let [x0, y0, x1, y1] = key.rect.map(|edge| edge as f32);
    x0 - 1.0 <= visible[0] * width
        && y0 - 1.0 <= visible[1] * height
        && x1 + 1.0 >= visible[2] * width
        && y1 + 1.0 >= visible[3] * height
}

/// The bright rectangle as `[x0, y0, x1, y1]` physical pixels of the whole frame, each corner
/// rounded as the toolkit rounds a clip rectangle to its scissor (`Rectangle::snap`), and the
/// opacity outside it. With no bright part it covers every pixel, at full opacity.
fn physical_bright(bounds: Rectangle, bright: Option<(Rectangle, f32)>, scale: f32) -> [f32; 5] {
    match bright {
        Some((rect, dim)) => [
            ((bounds.x + rect.x) * scale).round(),
            ((bounds.y + rect.y) * scale).round(),
            ((bounds.x + rect.x + rect.width) * scale).round(),
            ((bounds.y + rect.y + rect.height) * scale).round(),
            dim,
        ],
        None => [f32::MIN, f32::MIN, f32::MAX, f32::MAX, 1.0],
    }
}

/// The physical bounds of a region after the same endpoint snap the vertex shader applies to
/// the whole photo. Used as an alpha clip for a region's overlay, so its grid lands exactly on the
/// region it describes.
fn region_physical_rect(destination: [f32; 4], key: RegionKey) -> [f32; 4] {
    let left = destination[0].round_ties_even();
    let top = destination[1].round_ties_even();
    let right = (destination[0] + destination[2]).round_ties_even();
    let bottom = (destination[1] + destination[3]).round_ties_even();
    [
        left + (right - left) * key.rect[0] as f32 / key.stage.0 as f32,
        top + (bottom - top) * key.rect[1] as f32 / key.stage.1 as f32,
        left + (right - left) * key.rect[2] as f32 / key.stage.0 as f32,
        top + (bottom - top) * key.rect[3] as f32 / key.stage.1 as f32,
    ]
}

/// One texture of a frame and the part of the frame it draws, in frame pixels.
///
/// A frame wider or taller than the device's largest texture is held in several textures, each
/// within that limit. `content` is the part a tile draws, and the tiles' contents partition the
/// frame. `texels` is the part its texture holds: `content` plus one pixel on each side that has
/// a neighbouring tile, so the linear filter at a seam reads the same neighbour a single texture
/// would and the picture is sampled as if it were one texture. A frame within the limit is one
/// tile whose texture holds all of it, which is the single texture it always was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TileLayout {
    /// `[x0, y0, x1, y1]`: the pixels this tile draws, end exclusive.
    content: [u32; 4],
    /// `[x0, y0, x1, y1]`: the pixels its texture holds, end exclusive.
    texels: [u32; 4],
}

impl TileLayout {
    fn whole((width, height): (u32, u32)) -> Self {
        Self {
            content: [0, 0, width, height],
            texels: [0, 0, width, height],
        }
    }

    fn texture_size(&self) -> (u32, u32) {
        (
            self.texels[2] - self.texels[0],
            self.texels[3] - self.texels[1],
        )
    }

    /// Where the tile's pixels start in the frame's bytes, and the frame's row length: the tile is
    /// written straight out of the shared buffer, with no copy of its own.
    fn copy_layout(&self, raster_width: u32) -> wgpu::TexelCopyBufferLayout {
        let (_, rows) = self.texture_size();
        wgpu::TexelCopyBufferLayout {
            offset: (u64::from(self.texels[1]) * u64::from(raster_width)
                + u64::from(self.texels[0]))
                * 4,
            bytes_per_row: Some(raster_width * 4),
            rows_per_image: Some(rows),
        }
    }

    /// The uniform's third and fourth rectangles: the part of the picture this tile draws as
    /// fractions of the whole, and the same part in the tile texture's own coordinates.
    fn placement(
        &self,
        (width, height): (u32, u32),
        (texture_width, texture_height): (u32, u32),
    ) -> ([f32; 4], [f32; 4]) {
        let [x0, y0, x1, y1] = self.content;
        let [tx, ty, ..] = self.texels;
        (
            [
                x0 as f32 / width as f32,
                y0 as f32 / height as f32,
                x1 as f32 / width as f32,
                y1 as f32 / height as f32,
            ],
            [
                (x0 - tx) as f32 / texture_width as f32,
                (y0 - ty) as f32 / texture_height as f32,
                (x1 - tx) as f32 / texture_width as f32,
                (y1 - ty) as f32 / texture_height as f32,
            ],
        )
    }
}

/// Split a frame into tiles whose textures are at most `limit` pixels a side, as evenly as the
/// count allows. Each axis is split on its own, so the tiles form a grid, listed row by row.
fn tile_layout_for_grid(
    (width, height): (u32, u32),
    (columns, rows): (u32, u32),
) -> Vec<TileLayout> {
    // `[content start, content end, texels start, texels end]` along one axis.
    let spans = |extent: u32, count: u32| -> Vec<[u32; 4]> {
        let edge = |index: u32| (u64::from(extent) * u64::from(index) / u64::from(count)) as u32;
        (0..count)
            .map(|index| {
                let (start, end) = (edge(index), edge(index + 1));
                [start, end, start.saturating_sub(1), (end + 1).min(extent)]
            })
            .collect()
    };
    let columns = spans(width, columns);
    spans(height, rows)
        .iter()
        .flat_map(|row| {
            columns.iter().map(move |column| TileLayout {
                content: [column[0], row[0], column[1], row[1]],
                texels: [column[2], row[2], column[3], row[3]],
            })
        })
        .collect()
}

fn tile_grid((width, height): (u32, u32), limit: u32) -> (u32, u32) {
    // Two pixels of each interior tile may be filtering apron.
    let usable = limit.saturating_sub(2).max(1);
    let count = |extent: u32| {
        if extent <= limit {
            1
        } else {
            extent.div_ceil(usable)
        }
    };
    (count(width), count(height))
}

fn tile_layout(size: (u32, u32), limit: u32) -> Vec<TileLayout> {
    tile_layout_for_grid(size, tile_grid(size, limit))
}

/// Six `vec4<f32>`.
const UNIFORM_SIZE: usize = luxforge_gpu_types::layout::PLACEMENT_BYTES;

/// The uniform block the shader reads for one tile, as little-endian floats: the render pass's
/// viewport and the whole picture's destination, both in physical pixels of the whole frame; the
/// part of the picture the tile draws as fractions of the whole, and that part in the tile
/// texture's coordinates; the bright rectangle as `[x0, y0, x1, y1]` physical pixels; and the turn
/// as `[sin, cos, dim, snap]`.
fn uniform_bytes(rectangles: [[f32; 4]; 6]) -> [u8; UNIFORM_SIZE] {
    let mut bytes = [0u8; UNIFORM_SIZE];
    for (index, value) in rectangles.iter().flatten().enumerate() {
        // GPU buffers are little-endian on every platform wgpu targets.
        bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// The turn as the shader reads it. An angle of exactly zero has a sine of exactly zero, which the
/// shader takes as "not turned", so the photograph's corners are never moved by a rotation's
/// rounding.
fn turn_uniform(angle: f32, dim: f32, snap: bool) -> [f32; 4] {
    let (sin, cos) = if angle == 0.0 {
        (0.0, 1.0)
    } else {
        angle.sin_cos()
    };
    [sin, cos, dim, if snap { 1.0 } else { 0.0 }]
}

impl shader::Primitive for PhotoPrimitive {
    type Pipeline = PhotoPipeline;

    fn prepare(
        &self,
        pipeline: &mut PhotoPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        if let Some(version) = self.overview_draw {
            self.prepare_overview_draw(pipeline, queue, bounds, viewport.scale_factor(), version);
            return;
        }
        // Out of the map while it is written, so the budget reads every other surface's charge
        // from the map and this one's from `surface`.
        let mut surface = pipeline
            .surfaces
            .remove(&self.surface)
            .unwrap_or_else(|| pipeline.new_surface());
        surface.shown = true;
        for layer in [Layer::Stage, Layer::Clipping, Layer::Coverage] {
            let region_overlay = match layer {
                Layer::Clipping => self.region_overlays[0].is_some(),
                Layer::Coverage => self.region_overlays[1].is_some(),
                _ => false,
            };
            if !region_overlay && !self.layers.iter().any(|(drawn, _)| *drawn == layer) {
                surface.slots[layer.index()] = None;
            }
        }
        // The picture's size on screen in physical pixels, which says whether a photograph's
        // texture is drawn under half its size and so is held with mip levels.
        let scale = viewport.scale_factor();
        let drawn = (self.size.width * scale, self.size.height * scale);
        for (layer, frame) in &self.layers {
            let content_id = self.viewport.as_ref().and_then(|viewport| {
                (viewport.current_content
                    == viewport
                        .full
                        .as_ref()
                        .map_or(u64::MAX, |(_, content)| *content))
                .then_some(viewport.current_content)
            });
            if self.viewport.is_none() || *layer != Layer::Photo {
                let minified = *layer == Layer::Photo && mips::minified(frame.size(), drawn);
                pipeline.write_slot(
                    &mut surface,
                    device,
                    queue,
                    *layer,
                    frame,
                    content_id,
                    None,
                    minified,
                );
            }
        }
        if let Some(view) = &self.viewport {
            if let Some((frame, content)) = &view.full
                && *content == view.current_content
            {
                pipeline.write_slot(
                    &mut surface,
                    device,
                    queue,
                    Layer::Photo,
                    frame,
                    Some(*content),
                    None,
                    mips::minified(frame.size(), drawn),
                );
            }
            for (index, layer) in [Layer::Clipping, Layer::Coverage].into_iter().enumerate() {
                if let Some(overlay) = &self.region_overlays[index]
                    && let key = overlay.key()
                    && key.content_id == view.current_content
                    && key.full_stage == view.full_stage
                {
                    pipeline.write_slot(
                        &mut surface,
                        device,
                        queue,
                        layer,
                        &overlay.frame,
                        Some(key.content_id),
                        Some(key),
                        false,
                    );
                }
            }
        }
        pipeline.generate_mips(device, queue, &mut surface, drawn);
        // The source every derived boundary is drawn from, before any plan derives one: held for
        // every surface, a frame's rows of it written.
        pipeline.fit_source(device, queue, self.source.as_ref());
        pipeline.fit_window(device, queue, self.window.as_ref());
        // The GPU stage evaluates a plan into its own slot, or names why this frame is the CPU's;
        // without a plan it releases the slot, unless a dissolve into a frame already in its
        // texture keeps it for the GPU frame it dissolves from. A dissolve runs beside a plan only
        // while the plan is held behind the CPU frame: a plan drawn cancels it.
        let dissolve = self.dissolve.filter(|frame| {
            self.dissolve_ready(&surface, frame.dissolve.to)
                && (self.gpu.is_none() || self.gpu_options.hold)
        });
        pipeline.prepare_gpu(
            &mut surface,
            device,
            queue,
            self.gpu.as_ref(),
            dissolve,
            self.gpu_options.change,
        );
        // A whole frame's GPU output dissolves under a whole-frame photograph, and a region's
        // under the percentage view of its own stage: any other pairing draws the CPU frame alone.
        if surface.dissolved_output().is_some_and(|output| {
            match (&self.viewport, output.region_key) {
                (None, None) => false,
                (Some(view), Some(key)) => key.full_stage != view.full_stage,
                _ => true,
            }
        }) {
            surface.dissolving = None;
        }
        surface.gpu_hold = self.gpu_options.hold;
        // The picture at rest draws its next tile whatever else the frame draws. The frame its last
        // tile comes in starts its dissolve over the plan's output drawn now, if one is; a later
        // frame, or another picture at rest, ends it.
        let was_done = surface.rest_output().map(|output| output.version);
        pipeline.prepare_rest(&mut surface, device, queue, self.rest.as_ref());
        let done = surface.rest_output().map(|output| output.version);
        let now = Instant::now();
        // A percentage view's picture at rest is the backdrop under its region, never drawn in
        // place of it, so it dissolves in over nothing; nor does one standing in under a
        // gesture's frames.
        let replaces_output = self.viewport.is_none() && !self.rest_under;
        surface.rest_dissolve = match (done, surface.gpu_output().filter(|_| replaces_output)) {
            (Some(version), Some(output)) if was_done != Some(version) => {
                Some(gpu_preview::Dissolve::start(output.version, version))
            }
            (Some(version), _) => surface.rest_dissolve.filter(|dissolve| {
                dissolve.to == version && surface.rest_dissolving(now).is_some()
            }),
            (None, _) => None,
        };
        surface.rest_frame = surface.rest_dissolving(now);
        // The overviews after the picture at rest, so one its last tile just finished is kept
        // when it is the one awaited.
        pipeline.prepare_overview(&mut surface, device, queue, self.overview.as_ref());
        // The warm list after the frame's own plan and the picture at rest have asked for theirs,
        // so the compile thread takes the picture on screen's sequences first.
        pipeline.warm_gpu(device, self.gpu_options.warm.as_ref());
        // A held GPU frame is the one an earlier plan drew, and keeps that plan's tag.
        if !surface.gpu_held_frame {
            surface.gpu_tag = self.gpu.as_ref().and(self.gpu_options.tag);
        }
        // The frame a gesture's tick drew is counted, the counts in motion; the picture at rest's
        // tiles were counted as they were drawn. Both are read live by the desktop.
        pipeline.count_tick(&mut surface, device, queue, self.gpu.as_ref());
        {
            let mut counts = pipeline.figures.counts.lock().expect("surface counts lock");
            let held = counts.entry(self.surface).or_default();
            if let Some(rest) = surface.rest.as_ref() {
                held.rest = Some(rest.counts());
            }
            if let Some(tick) = surface.tick_counts.clone() {
                held.tick = Some(tick);
            }
        }
        // A held GPU frame keeps that plan's marks too: those of a plan still compiling are not
        // drawn yet.
        if !surface.gpu_held_frame {
            surface.gpu_marks = self.gpu.as_ref().and_then(|plan| match plan.steps.last() {
                Some(GpuStep::Clipping(marks)) => Some([marks.shadows, marks.highlights]),
                _ => None,
            });
        }
        // The uniforms are refreshed every prepare instead, because the bounds and the viewport
        // can change with no new frame at all — a window resize, a pan, a panel opening. `bounds`
        // is the visible part of the widget, translated to where it is drawn.
        surface.visible = self
            .viewport
            .as_ref()
            .and_then(|_| visible_part(*bounds, self.offset, self.size));
        let (viewport, destination) = physical_rects(*bounds, self.offset, self.size, scale);
        let [x0, y0, x1, y1, dim] = physical_bright(*bounds, self.bright, scale);
        let turn = turn_uniform(self.angle, dim, self.snap);
        if let Some(output) = surface.gpu_output().or(surface.dissolved_output()) {
            write_uniforms(queue, output, viewport, destination, [x0, y0, x1, y1], turn);
        }
        if let Some(output) = surface.rest_output() {
            // Over the plan's output it dissolves in from, at the dissolve's share.
            let (bright, rest_turn) = match surface.rest_frame {
                Some(frame) => gpu_preview::photo_uniform(frame.share),
                None => ([x0, y0, x1, y1], turn),
            };
            write_uniforms(queue, output, viewport, destination, bright, rest_turn);
        }
        for (layer, _) in &self.layers {
            if let Some(picture) = &surface.slots[layer.index()] {
                // Over a dissolving GPU frame the photograph is drawn at the dissolve's share.
                let (bright, turn) = match surface.dissolving.filter(|_| *layer == Layer::Photo) {
                    Some(frame) => gpu_preview::photo_uniform(frame.share),
                    None => ([x0, y0, x1, y1], turn),
                };
                write_uniforms(queue, picture, viewport, destination, bright, turn);
            }
        }
        if self.viewport.is_some() {
            // Over a dissolving GPU region frame the view's own pictures are drawn at the
            // dissolve's share.
            let (bright, picture_turn) = match surface.dissolving {
                Some(frame) => gpu_preview::photo_uniform(frame.share),
                None => ([x0, y0, x1, y1], turn),
            };
            if let Some(picture) = &surface.slots[Layer::Photo.index()] {
                write_uniforms(queue, picture, viewport, destination, bright, picture_turn);
            }
            // Over a GPU region frame a region's overlay is placed at its own rectangle, which the
            // desktop computed for the region the GPU draws.
            let gpu_region = surface
                .gpu_output()
                .is_some_and(|output| output.region_key.is_some());
            for (index, layer) in [Layer::Clipping, Layer::Coverage].into_iter().enumerate() {
                if gpu_region
                    && let Some(overlay) = &self.region_overlays[index]
                    && let Some(picture) = &surface.slots[layer.index()]
                {
                    let mut overlay_turn = turn;
                    overlay_turn[2] = 0.0;
                    write_uniforms(
                        queue,
                        picture,
                        viewport,
                        destination,
                        region_physical_rect(destination, overlay.key()),
                        overlay_turn,
                    );
                }
            }
        }
        pipeline.surfaces.insert(self.surface, surface);
        pipeline.publish_diagnostics();
    }

    fn draw(&self, pipeline: &PhotoPipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some(version) = self.overview_draw {
            self.draw_overview(pipeline, render_pass, version);
            return true;
        }
        // The render pass's viewport is already the visible part of this widget and its scissor
        // that part clipped to the layer, so each tile's quad is positioned inside that frame by
        // its uniform alone and whatever of it falls outside is clipped. The layers are drawn in
        // order, each blended over the one before. `prepare` put this surface in the map earlier
        // in the same frame; a frame that skips a primitive's layer skips both calls.
        let Some(surface) = pipeline.surfaces.get(&self.surface) else {
            return true;
        };
        render_pass.set_pipeline(&pipeline.pipeline);
        let mut drawn_clipping_version = None;
        let mut drawn_full_version = None;
        let mut drawn_content = None;
        let mut drawn_fallback_content = None;
        let mut drawn_gpu_boundary = None;
        let mut gpu_frame_us = None;
        let mut gpu_clock = None;
        let mut drawn_clipping_marks = None;
        let mut drawn_dissolve = None;
        let mut drawn_rest = None;
        let mut drawn_rest_dissolve = None;
        let mut drew_photo = false;
        let mut stale_photo = false;
        // At a percentage zoom, a region plan's GPU frame is the photograph: drawn alone, so no
        // region of other content is composited with it.
        let gpu_region = self.viewport.as_ref().and_then(|view| {
            surface.gpu_output().filter(|output| {
                output
                    .region_key
                    .is_some_and(|key| key.full_stage == view.full_stage)
            })
        });
        // Whether what a percentage view drew covers the part of the photograph it shows.
        let covers = |picture: &Picture| {
            picture
                .region_key
                .zip(surface.visible)
                .is_none_or(|(key, visible)| region_covers(key, visible))
        };
        let mut covered = true;
        // A percentage view's backdrop: its picture at rest, the whole photograph reduced, once its
        // last tile is in ([`PhotoSurface::gpu_rest`]).
        let backdrop = self.viewport.as_ref().and(surface.rest_output());
        let mut drawn_backdrop = None;
        if let Some(output) = gpu_region {
            covered = covers(output);
            // Where the region's frame does not cover the view, as when a pan has revealed an edge
            // its plan has not reached yet, the backdrop is drawn under it rather than the canvas
            // showing through.
            if !covered && let Some(rest) = backdrop {
                draw_picture(render_pass, rest);
                drawn_backdrop = Some(rest.version);
                covered = true;
            }
            draw_picture(render_pass, output);
            drew_photo = true;
            drawn_gpu_boundary = Some(output.version);
            gpu_frame_us = surface.gpu_frame_us();
            gpu_clock = surface.gpu_clock();
            drawn_clipping_marks = surface.gpu_marks;
            // The mask's coverage over the view's region, which the coverage worker computes for
            // the region the GPU draws, laid over the GPU frame. The plan's own marks are its
            // clipping overlay.
            if let (Some(view), Some(overlay)) = (&self.viewport, &self.region_overlays[1]) {
                let key = overlay.key();
                if key.content_id == view.current_content
                    && key.full_stage == view.full_stage
                    && let Some(picture) = &surface.slots[Layer::Coverage.index()]
                    && picture.region_key == Some(key)
                {
                    draw_picture(render_pass, picture);
                }
            }
            // A whole frame's coverage handed with the plan — the committed stack's, which the GPU
            // presents at 100% and above with no CPU frame to tie it to — is laid over it across
            // the stage, as over a CPU frame. The desktop hands only the coverage of the content on
            // screen.
            if self.region_overlays[1].is_none()
                && self
                    .layers
                    .iter()
                    .any(|(layer, _)| *layer == Layer::Coverage)
                && let Some(picture) = &surface.slots[Layer::Coverage.index()]
                && picture.region_key.is_none()
            {
                draw_picture(render_pass, picture);
            }
        } else if let Some(view) = &self.viewport {
            // A dissolve draws the GPU region frame it starts from first; the view's own pictures
            // below are laid over it at the dissolve's share.
            let dissolved = surface.dissolved_output().zip(surface.dissolving);
            if let Some((output, frame)) = dissolved {
                covered = covers(output);
                if !covered && let Some(rest) = backdrop {
                    draw_picture(render_pass, rest);
                    drawn_backdrop = Some(rest.version);
                    covered = true;
                }
                draw_picture(render_pass, output);
                drawn_gpu_boundary = Some(output.version);
                gpu_frame_us = surface.gpu_frame_us();
                gpu_clock = surface.gpu_clock();
                drawn_dissolve = Some(frame.drawn(output.version));
            }
            // A deferred upload must leave a coherent previous photograph on screen: the whole
            // picture the slot still holds, never composited with other content; or, with no
            // dissolve running, the backdrop, the committed stack's picture at rest, in its place.
            let stand_in = backdrop.filter(|_| dissolved.is_none());
            // A frame an earlier picture than the backdrop is never drawn while the backdrop can
            // stand in for it ([`PhotoSurface::gpu_rest_under`]), nor its overlays.
            let matching_full = surface.slots[Layer::Photo.index()]
                .as_ref()
                .filter(|picture| {
                    picture.content_id == Some(view.current_content)
                        && picture.region_key.is_none()
                        && (picture.width, picture.height) == view.full_stage
                })
                .filter(|_| !(self.rest_under && stand_in.is_some()));
            let full = matching_full.or_else(|| {
                surface.slots[Layer::Photo.index()]
                    .as_ref()
                    .filter(|picture| picture.region_key.is_none() && stand_in.is_none())
            });
            if full.is_none()
                && let Some(rest) = stand_in
            {
                draw_picture(render_pass, rest);
                drew_photo = true;
                covered = true;
                drawn_backdrop = Some(rest.version);
            }
            if let Some(picture) = full {
                draw_picture(render_pass, picture);
                drew_photo = true;
                covered = true;
                drawn_full_version = Some(picture.version);
                stale_photo = matching_full.is_none();
                if stale_photo {
                    drawn_fallback_content = picture.content_id;
                } else {
                    drawn_content = Some(view.current_content);
                }
            }
            for (layer, _) in &self.layers {
                if *layer != Layer::Photo
                    && let Some(picture) = &surface.slots[layer.index()]
                    && matching_full.is_some()
                    && picture.content_id == Some(view.current_content)
                {
                    draw_picture(render_pass, picture);
                    if *layer == Layer::Clipping {
                        drawn_clipping_version = Some(picture.version);
                    }
                }
            }
        } else {
            let photo_ready = self.photo_ready(surface);
            for (layer, frame) in &self.layers {
                if matches!(*layer, Layer::Clipping | Layer::Coverage) && !photo_ready {
                    continue;
                }
                // The CPU frame's clipping overlay marks that frame's pixels: over the GPU output
                // drawn in place of it, the plan's own marks are the overlay.
                if *layer == Layer::Clipping
                    && (surface.gpu_output().is_some() || surface.rest_output().is_some())
                {
                    continue;
                }
                // A crop stage's picture at rest, once its last tile is in, in place of the
                // stage's frame, turned and dimmed as the stage is.
                if *layer == Layer::Stage
                    && self.rest.is_some()
                    && let Some(rest) = surface.rest_output()
                {
                    draw_picture(render_pass, rest);
                    drawn_rest = Some(rest.version);
                    continue;
                }
                // The picture at rest, once its last tile is in, in place of the photograph's
                // frame and of a plan's output, unless the desktop's dissolve into the CPU frame
                // runs; its own dissolve lays it over the plan's output it replaces, at the share.
                // Standing in under a gesture's frames, it is drawn only where no plan's output is.
                if *layer == Layer::Photo
                    && surface.dissolving.is_none()
                    && !(self.rest_under && surface.gpu_output().is_some())
                    && let Some(rest) = surface.rest_output()
                {
                    if let Some(frame) = surface.rest_frame
                        && let Some(output) = surface.gpu_output()
                    {
                        draw_picture(render_pass, output);
                        drawn_gpu_boundary = Some(output.version);
                        drawn_rest_dissolve = Some(frame.drawn(output.version));
                    }
                    draw_picture(render_pass, rest);
                    drew_photo = true;
                    drawn_rest = Some(rest.version);
                    continue;
                }
                if *layer == Layer::Photo
                    && let Some(output) = surface.gpu_output()
                {
                    draw_picture(render_pass, output);
                    drew_photo = true;
                    drawn_gpu_boundary = Some(output.version);
                    gpu_frame_us = surface.gpu_frame_us();
                    gpu_clock = surface.gpu_clock();
                    drawn_clipping_marks = surface.gpu_marks;
                    continue;
                }
                // A dissolve draws the GPU frame it starts from first; the photograph's own draw
                // below lays the CPU frame over it at the dissolve's share.
                if *layer == Layer::Photo
                    && photo_ready
                    && let Some(output) = surface.dissolved_output()
                    && let Some(frame) = surface.dissolving
                {
                    draw_picture(render_pass, output);
                    drawn_gpu_boundary = Some(output.version);
                    gpu_frame_us = surface.gpu_frame_us();
                    gpu_clock = surface.gpu_clock();
                    drawn_dissolve = Some(frame.drawn(output.version));
                }
                if let Some(picture) = &surface.slots[layer.index()] {
                    draw_picture(render_pass, picture);
                    if *layer == Layer::Photo {
                        drew_photo = true;
                        drawn_full_version = Some(picture.version);
                        stale_photo = !picture.matching_frame(frame, None, None)
                            || picture.width != frame.width
                            || picture.height != frame.height;
                        if stale_photo {
                            drawn_fallback_content = picture.content_id;
                        }
                    }
                    if *layer == Layer::Clipping {
                        drawn_clipping_version = Some(picture.version);
                    }
                }
            }
        }
        // Every attempted photo draw writes a complete identity snapshot, including blanks. A
        // stale previous photo reports its actual content separately from the requested content.
        let expects_photo =
            self.viewport.is_some() || self.layers.iter().any(|(layer, _)| *layer == Layer::Photo);
        // This surface's own last draw, which says whether its photograph is newly drawn: another
        // surface's draws in between do not.
        let previous = pipeline
            .figures
            .draws
            .lock()
            .expect("surface draw identities lock")
            .get(&self.surface)
            .copied()
            .unwrap_or_default();
        let mut diagnostic = pipeline.figures.diagnostics();
        let blank_photo = expects_photo && !drew_photo;
        // Under a dissolve the photograph is the CPU frame, laid over the GPU frame it replaces.
        let drawn_path = drew_photo.then_some(
            if (drawn_gpu_boundary.is_some() && drawn_dissolve.is_none())
                || drawn_rest.is_some()
                || (drawn_backdrop.is_some() && drawn_full_version.is_none())
            {
                DrawingPath::Gpu
            } else {
                DrawingPath::Cpu
            },
        );
        let uncovered = self.viewport.is_some() && drew_photo && !covered;
        // The GPU's picture was on screen and is still asked for — a plan drawn unheld, or the
        // picture at rest — but this frame drew the CPU frame, or nothing, in its place.
        let gpu_asked = (self.gpu.is_some() && !self.gpu_options.hold)
            || (self.viewport.is_none()
                && self
                    .rest
                    .as_ref()
                    .is_some_and(|rest| rest.reduction.is_some()));
        let gpu_lapse = gpu_asked
            && drawn_path != Some(DrawingPath::Gpu)
            && drawn_dissolve.is_none()
            && (previous.drawn_path == Some(DrawingPath::Gpu) || previous.drawn_gpu_lapse);
        let gpu_fallback = surface.gpu_outcome.and_then(Result::err);
        let drawn_gpu_tag = drawn_gpu_boundary.and(surface.gpu_tag);
        // A plan's output drawn as the photograph: what its frame's evaluation did.
        let gpu_evaluation = (drawn_path == Some(DrawingPath::Gpu)
            && drawn_rest.is_none()
            && drawn_gpu_boundary.is_some())
        .then_some(surface.evaluation);
        // The picture a GPU draw is told by: the picture at rest's version, or the backdrop's when
        // it is all a percentage view drew.
        let drawn_picture = drawn_rest.or(drawn_backdrop.filter(|_| drawn_gpu_boundary.is_none()));
        let first_drawn = drawn_path.map(|path| {
            let (picture, boundary, tag) = match path {
                // A picture at rest is told by its version, a plan's output by its boundary.
                DrawingPath::Gpu => (drawn_picture, drawn_gpu_boundary, drawn_gpu_tag),
                DrawingPath::Cpu => (drawn_full_version, None, None),
            };
            let previous = pipeline
                .figures
                .draws
                .lock()
                .expect("surface draw identities lock")
                .get(&self.surface)
                .and_then(|drawn| drawn.first_drawn);
            previous
                .filter(|first| {
                    (first.path, first.picture, first.boundary, first.tag)
                        == (path, picture, boundary, tag)
                })
                .unwrap_or(FirstDrawn {
                    path,
                    picture,
                    boundary,
                    tag,
                    at: Instant::now(),
                    evaluation: gpu_evaluation,
                })
        });
        // A pan that scrolls the same picture draws no new frame: where it is placed is stamped
        // apart from what is drawn.
        let view_drawn =
            drawn_path.map(|_| ViewDrawn::stamp(previous.view_drawn, self.offset, Instant::now));
        // Each surface compares against its own last draw, so two surfaces in different states
        // do not wake each other every frame. A change of drawing path, a new fallback, a
        // dissolve's start or end, a boundary upload's, or a picture at rest drawn or dissolving in,
        // wakes the desktop once too.
        let status = u8::from(blank_photo)
            | (u8::from(stale_photo) << 1)
            | (u8::from(drawn_path == Some(DrawingPath::Gpu)) << 2)
            | (u8::from(gpu_fallback.is_some()) << 3)
            | (u8::from(drawn_dissolve.is_some()) << 4)
            | (u8::from(matches!(
                gpu_fallback,
                Some(GpuFallback::BoundaryUploading { .. } | GpuFallback::Drawing)
            )) << 5)
            | (u8::from(drawn_rest.is_some()) << 6)
            | (u8::from(drawn_rest_dissolve.is_some()) << 7);
        let status_changed = surface.drawn_status.swap(status, Ordering::Relaxed) != status;
        diagnostic.drawn_path = drawn_path;
        diagnostic.gpu_fallback = gpu_fallback;
        diagnostic.drawn_gpu_boundary = drawn_gpu_boundary;
        diagnostic.drawn_gpu_tag = drawn_gpu_tag;
        diagnostic.first_drawn = first_drawn;
        diagnostic.view_drawn = view_drawn;
        diagnostic.gpu_ready_boundary = surface.gpu_outcome.and_then(Result::ok);
        diagnostic.gpu_evaluated_serial = surface
            .gpu
            .as_ref()
            .and_then(gpu_preview::GpuSlot::evaluated_serial);
        diagnostic.gpu_preview_frame_us = gpu_frame_us;
        diagnostic.gpu_evaluation = gpu_evaluation;
        diagnostic.drawn_clipping_marks = drawn_clipping_marks;
        diagnostic.drawn_dissolve = drawn_dissolve;
        diagnostic.drawn_rest = drawn_rest;
        diagnostic.drawn_backdrop = drawn_backdrop;
        diagnostic.drawn_rest_dissolve = drawn_rest_dissolve;
        diagnostic.gpu_rest = surface.rest_figures();
        diagnostic.gpu_overview =
            Some(surface.overview_figures(pipeline.figures.preview.overview()));
        // A finished overview held, or one refused, wakes the desktop once, as a status does.
        let overview_changed = diagnostic
            .gpu_overview
            .map(|figures| (figures.held, figures.refused))
            != previous
                .gpu_overview
                .map(|figures| (figures.held, figures.refused));
        diagnostic.drawn_content = drawn_content;
        let newly_drawn =
            drawn_full_version.is_some() && previous.drawn_full_version != drawn_full_version;
        diagnostic.drawn_full_version = drawn_full_version;
        diagnostic.drawn_clipping_version = drawn_clipping_version;
        diagnostic.drawn_photo_blank = blank_photo;
        diagnostic.drawn_photo_uncovered = uncovered;
        diagnostic.drawn_gpu_lapse = gpu_lapse;
        if uncovered {
            diagnostic.uncovered_photo_draws += 1;
        }
        if gpu_lapse {
            diagnostic.gpu_lapsed_draws += 1;
        }
        if drawn_backdrop.is_some() {
            diagnostic.backdrop_draws += 1;
        }
        diagnostic.drawn_stale_photo = stale_photo;
        diagnostic.drawn_fallback_content = drawn_fallback_content;
        if drew_photo {
            diagnostic.drawn_frames += 1;
            if stale_photo {
                diagnostic.stale_photo_draws += 1;
            }
        } else if expects_photo {
            diagnostic.blank_photo_draws += 1;
        }
        diagnostic.drawn_full_version_frame = if newly_drawn {
            diagnostic.drawn_frames
        } else {
            previous.drawn_full_version_frame
        };
        let drawn = *diagnostic;
        drop(diagnostic);
        pipeline
            .figures
            .draws
            .lock()
            .expect("surface draw identities lock")
            .insert(self.surface, drawn);
        {
            let mut clocks = pipeline
                .figures
                .clocks
                .lock()
                .expect("surface pass clocks lock");
            match gpu_clock {
                Some(clock) => clocks.insert(self.surface, clock),
                None => clocks.remove(&self.surface),
            };
        }
        if status_changed || overview_changed {
            // A draw can discover staleness after the app has built its status bar. One buffered
            // wake refreshes that label on the next update, and another clears it after recovery.
            wake_surface();
        }
        // Drawn either way: with no texture there is nothing to show, and the encoder fallback
        // would only begin a render pass to draw the same nothing.
        true
    }
}

fn write_uniforms(
    queue: &wgpu::Queue,
    picture: &Picture,
    viewport: [f32; 4],
    destination: [f32; 4],
    bright: [f32; 4],
    turn: [f32; 4],
) {
    for tile in &picture.tiles {
        let (whole_region, texels) = tile
            .layout
            .placement((picture.width, picture.height), tile.capacity);
        let region = picture.region_key.map_or(whole_region, |key| {
            key.placement(tile.layout, (picture.width, picture.height))
        });
        let bytes = uniform_bytes([viewport, destination, region, texels, bright, turn]);
        let mut written = tile.written_uniform.lock().expect("photo uniform identity");
        if written.as_ref() != Some(&bytes) {
            queue.write_buffer(&tile.uniform, 0, &bytes);
            *written = Some(bytes);
        }
    }
}

fn draw_picture(render_pass: &mut wgpu::RenderPass<'_>, picture: &Picture) {
    for tile in &picture.tiles {
        render_pass.set_bind_group(0, &tile.bindings, &[]);
        render_pass.draw(0..6, 0..1);
    }
}

/// One tile on the GPU: its texture, its own uniform and the bindings that join them.
struct Tile {
    layout: TileLayout,
    capacity: (u32, u32),
    texture: wgpu::Texture,
    uniform: wgpu::Buffer,
    /// The last bytes written to this tile, independent of pixel version. A resource sample,
    /// cursor move or mask update with unchanged geometry needs no GPU uniform upload.
    written_uniform: Mutex<Option<[u8; UNIFORM_SIZE]>>,
    bindings: wgpu::BindGroup,
}

/// One layer's frame on the GPU, with what it holds.
struct Picture {
    tiles: Vec<Tile>,
    width: u32,
    height: u32,
    capacity: (u32, u32),
    grid: (u32, u32),
    /// The texture limit the tiles were cut for.
    limit: u32,
    /// The version of the frame last written into it.
    version: u64,
    content_id: Option<u64>,
    region_key: Option<RegionKey>,
    /// Every level of every tile's texture.
    allocated_bytes: u64,
    /// The levels of its one texture: 1, or the whole chain of a photograph that was drawn under
    /// half its size when it was allocated, which is then exactly the frame's size.
    mip_levels: u32,
    /// The bytes of the levels beyond the first, inside `allocated_bytes`.
    mip_bytes: u64,
    /// Whether those levels hold the reduction of the pixels now in the first.
    mips_current: bool,
}

struct RetiredPicture {
    picture: Picture,
    /// The retiring charge of the surface that retired it, beside the pipeline's own.
    surface: Arc<Retiring>,
}

use luxforge_gpu::Retired;

/// Allocations charged while they retire: the pipeline's, which the shared budget counts, or one
/// surface's, which its own at-most-one-retiring rules count.
#[derive(Default)]
struct Retiring {
    full: AtomicU64,
    full_bytes: AtomicU64,
}

impl Retiring {
    fn charge(&self, bytes: u64) {
        self.full.fetch_add(1, Ordering::AcqRel);
        self.full_bytes.fetch_add(bytes, Ordering::AcqRel);
    }

    fn discharge(&self, bytes: u64) {
        self.full.fetch_sub(1, Ordering::AcqRel);
        self.full_bytes.fetch_sub(bytes, Ordering::AcqRel);
    }

    #[cfg(test)]
    fn bytes(&self) -> u64 {
        self.full_bytes.load(Ordering::Acquire)
    }
}

/// One surface's textures: its displayed frame, overlays and crop stage by layer, and what it is
/// waiting for.
struct SurfaceSlots {
    slots: [Option<Picture>; 4],
    deferred_photo: bool,
    retiring: Arc<Retiring>,
    /// Prepared since the last end-of-frame trim.
    shown: bool,
    /// The last draw's blank (bit 0), stale (bit 1), GPU-drawn (bit 2), fallback (bit 3) and
    /// dissolve (bit 4) status, so a change wakes the desktop once.
    drawn_status: AtomicU8,
    state: luxforge_gpu::State,
    gpu_picture: Option<Picture>,
    rest_picture: Option<Picture>,
    /// The finished minimap overviews the surface holds, bound for drawing ([`overview`]).
    overview_pictures: Vec<Picture>,
    /// This frame's GPU stage: the boundary version it evaluated, or why the frame is the CPU's.
    /// `None` when the frame was handed no plan.
    gpu_outcome: Option<Result<u64, GpuFallback>>,
    /// The frame holds the GPU stage's slot but draws its CPU frame ([`PhotoSurface::gpu_hold`]).
    gpu_hold: bool,
    /// The plan waits for a light the picture at rest's sweeps compute
    /// ([`GpuFallback::LightPending`]), for the submissions it is drawn in, one a frame
    /// ([`GpuFallback::Drawing`]), or for its sequence to compile over the boundary the
    /// slot's output was drawn from ([`GpuFallback::Compiling`]), and that output, the GPU frame
    /// the last draw showed, stays on screen until the plan is drawn.
    gpu_held_frame: bool,
    /// The tag of the plan this frame was handed ([`PhotoSurface::gpu_tag`]).
    gpu_tag: Option<u64>,
    /// This frame's dissolve from the slot's output to the photograph's frame, if one runs.
    dissolving: Option<gpu_preview::DissolveFrame>,
    /// The classes of the clipping marks the plan this frame was handed draws, or, while that plan
    /// waits behind a held GPU frame, the marks of the plan that drew it.
    gpu_marks: Option<[bool; 2]>,
    /// The picture at rest dissolving in over the plan's output drawn when its last tile came in:
    /// from that output's boundary to the rest's version.
    rest_dissolve: Option<gpu_preview::Dissolve>,
    /// That dissolve as this frame draws it, while its share is short of one.
    rest_frame: Option<gpu_preview::DissolveFrame>,
    /// The part of the photograph a percentage view shows, as fractions of it `[x0, y0, x1, y1]`:
    /// what a region's frame must cover for none of the canvas to show through.
    visible: Option<[f32; 4]>,
}

impl std::ops::Deref for SurfaceSlots {
    type Target = luxforge_gpu::State;
    fn deref(&self) -> &Self::Target {
        &self.state
    }
}
impl std::ops::DerefMut for SurfaceSlots {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state
    }
}

impl SurfaceSlots {
    /// The picture at rest's output, once its last tile is in it.
    fn rest_output(&self) -> Option<&Picture> {
        self.rest_picture.as_ref()
    }

    /// The picture at rest's dissolve as a frame at `now` draws it, from the plan's output under
    /// it: running while its share is short of one and that output is still drawn.
    fn rest_dissolving(&self, now: Instant) -> Option<gpu_preview::DissolveFrame> {
        let dissolve = self.rest_dissolve?;
        self.gpu_output()?;
        let share = dissolve.share(now);
        (share < 1.0).then_some(gpu_preview::DissolveFrame { dissolve, share })
    }

    /// What the surface's diagnostics say of its picture at rest.
    fn rest_figures(&self) -> Option<RestFigures> {
        match (&self.rest, self.rest_refused) {
            (Some(rest), _) => Some(RestFigures {
                dissolving: self.rest_dissolve.is_some(),
                ..rest.figures()
            }),
            (None, Some((version, fallback))) => Some(RestFigures {
                version,
                fallback: Some(fallback),
                ..RestFigures::default()
            }),
            (None, None) => None,
        }
    }

    /// The GPU stage's output, when this frame draws it in place of the photograph's frame.
    fn gpu_output(&self) -> Option<&Picture> {
        if (matches!(self.gpu_outcome, Some(Ok(_))) || self.gpu_held_frame) && !self.gpu_hold {
            self.gpu_picture.as_ref()
        } else {
            None
        }
    }

    /// The GPU stage's output, when this frame dissolves from it to the photograph's frame.
    fn dissolved_output(&self) -> Option<&Picture> {
        self.dissolving?;
        self.gpu_picture.as_ref()
    }

    /// The interface thread's time to prepare the GPU output this surface holds.
    fn gpu_frame_us(&self) -> Option<u64> {
        self.gpu.as_ref().map(gpu_preview::GpuSlot::frame_us)
    }

    /// The clock the queue reports this surface's GPU passes complete to.
    fn gpu_clock(&self) -> Option<Arc<gpu_preview::PassClock>> {
        self.gpu.as_ref().map(gpu_preview::GpuSlot::clock)
    }

    fn full_bytes(&self) -> u64 {
        self.slots[Layer::Photo.index()]
            .as_ref()
            .map_or(0, |picture| picture.allocated_bytes)
    }
}

impl Picture {
    fn matching_frame(
        &self,
        frame: &Frame,
        content_id: Option<u64>,
        key: Option<RegionKey>,
    ) -> bool {
        self.version == frame.version && self.content_id == content_id && self.region_key == key
    }

    fn layouts_for(&self, size: (u32, u32), limit: u32) -> Option<Vec<TileLayout>> {
        if limit != self.limit
            || size.0 > self.capacity.0
            || size.1 > self.capacity.1
            || size.0 < self.grid.0
            || size.1 < self.grid.1
        {
            return None;
        }
        let layouts = tile_layout_for_grid(size, self.grid);
        layouts
            .iter()
            .zip(&self.tiles)
            .all(|(layout, tile)| {
                let (width, height) = layout.texture_size();
                width <= tile.capacity.0 && height <= tile.capacity.1
            })
            .then_some(layouts)
    }

    fn set_layouts(&mut self, size: (u32, u32), layouts: Vec<TileLayout>) {
        self.width = size.0;
        self.height = size.1;
        for (tile, layout) in self.tiles.iter_mut().zip(layouts) {
            tile.layout = layout;
        }
    }
}

fn allocated_bytes(tiles: &[TileLayout]) -> u64 {
    tiles
        .iter()
        .map(|tile| {
            let (width, height) = tile.texture_size();
            u64::from(width) * u64::from(height) * 4
        })
        .sum()
}

/// A full-slot proxy commonly changes orientation or grows a little on a refit. Reserve a square
/// bucket while it fits the slot's own byte cap, so those changes only rewrite used texels.
fn full_capacity(size: (u32, u32), limit: u32) -> (u32, u32) {
    luxforge_gpu_types::layout::full_capacity(size, limit, FULL_BUDGET)
}

/// The render pipeline, the samplers and every surface's textures, shared by every instance of
/// [`PhotoPrimitive`]: Iced keeps one pipeline per primitive type, so the textures are keyed by the
/// [`SurfaceId`] each primitive carries. Each surface has one set of textures per layer: one
/// texture each unless a frame is larger than the device allows.
pub struct PhotoPipeline {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    linear: wgpu::Sampler,
    nearest: wgpu::Sampler,
    texture_format: wgpu::TextureFormat,
    /// The pass that writes mip levels, built with the pipeline so the first photograph to need
    /// them compiles nothing on the UI thread.
    mips: mips::MipPipeline,
    surfaces: HashMap<SurfaceId, SurfaceSlots>,
    /// Every surface's retiring allocations, which the shared budget counts.
    retiring: Arc<Retiring>,
    retirement_sender: std::sync::mpsc::Sender<Retired>,
    /// What this pipeline counts of its own texture work.
    figures: Arc<SurfaceFigures>,
    executor: luxforge_gpu::Executor,
}

impl std::ops::Deref for PhotoPipeline {
    type Target = luxforge_gpu::Executor;
    fn deref(&self) -> &Self::Target {
        &self.executor
    }
}
impl std::ops::DerefMut for PhotoPipeline {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.executor
    }
}

impl PhotoPipeline {
    /// Empty slots for a surface drawn for the first time, or again after it was released. Its
    /// last-drawn status starts as the pipeline's, so one surface shown alone wakes the desktop
    /// on exactly the status changes it always did.
    fn new_surface(&self) -> SurfaceSlots {
        let diagnostic = self.figures.diagnostics();
        let status = u8::from(diagnostic.drawn_photo_blank)
            | (u8::from(diagnostic.drawn_stale_photo) << 1)
            | (u8::from(diagnostic.drawn_path == Some(DrawingPath::Gpu)) << 2)
            | (u8::from(diagnostic.gpu_fallback.is_some()) << 3)
            | (u8::from(diagnostic.drawn_dissolve.is_some()) << 4)
            | (u8::from(matches!(
                diagnostic.gpu_fallback,
                Some(GpuFallback::BoundaryUploading { .. } | GpuFallback::Drawing)
            )) << 5)
            | (u8::from(diagnostic.drawn_rest.is_some()) << 6)
            | (u8::from(diagnostic.drawn_rest_dissolve.is_some()) << 7);
        SurfaceSlots {
            slots: [None, None, None, None],
            deferred_photo: false,
            retiring: Arc::default(),
            shown: false,
            drawn_status: AtomicU8::new(status),
            state: luxforge_gpu::State::default(),
            gpu_picture: None,
            rest_picture: None,
            overview_pictures: Vec::new(),
            gpu_outcome: None,
            gpu_hold: false,
            gpu_held_frame: false,
            gpu_tag: None,
            dissolving: None,
            gpu_marks: None,
            rest_dissolve: None,
            rest_frame: None,
            visible: None,
        }
    }

    fn retire(&self, surface: &SurfaceSlots, picture: Picture) {
        let bytes = picture.allocated_bytes;
        self.retiring.charge(bytes);
        surface.retiring.charge(bytes);
        self.figures
            .retirement_pending
            .fetch_add(1, Ordering::AcqRel);
        {
            let mut diagnostic = self.figures.diagnostics();
            diagnostic.retiring_bytes += bytes;
        }
        // The worker receives each retirement once. Admission bounds what can be charged at once
        // — per surface its current full allocation and one retiring, and for every surface
        // together the shared ceiling — so this queue is bounded without a timer.
        let retired = RetiredPicture {
            picture,
            surface: Arc::clone(&surface.retiring),
        };
        let figures = Arc::clone(&self.figures);
        let retiring = Arc::clone(&self.retiring);
        let finish = Retired::External(Box::new(move |failed| {
            finish_retirement(&figures, retired, &retiring, failed);
        }));
        if let Err(error) = self.retirement_sender.send(finish) {
            error.0.complete_external(true);
        }
    }

    /// Release a surface that is no longer shown: its charged photo allocation and its GPU-preview
    /// slot retire against their budgets, and its crop stage and overlays, which are not charged,
    /// go.
    fn release(&mut self, mut surface: SurfaceSlots) {
        if let Some(picture) = surface.slots[Layer::Photo.index()].take() {
            self.retire(&surface, picture);
        }
        self.release_gpu(&mut surface);
        self.release_rest(&mut surface);
        self.release_overview(&mut surface);
    }

    /// Every surface in the map. While `prepare` writes one it is out of the map, so these are
    /// then the other surfaces' bytes.
    fn resident_full_bytes(&self) -> u64 {
        self.surfaces.values().map(SurfaceSlots::full_bytes).sum()
    }

    fn publish_diagnostics(&self) {
        let mut diagnostic = self.figures.diagnostics();
        diagnostic.full_resident_bytes = self.resident_full_bytes();
        diagnostic.stage_resident_bytes = self
            .surfaces
            .values()
            .filter_map(|surface| surface.slots[Layer::Stage.index()].as_ref())
            .map(|picture| picture.allocated_bytes)
            .sum();
        diagnostic.mip_resident_bytes = self
            .surfaces
            .values()
            .filter_map(|surface| surface.slots[Layer::Photo.index()].as_ref())
            .map(|picture| picture.mip_bytes)
            .sum();
        diagnostic.mip_generations = self.figures.mip_generations.load(Ordering::Relaxed);
        diagnostic.photo_writes = self.figures.writes.load(Ordering::Relaxed);
        diagnostic.upload_bytes = self.figures.upload_bytes.load(Ordering::Relaxed);
    }

    fn defer(&self, surface: &mut SurfaceSlots) {
        self.figures.diagnostics().deferred_uploads += 1;
        surface.deferred_photo = true;
    }

    /// Take surface `id`'s slots out of the map for `write`, as `prepare` does, and publish the
    /// figures after.
    #[cfg(test)]
    fn with_surface<T>(
        &mut self,
        id: SurfaceId,
        write: impl FnOnce(&Self, &mut SurfaceSlots) -> T,
    ) -> T {
        let mut surface = self
            .surfaces
            .remove(&id)
            .unwrap_or_else(|| self.new_surface());
        let written = write(self, &mut surface);
        self.surfaces.insert(id, surface);
        self.publish_diagnostics();
        written
    }

    /// [`Self::write_slot`] on surface `id`.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        id: SurfaceId,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layer: Layer,
        frame: &Frame,
        content_id: Option<u64>,
        region_key: Option<RegionKey>,
    ) -> bool {
        self.with_surface(id, |pipeline, surface| {
            pipeline.write_slot(
                surface, device, queue, layer, frame, content_id, region_key, false,
            )
        })
    }

    /// Make `surface`'s textures for `layer` hold `frame`, creating them when the dimensions
    /// changed and writing the pixels when the version did. `surface` is out of the map.
    #[allow(clippy::too_many_arguments)]
    fn write_slot(
        &self,
        surface: &mut SurfaceSlots,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layer: Layer,
        frame: &Frame,
        content_id: Option<u64>,
        region_key: Option<RegionKey>,
        minified: bool,
    ) -> bool {
        let (width, height) = frame.size();
        // The device's limit, not the GPU's: Iced asks wgpu for its default limits, so this is
        // 8192 on the owner's Mac although the GPU could hold larger textures.
        let limit = device.limits().max_texture_dimension_2d;
        // A photograph drawn under half its size is held with mip levels when they may exist; see
        // [`mips`]. One that may not is the plain texture, drawn through the bilinear sampler.
        let chain = layer == Layer::Photo && minified && mips::admissible((width, height), limit);
        // A slot already holding this frame at this size writes nothing, unless it must now be
        // rebuilt with the mip levels it lacks.
        if surface.slots[layer.index()]
            .as_ref()
            .is_some_and(|picture| {
                picture.width == width
                    && picture.height == height
                    && picture.limit == limit
                    && (!chain || picture.mip_levels > 1)
                    && picture.matching_frame(frame, content_id, region_key)
            })
        {
            if layer == Layer::Photo && std::mem::take(&mut surface.deferred_photo) {
                wake_surface();
            }
            return true;
        }
        let reusable = surface.slots[layer.index()]
            .as_ref()
            // A crop stage is reserved at exactly its frame's size, so the display-size proxy a
            // draft shows at Fit never keeps the full-size texture an exact stage at a percentage
            // zoom allocated.
            .filter(|picture| layer != Layer::Stage || picture.capacity == (width, height))
            // A chain is cut for exactly the size it was allocated at, and a photograph that is
            // now minified but holds none is rebuilt with one; a chain, once held, is kept.
            .filter(|picture| picture.mip_levels == 1 || picture.capacity == (width, height))
            .filter(|picture| !chain || picture.mip_levels > 1)
            .and_then(|picture| picture.layouts_for((width, height), limit));
        let fresh = reusable.is_none();
        if fresh {
            let capacity = if chain {
                (width, height)
            } else if layer == Layer::Photo {
                full_capacity((width, height), limit)
            } else {
                (width, height)
            };
            let layouts = tile_layout(capacity, limit);
            let level_zero = allocated_bytes(&layouts);
            let mip_levels = if chain {
                mips::level_count(capacity)
            } else {
                1
            };
            // The chain is one tile's texture, so its levels follow from the one tile's size.
            let bytes = if chain {
                mips::chain_bytes(capacity, mip_levels)
            } else {
                level_zero
            };
            if layer == Layer::Photo {
                // At most this surface's current and one retiring full allocation may exist, and
                // every surface's together stay within the shared ceiling. While an older
                // retirement is in flight, or other surfaces hold the room, keep the current
                // texture drawable.
                match full_admission(
                    bytes,
                    surface.full_bytes(),
                    surface.retiring.full.load(Ordering::Acquire),
                    self.resident_full_bytes() + self.retiring.full_bytes.load(Ordering::Acquire),
                ) {
                    Admission::Reject => {
                        self.figures.diagnostics().rejected_full_uploads += 1;
                        return false;
                    }
                    Admission::Defer => {
                        self.defer(surface);
                        return false;
                    }
                    Admission::Admit => {}
                }
                if let Some(old) = surface.slots[layer.index()].take() {
                    self.retire(surface, old);
                }
            }
            let grid = tile_grid(capacity, limit);
            let tiles = layouts
                .into_iter()
                .map(|tile| self.tile(device, layer, tile, mip_levels))
                .collect();
            surface.slots[layer.index()] = Some(Picture {
                tiles,
                width,
                height,
                capacity,
                grid,
                limit,
                // No version can match until the pixels are written below.
                version: frame.version.wrapping_sub(1),
                content_id: None,
                region_key: None,
                allocated_bytes: bytes,
                mip_levels,
                mip_bytes: bytes - level_zero,
                mips_current: false,
            });
        }
        let Some(picture) = &mut surface.slots[layer.index()] else {
            return false;
        };
        if let Some(layouts) = reusable {
            picture.set_layouts((width, height), layouts);
        } else if let Some(layouts) = picture.layouts_for((width, height), limit) {
            picture.set_layouts((width, height), layouts);
        }
        if picture.matching_frame(frame, content_id, region_key) {
            if layer == Layer::Photo && std::mem::take(&mut surface.deferred_photo) {
                wake_surface();
            }
            return true;
        }
        upload_picture(
            queue,
            picture,
            frame,
            (layer == Layer::Photo).then_some(&self.figures.upload_bytes),
        );
        picture.version = frame.version;
        picture.content_id = content_id;
        picture.region_key = region_key;
        picture.mips_current = false;
        if layer == Layer::Photo {
            self.figures.writes.fetch_add(1, Ordering::Relaxed);
        }
        if layer == Layer::Photo && std::mem::take(&mut surface.deferred_photo) {
            // The prior retirement wake scheduled this prepare; one more app update observes the
            // newly drawn identity and removes the temporary updating label.
            wake_surface();
        }
        true
    }

    /// Write the mip levels of `surface`'s photograph when it has them, they do not yet hold its
    /// current pixels and it is drawn under half its size, which is the only draw that samples them.
    /// The passes are encoded and submitted here and never waited on.
    fn generate_mips(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: &mut SurfaceSlots,
        drawn: (f32, f32),
    ) {
        let Some(picture) = surface.slots[Layer::Photo.index()]
            .as_mut()
            .filter(|picture| picture.mip_levels > 1 && !picture.mips_current)
            .filter(|picture| mips::minified((picture.width, picture.height), drawn))
        else {
            return;
        };
        for tile in &picture.tiles {
            self.mips
                .generate(device, queue, &tile.texture, picture.mip_levels);
        }
        picture.mips_current = true;
        self.figures.mip_generations.fetch_add(1, Ordering::Relaxed);
    }

    /// One tile's texture, uniform and bindings, sampled as its layer is.
    fn tile(
        &self,
        device: &wgpu::Device,
        layer: Layer,
        layout: TileLayout,
        mip_levels: u32,
    ) -> Tile {
        let (width, height) = layout.texture_size();
        // Levels are written by render passes through an sRGB-typed view, so a texture of any
        // other format names that view.
        let chain = mip_levels > 1;
        let view_formats: &[wgpu::TextureFormat] =
            if chain && self.texture_format != mips::MIP_FORMAT {
                &[mips::MIP_FORMAT]
            } else {
                &[]
            };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("luxforge.photo_surface.texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mip_levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.texture_format,
            usage: {
                let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
                // A test reads its textures back.
                let usage = if cfg!(test) {
                    usage | wgpu::TextureUsages::COPY_SRC
                } else {
                    usage
                };
                if chain {
                    usage | wgpu::TextureUsages::RENDER_ATTACHMENT
                } else {
                    usage
                }
            },
            view_formats,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("luxforge.photo_surface.uniform"),
            size: UNIFORM_SIZE as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = if layer.nearest() {
            &self.nearest
        } else {
            &self.linear
        };
        let bindings = photo_bindings(device, &self.layout, &uniform, &view, sampler);
        Tile {
            layout,
            capacity: (width, height),
            texture,
            uniform,
            written_uniform: Mutex::new(None),
            bindings,
        }
    }
}

fn photo_bindings(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform: &wgpu::Buffer,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("luxforge.photo_surface.bindings"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

impl Drop for PhotoPipeline {
    fn drop(&mut self) {
        for (_, surface) in std::mem::take(&mut self.surfaces) {
            self.release(surface);
        }
        self.figures
            .draws
            .lock()
            .expect("surface draw identities lock")
            .clear();
        self.figures
            .clocks
            .lock()
            .expect("surface pass clocks lock")
            .clear();
        self.publish_diagnostics();
    }
}

/// Queue directly from the borrowed frame, in bounded chunks. The surface owns no pixel staging;
/// wgpu's backend staging is separate and measured in native GPU evidence. A tile's apron bytes
/// are included in the write count and allocated-byte admission.
fn upload_picture(
    queue: &wgpu::Queue,
    picture: &Picture,
    frame: &Frame,
    counted: Option<&AtomicU64>,
) {
    const UPLOAD_CHUNK: u64 = 8 * 1024 * 1024;
    for tile in &picture.tiles {
        let (tile_width, tile_height) = tile.layout.texture_size();
        let rows_per_chunk = (UPLOAD_CHUNK / (u64::from(tile_width) * 4)).max(1) as u32;
        let mut row = 0;
        while row < tile_height {
            let rows = rows_per_chunk.min(tile_height - row);
            let mut destination = tile.texture.as_image_copy();
            destination.origin.y = row;
            let mut source = tile.layout.copy_layout(frame.width);
            source.offset += u64::from(row) * u64::from(frame.width) * 4;
            source.rows_per_image = Some(rows);
            queue.write_texture(
                destination,
                (*frame.pixels).as_ref(),
                source,
                wgpu::Extent3d {
                    width: tile_width,
                    height: rows,
                    depth_or_array_layers: 1,
                },
            );
            if let Some(counted) = counted {
                counted.fetch_add(
                    u64::from(tile_width) * u64::from(rows) * 4,
                    Ordering::Relaxed,
                );
            }
            row += rows;
        }
        // The active raster may use only the upper-left part of a reusable bucket. The linear
        // sampler must see the active edge texel on both sides of that edge, just as it would in
        // an exactly sized texture. Copy one borrowed edge column/row into the unused border.
        let (capacity_width, capacity_height) = tile.capacity;
        if tile_width < capacity_width {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tile.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: tile_width,
                        y: 0,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                (*frame.pixels).as_ref(),
                wgpu::TexelCopyBufferLayout {
                    offset: (u64::from(tile.layout.texels[1]) * u64::from(frame.width)
                        + u64::from(tile.layout.texels[2] - 1))
                        * 4,
                    bytes_per_row: Some(frame.width * 4),
                    rows_per_image: Some(tile_height),
                },
                wgpu::Extent3d {
                    width: 1,
                    height: tile_height,
                    depth_or_array_layers: 1,
                },
            );
            if let Some(counted) = counted {
                counted.fetch_add(u64::from(tile_height) * 4, Ordering::Relaxed);
            }
        }
        if tile_height < capacity_height {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tile.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: tile_height,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                (*frame.pixels).as_ref(),
                wgpu::TexelCopyBufferLayout {
                    offset: (u64::from(tile.layout.texels[3] - 1) * u64::from(frame.width)
                        + u64::from(tile.layout.texels[0]))
                        * 4,
                    bytes_per_row: Some(frame.width * 4),
                    rows_per_image: Some(1),
                },
                wgpu::Extent3d {
                    width: tile_width,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            if let Some(counted) = counted {
                counted.fetch_add(u64::from(tile_width) * 4, Ordering::Relaxed);
            }
        }
        if tile_width < capacity_width && tile_height < capacity_height {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tile.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: tile_width,
                        y: tile_height,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                (*frame.pixels).as_ref(),
                wgpu::TexelCopyBufferLayout {
                    offset: (u64::from(tile.layout.texels[3] - 1) * u64::from(frame.width)
                        + u64::from(tile.layout.texels[2] - 1))
                        * 4,
                    bytes_per_row: Some(4),
                    rows_per_image: Some(1),
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            if let Some(counted) = counted {
                counted.fetch_add(4, Ordering::Relaxed);
            }
        }
    }
}

fn finish_retirement(
    figures: &SurfaceFigures,
    retired: RetiredPicture,
    retiring: &Retiring,
    failed: bool,
) {
    let bytes = retired.picture.allocated_bytes;
    drop(retired.picture);
    retiring.discharge(bytes);
    retired.surface.discharge(bytes);
    figures.retirement_pending.fetch_sub(1, Ordering::AcqRel);
    {
        let mut diagnostic = figures.diagnostics();
        diagnostic.retiring_bytes = diagnostic.retiring_bytes.saturating_sub(bytes);
        if failed {
            diagnostic.gpu_retirement_failures += 1;
        }
    }
    wake_surface();
}

fn wake_surface() {
    if let Some(waker) = RETIREMENT_WAKER
        .get()
        .and_then(|slot| slot.lock().ok().and_then(|guard| guard.clone()))
    {
        waker();
    }
}

/// A sampler clamped to the edge, filtering with `filter` both ways, as the image widget's
/// `FilterMethod` of the same name does.
fn sampler(device: &wgpu::Device, label: &str, filter: wgpu::FilterMode) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some(label),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        min_filter: filter,
        mag_filter: filter,
        mipmap_filter: filter,
        ..wgpu::SamplerDescriptor::default()
    })
}

impl shader::Pipeline for PhotoPipeline {
    /// The application's pipeline, which counts into the process-wide figures the desktop reads,
    /// its GPU stage refused when the launch refused it ([`refuse_gpu_stage`]).
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        Self::with_stage(
            device,
            queue,
            format,
            Arc::clone(process_figures()),
            gpu_preview::gpu_stage_refused(),
        )
    }

    /// Iced calls this at the end of every frame, after every primitive of the frame was prepared
    /// and encoded and before the frame is submitted. A surface the frame did not prepare is no
    /// longer on screen, so its slots are released here, by id, with no message and no timer: a
    /// closed or scrolled-away surface's textures retire at the end of the first frame without
    /// it. A surface every frame draws keeps its textures, and an unchanged frame on it is never
    /// uploaded again.
    fn trim(&mut self) {
        // A source no surface handed this frame retires, whatever else the frame drew.
        self.trim_source();
        let hidden: Vec<SurfaceId> = self
            .surfaces
            .iter_mut()
            .filter_map(|(id, surface)| (!std::mem::take(&mut surface.shown)).then_some(*id))
            .collect();
        if hidden.is_empty() {
            return;
        }
        for id in hidden {
            if let Some(surface) = self.surfaces.remove(&id) {
                self.release(surface);
            }
        }
        self.figures
            .draws
            .lock()
            .expect("surface draw identities lock")
            .retain(|id, _| self.surfaces.contains_key(id));
        self.figures
            .clocks
            .lock()
            .expect("surface pass clocks lock")
            .retain(|id, _| self.surfaces.contains_key(id));
        self.publish_diagnostics();
    }
}

impl PhotoPipeline {
    /// A pipeline that counts its texture work into `figures`, its GPU stage available wherever
    /// the device can run it, whatever the process's launch refused: a test's, or a headless
    /// surface's ([`luxforge_gpu::headless`]).
    #[cfg(test)]
    fn with_figures(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        figures: Arc<SurfaceFigures>,
    ) -> Self {
        Self::with_stage(device, queue, format, figures, false)
    }

    /// A pipeline that counts its texture work into `figures`, its GPU stage refused when
    /// `refused`: the stage's capability check then answers unavailable ([`GpuStageState`]).
    fn with_stage(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        figures: Arc<SurfaceFigures>,
        refused: bool,
    ) -> Self {
        #[cfg(test)]
        luxforge_gpu::qualification::install_reference_encoding();
        // The toolkit gamma corrects exactly when it chose an sRGB target, and stores image pixels
        // in an sRGB-typed texture when it does. Matching that is what makes a frame's byte land
        // on the surface as the image widget lands it.
        let texture_format = if format.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let linear = sampler(
            device,
            "luxforge.photo_surface.sampler",
            wgpu::FilterMode::Linear,
        );
        let nearest = sampler(
            device,
            "luxforge.photo_surface.overlay_sampler",
            wgpu::FilterMode::Nearest,
        );
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("luxforge.photo_surface.layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    // The fragment stage reads the bright rectangle and the dim opacity.
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("luxforge.photo_surface.shader"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(include_str!(
                "photo_surface.wgsl"
            ))),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("luxforge.photo_surface.pipeline_layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("luxforge.photo_surface.pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // The image pipeline's own blend state, so an overlay's translucent cells and a
                    // dimmed stage composite the same way. A photograph's raster is opaque, where
                    // this is a replacement.
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::SrcAlpha,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: None,
            // The pass a custom primitive draws into is the frame itself, which is not
            // multisampled; the toolkit resolves its own antialiased meshes separately.
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let retiring = Arc::new(Retiring::default());
        // One worker retires preview resources and the UI's independently charged photographs.
        let executor = luxforge_gpu::Executor::with_stage(
            device,
            queue,
            format,
            Arc::clone(&figures.signals),
            refused,
        );
        let retirement_sender = executor.retirement_sender.clone();
        Self {
            pipeline,
            layout,
            linear,
            nearest,
            texture_format,
            mips: mips::MipPipeline::new(device),
            surfaces: HashMap::new(),
            retiring,
            retirement_sender,
            figures,
            executor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_test_macros::slow;

    fn raster(width: u32, height: u32, version: u64) -> Frame {
        let pixels = Arc::new(vec![0u8; (width * height * 4) as usize]);
        Frame::new(pixels, width, height, version).expect("a whole raster")
    }

    /// A scrolled percentage view's placement is stamped at its scroll offset, the pan, when it is
    /// first drawn there: a redraw in place keeps the stamp, a pan stamps it anew.
    #[test]
    fn a_scrolled_view_is_stamped_at_its_pan_when_first_drawn_there() {
        let bounds = Rectangle::new(Point::new(0.0, 0.0), Size::new(6000.0, 4000.0));
        let scrolled = |x: f32, y: f32| {
            let viewport = Rectangle::new(Point::new(x, y), Size::new(1200.0, 800.0));
            visible_placement(
                Base::Photo(Placement::Fill),
                (12000, 8000),
                bounds,
                viewport,
            )
            .expect("a visible part")
            .offset
        };
        let start = Instant::now();
        let first = ViewDrawn::stamp(None, scrolled(812.4, 300.0), || start);
        assert_eq!(first.origin, [812, 300]);
        let later = start + std::time::Duration::from_millis(5);
        assert_eq!(
            ViewDrawn::stamp(Some(first), scrolled(812.4, 300.0), || later),
            first,
            "a redraw in place keeps its first draw"
        );
        let panned = ViewDrawn::stamp(Some(first), scrolled(700.0, 410.0), || later);
        assert_eq!((panned.origin, panned.at), ([700, 410], later));
        // A picture centred inside the view at Fit has a negative origin on the axis it leaves.
        let fit = Rectangle::new(Point::ORIGIN, Size::new(1200.0, 800.0));
        let inside = visible_placement(Base::Photo(Placement::Contain), (400, 400), fit, fit)
            .expect("a visible part");
        assert_eq!(
            ViewDrawn::stamp(None, inside.offset, || start).origin,
            [-200, 0]
        );
    }

    #[test]
    fn comparison_reveal_clips_without_changing_image_placement() {
        let pixels = Arc::new(vec![200u8; 4]);
        let frame = Frame::new(pixels.clone(), 1, 1, 17).unwrap();
        let surface = photo_surface(
            SurfaceId::new(9),
            &frame,
            Placement::Contain,
            Length::Fill,
            Length::Fill,
        )
        .exact_stage((6000, 4000));
        let bounds = Rectangle::new(Point::new(20.0, 10.0), Size::new(600.0, 500.0));
        let whole = surface.visible(bounds, bounds).unwrap();
        let split = surface.reveal_from(0.25).visible(bounds, bounds).unwrap();
        assert_eq!(split.clip.x, 170.0);
        assert_eq!(
            split.clip.position() + split.offset,
            whole.clip.position() + whole.offset
        );
        assert_eq!(split.size, whole.size);
        let hidden = photo_surface(
            SurfaceId::new(9),
            &frame,
            Placement::Fill,
            Length::Fill,
            Length::Fill,
        )
        .reveal_from(1.0);
        assert!(hidden.visible(bounds, bounds).is_none());
        let zoomed = photo_surface(
            SurfaceId::new(9),
            &frame,
            Placement::Fill,
            Length::Fill,
            Length::Fill,
        )
        .reveal_from(0.5);
        let bounds = Rectangle::new(Point::new(-2400.0, -1000.0), Size::new(6000.0, 4000.0));
        let viewport = Rectangle::new(Point::ORIGIN, Size::new(900.0, 700.0));
        let split = zoomed.visible(bounds, viewport).unwrap();
        assert_eq!(split.clip.x, 600.0);
        assert_eq!(split.clip.position() + split.offset, bounds.position());
        assert_eq!(split.size, bounds.size());
        assert_eq!(frame.version(), 17);
        assert!(
            Arc::strong_count(&pixels) > 1,
            "the raster allocation is shared"
        );
    }

    /// A region's overlay is placed by its stage's ratio, and its clip lands on the region it
    /// describes.
    #[test]
    fn a_region_overlay_is_placed_by_its_stage_ratio() {
        let overlay = RegionOverlay::new(
            raster(10, 10, 11),
            [500, 200, 1001, 665],
            (1001, 665),
            (1001, 665),
            3,
            8,
        )
        .expect("full-stage overlay grid");
        let grid_tile = tile_layout((10, 10), 8192)[0];
        assert_eq!(
            overlay.key().placement(grid_tile, (10, 10)),
            [500.0 / 1001.0, 200.0 / 665.0, 1.0, 1.0],
        );
        let clip = region_physical_rect([0.0, 0.0, 1001.0, 665.0], overlay.key());
        assert_eq!(clip[0], 500.0);
        assert!(
            RegionOverlay::new(
                raster(4, 2, 8),
                [20, 10, 1002, 30],
                (1001, 665),
                (1001, 665),
                3,
                8
            )
            .is_none(),
            "a rectangle past its stage"
        );
    }

    const MIB: u64 = 1024 * 1024;

    /// Alone, a surface keeps the rule the ceiling was accepted for: its current and one retiring
    /// full allocation, each within 512 MiB.
    #[test]
    fn one_surface_keeps_its_current_and_one_retiring_full_allocation() {
        assert_eq!(full_admission(512 * MIB, 512 * MIB, 0, 0), Admission::Admit);
        // However small, not while its previous replacement still retires,
        assert_eq!(full_admission(MIB, MIB, 1, MIB), Admission::Defer);
        // and never past one allocation's cap.
        assert_eq!(full_admission(512 * MIB + 1, 0, 0, 0), Admission::Reject);
    }

    /// A second surface draws from the one photo-texture budget rather than doubling it, and an
    /// allocation that would pass it waits instead of taking another surface's room.
    #[test]
    fn a_second_surface_draws_from_the_shared_photo_budget_rather_than_doubling_it() {
        // The first surface holds 512 MiB and retires another 512: the second has no room yet,
        assert_eq!(full_admission(MIB, 0, 0, 1024 * MIB), Admission::Defer);
        // and once that retirement ends it may take the other half.
        assert_eq!(full_admission(512 * MIB, 0, 0, 512 * MIB), Admission::Admit);
        // Then neither may replace a 512 MiB picture with another: the one that asks keeps
        // drawing what it has.
        assert_eq!(
            full_admission(512 * MIB, 512 * MIB, 0, 512 * MIB),
            Admission::Defer
        );
        // A display-sized second surface still fits beside a full-size first.
        assert_eq!(
            full_admission(32 * MIB, 16 * MIB, 0, 512 * MIB + 16 * MIB),
            Admission::Admit
        );
    }

    #[test]
    fn a_raster_is_refused_unless_the_buffer_matches_its_dimensions() {
        let pixels = Arc::new(vec![0u8; 16]);
        assert_eq!(
            raster(2, 2, 7).size(),
            (2, 2),
            "four RGBA pixels are a 2x2 raster"
        );
        assert_eq!(raster(2, 2, 7).version(), 7);
        for (width, height) in [(2, 3), (3, 2), (0, 2), (2, 0)] {
            assert!(
                Frame::new(pixels.clone(), width, height, 1).is_none(),
                "{width}x{height}"
            );
        }
        // Any buffer that holds the bytes will do, taken as it is: a painted overlay's own `Vec`.
        assert!(Frame::new(Arc::new(vec![0u8; 16]), 2, 2, 1).is_some());
    }

    /// Contain is the toolkit's own rule: the largest rectangle of the raster's ratio that fits,
    /// centred in the bounds. This is the Fit view, and it is where the thirds overlay and the
    /// pointer mapping in `view::canvas` expect the photograph to be.
    #[test]
    fn contain_centres_the_largest_fitting_rectangle() {
        let bounds = Rectangle::new(Point::new(10.0, 20.0), Size::new(400.0, 400.0));
        let rect = placement_rect(Placement::Contain, (200, 100), bounds).expect("a rectangle");
        assert_eq!((rect.width, rect.height), (400.0, 200.0));
        assert_eq!((rect.x, rect.y), (10.0, 120.0));
        // A taller-than-wide raster is bounded by the width instead, and still centred.
        let rect = placement_rect(Placement::Contain, (100, 400), bounds).expect("a rectangle");
        assert_eq!((rect.width, rect.height), (100.0, 400.0));
        assert_eq!((rect.x, rect.y), (160.0, 20.0));
        // The raster's own ratio decides, never the widget's: a proxy of the same picture lands in
        // the same rectangle as the exact render, to within its own rounding.
        let exact = placement_rect(Placement::Contain, (6000, 4000), bounds).expect("a rectangle");
        let proxy = placement_rect(Placement::Contain, (1200, 800), bounds).expect("a rectangle");
        assert_eq!((exact.x, exact.y), (proxy.x, proxy.y));
        assert_eq!((exact.width, exact.height), (proxy.width, proxy.height));
    }

    /// A Fit photograph given its exact stage lands on the stage's snapped rectangle whichever
    /// texture it draws. The case is a committed 16:9 crop of a Canon 90D at Fit on the 2x
    /// 1440 × 900 window: a 6558 × 3688 output whose display proxy is 1715 × 964, in the 858 × 754
    /// Fit area at (261, 64). The proxy's rounded ratio draws it half a physical row shorter, a
    /// quarter row at each edge, which moves both snapped edges a row inwards; placed by its own
    /// size it left a canvas-coloured row inside the recorded [522, 399, 2238, 1365] at the top
    /// and the bottom.
    #[test]
    fn a_fit_proxy_lands_on_its_exact_stage_rectangle() {
        let bounds = Rectangle::new(Point::new(261.0, 64.0), Size::new(858.0, 754.0));
        let window = Rectangle::new(Point::ORIGIN, Size::new(1440.0, 900.0));
        let (stage, proxy) = ((6558, 3688), (1715, 964));
        let frame = |(width, height): (u32, u32)| {
            Frame::new(
                Arc::new(vec![0u8; (width * height * 4) as usize]),
                width,
                height,
                1,
            )
            .expect("a frame")
        };
        let drawn = |surface: PhotoSurface| {
            let visible = surface.visible(bounds, window).expect("a visible photo");
            let (_, destination) = physical_rects(visible.clip, visible.offset, visible.size, 2.0);
            snapped(destination).map(|edge| edge as i64)
        };
        let fit = |raster: (u32, u32)| {
            photo_surface(
                SurfaceId::new(0),
                &frame(raster),
                Placement::Contain,
                Length::Fill,
                Length::Fill,
            )
        };
        let recorded = [522, 399, 2238, 1365];
        assert_eq!(drawn(fit(stage)), recorded, "the exact render");
        assert_eq!(drawn(fit(proxy).exact_stage(stage)), recorded, "the proxy");
        // Placed by its own size, the proxy lands a row inside at the top and the bottom.
        assert_eq!(drawn(fit(proxy)), [522, 400, 2238, 1364]);
        // A percentage view is placed by its own full stage, whatever exact stage it is given.
        let percent = viewport_surface(
            SurfaceId::new(0),
            None,
            0,
            stage,
            Placement::Fill,
            Length::Fill,
            Length::Fill,
        )
        .exact_stage(proxy);
        assert_eq!(percent.placed_size(), Some(stage));
    }

    /// Fill takes the whole widget, whatever the raster's size: at a percentage the widget is
    /// already the exact stage's displayed box, and the texture in it may be a smaller proxy.
    #[test]
    fn fill_takes_the_whole_widget_whatever_the_raster_measures() {
        let bounds = Rectangle::new(Point::new(5.0, 7.0), Size::new(300.0, 200.0));
        for size in [(6000, 4000), (1200, 800), (10, 10000)] {
            let rect = placement_rect(Placement::Fill, size, bounds).expect("a rectangle");
            assert_eq!((rect.x, rect.y), (bounds.x, bounds.y), "{size:?}");
            assert_eq!(
                (rect.width, rect.height),
                (bounds.width, bounds.height),
                "{size:?}"
            );
        }
    }

    /// Nothing is placed where there is no room, and nothing is placed for a raster with no pixels.
    #[test]
    fn a_surface_with_no_room_places_nothing() {
        let bounds = Rectangle::new(Point::new(0.0, 0.0), Size::new(400.0, 400.0));
        for empty in [
            Rectangle::new(Point::new(0.0, 0.0), Size::new(0.0, 400.0)),
            Rectangle::new(Point::new(0.0, 0.0), Size::new(400.0, 0.0)),
            Rectangle::new(Point::new(f32::NAN, 0.0), Size::new(400.0, 400.0)),
        ] {
            assert!(placement_rect(Placement::Contain, (200, 100), empty).is_none());
        }
        assert!(placement_rect(Placement::Contain, (0, 100), bounds).is_none());
    }

    /// The uniform block is the six rectangles the shader reads, in order, as little-endian floats:
    /// the viewport, the destination, the tile's region, its texels, the bright rectangle and the
    /// turn, twenty-four floats in ninety-six bytes, which is what each tile's buffer is sized for.
    #[test]
    fn the_uniform_block_is_the_viewport_destination_region_texels_bright_then_turn() {
        let rectangles: [[f32; 4]; 6] =
            std::array::from_fn(|row| std::array::from_fn(|column| (row * 4 + column + 1) as f32));
        let bytes = uniform_bytes(rectangles);
        assert_eq!(bytes.len(), UNIFORM_SIZE);
        let read = |index: usize| {
            f32::from_le_bytes(
                bytes[index * 4..index * 4 + 4]
                    .try_into()
                    .expect("four bytes"),
            )
        };
        for index in 0..24 {
            assert_eq!(read(index), index as f32 + 1.0);
        }
    }

    /// The device limit Iced asks wgpu for: its default, whatever the GPU could do.
    const LIMIT: u32 = 8192;

    /// A raster within the limit — every display proxy, and every exact render up to 8192 pixels a
    /// side — is one tile holding all of it, drawing all of it, with the whole texture as its
    /// texels: the uniform is exactly the single texture's, so nothing about the Fit view or a
    /// 24 MP exact render changes.
    #[test]
    fn a_raster_within_the_limit_is_one_texture() {
        for size in [
            (1, 1),
            (1716, 1144),
            (6000, 4000),
            (8192, 5461),
            (4000, 8192),
        ] {
            let tiles = tile_layout(size, LIMIT);
            assert_eq!(
                tiles,
                vec![TileLayout {
                    content: [0, 0, size.0, size.1],
                    texels: [0, 0, size.0, size.1],
                }],
                "{size:?}"
            );
            let (region, texels) = tiles[0].placement(size, tiles[0].texture_size());
            assert_eq!(region, [0.0, 0.0, 1.0, 1.0], "{size:?}");
            assert_eq!(texels, [0.0, 0.0, 1.0, 1.0], "{size:?}");
            let copy = tiles[0].copy_layout(size.0);
            assert_eq!(copy.offset, 0);
            assert_eq!(copy.bytes_per_row, Some(size.0 * 4));
            assert_eq!(copy.rows_per_image, Some(size.1));
        }
    }

    /// Larger rasters are cut into a grid whose textures all fit the limit, whose contents
    /// partition the raster exactly, and whose textures overlap each neighbour by the one pixel the
    /// linear filter reads across a seam.
    #[test]
    #[slow]
    fn a_large_raster_is_cut_into_tiles_that_fit_and_partition_it() {
        for (size, limit, grid) in [
            ((10000, 6000), LIMIT, (2, 1)),
            ((9504, 6336), LIMIT, (2, 1)),
            ((11648, 8736), LIMIT, (2, 2)),
            ((8193, 8193), LIMIT, (2, 2)),
            ((250, 99), 100, (3, 1)),
            ((7, 7), 3, (7, 7)),
        ] {
            let tiles = tile_layout(size, limit);
            assert_eq!(tiles.len(), grid.0 * grid.1, "{size:?} at {limit}");
            let mut covered = vec![0u8; (size.0 * size.1) as usize];
            for tile in &tiles {
                let (width, height) = tile.texture_size();
                assert!(width <= limit && height <= limit, "{tile:?} at {limit}");
                let [x0, y0, x1, y1] = tile.content;
                let [tx0, ty0, tx1, ty1] = tile.texels;
                // The texels are the content plus one pixel wherever there is a neighbour, and
                // never beyond the raster.
                assert_eq!(tx0, x0.saturating_sub(1), "{tile:?}");
                assert_eq!(ty0, y0.saturating_sub(1), "{tile:?}");
                assert_eq!(tx1, (x1 + 1).min(size.0), "{tile:?}");
                assert_eq!(ty1, (y1 + 1).min(size.1), "{tile:?}");
                for y in y0..y1 {
                    for x in x0..x1 {
                        covered[(y * size.0 + x) as usize] += 1;
                    }
                }
                // The copy reads the tile's own first pixel out of the shared raster.
                let copy = tile.copy_layout(size.0);
                assert_eq!(
                    copy.offset,
                    (u64::from(ty0) * u64::from(size.0) + u64::from(tx0)) * 4
                );
                assert_eq!(copy.bytes_per_row, Some(size.0 * 4));
                assert_eq!(copy.rows_per_image, Some(height));
            }
            assert!(
                covered.iter().all(|count| *count == 1),
                "{size:?} at {limit}: every pixel is drawn by exactly one tile"
            );
        }
    }

    /// Neighbouring tiles cut their quads from the same destination with the same fraction, so
    /// they share their edge exactly; and each maps the screen to the raster exactly as one texture
    /// would, including the apron pixel it holds beyond the edge.
    #[test]
    fn tiles_meet_exactly_and_sample_the_raster_as_one_texture_would() {
        let size = (10000, 6000);
        let tiles = tile_layout(size, LIMIT);
        let (left, right) = (tiles[0], tiles[1]);
        assert_eq!(left.content, [0, 0, 5000, 6000]);
        assert_eq!(right.content, [5000, 0, 10000, 6000]);
        assert_eq!(left.texels, [0, 0, 5001, 6000]);
        assert_eq!(right.texels, [4999, 0, 10000, 6000]);
        let (left_region, left_texels) = left.placement(size, left.texture_size());
        let (right_region, right_texels) = right.placement(size, right.texture_size());
        assert_eq!(left_region[2], right_region[0], "one shared edge");
        assert_eq!(left_region, [0.0, 0.0, 0.5, 1.0]);
        // Texture coordinates of the content, in each tile's own texture.
        assert_eq!(left_texels[2] * 5001.0, 5000.0);
        assert_eq!(right_texels[0] * 5001.0, 1.0);
        // What the vertex shader does, on the CPU: a screen x inside a tile's quad maps to the same
        // raster x through either the tile or the whole picture.
        let destination = [-2400.0f32, 0.0, 160000.0, 96000.0];
        let (top_left, bottom_right) = (
            destination[0].round_ties_even(),
            (destination[0] + destination[2]).round_ties_even(),
        );
        let mix = |a: f32, b: f32, t: f32| a * (1.0 - t) + b * t;
        for (tile, region, texels) in [
            (left, left_region, left_texels),
            (right, right_region, right_texels),
        ] {
            let (start, end) = (
                mix(top_left, bottom_right, region[0]),
                mix(top_left, bottom_right, region[2]),
            );
            for fraction in [0.0f32, 0.25, 0.5, 0.999] {
                let screen = mix(start, end, fraction);
                let u = mix(texels[0], texels[2], fraction);
                let through_tile = tile.texels[0] as f32 + u * tile.texture_size().0 as f32;
                let whole = (screen - top_left) / (bottom_right - top_left) * size.0 as f32;
                assert!(
                    (through_tile - whole).abs() < 1e-2,
                    "{tile:?} at {fraction}: {through_tile} against {whole}"
                );
            }
        }
    }

    /// `rect` moved by `by`, which is what the renderer does to a primitive's rectangle under a
    /// scrollable's translation.
    fn translated(rect: Rectangle, by: Vector) -> Rectangle {
        Rectangle::new(rect.position() + by, rect.size())
    }

    /// The physical corners the vertex shader snaps a destination to: WGSL's `round`, which breaks
    /// ties to even.
    fn snapped(rect: [f32; 4]) -> [f32; 4] {
        [
            rect[0].round_ties_even(),
            rect[1].round_ties_even(),
            (rect[0] + rect[2]).round_ties_even(),
            (rect[1] + rect[3]).round_ties_even(),
        ]
    }

    /// What drawing the whole widget gives: the render pass's viewport at its full bounds and
    /// the picture placed inside them, in physical pixels.
    fn whole_widget(
        placement: Placement,
        raster: (u32, u32),
        bounds: Rectangle,
        scale: f32,
    ) -> ([f32; 4], [f32; 4]) {
        let destination = placement_rect(placement, raster, bounds).expect("a rectangle");
        (
            [
                bounds.x * scale,
                bounds.y * scale,
                bounds.width * scale,
                bounds.height * scale,
            ],
            [
                destination.x * scale,
                destination.y * scale,
                destination.width * scale,
                destination.height * scale,
            ],
        )
    }

    fn close(actual: [f32; 4], expected: [f32; 4], tolerance: f32) -> bool {
        actual
            .iter()
            .zip(expected)
            .all(|(actual, expected)| (actual - expected).abs() <= tolerance)
    }

    /// At Fit, and at any zoom whose box fits the window, the whole widget is visible: it is drawn
    /// with its own bounds, and the picture lands on exactly the physical pixels drawing the whole
    /// widget gives it. The only difference allowed is float rounding in the last bit, which never
    /// moves a snapped corner.
    #[test]
    fn a_fully_visible_widget_draws_where_the_whole_widget_did() {
        let window = Rectangle::new(Point::ORIGIN, Size::new(1440.0, 900.0));
        for (placement, bounds) in [
            (
                Placement::Contain,
                Rectangle::new(Point::new(264.0, 64.0), Size::new(892.5, 771.25)),
            ),
            (
                Placement::Contain,
                Rectangle::new(Point::new(20.0, 20.0), Size::new(1400.0, 860.0)),
            ),
            (
                Placement::Fill,
                Rectangle::new(Point::new(333.5, 71.0), Size::new(240.0, 160.0)),
            ),
        ] {
            for raster in [(6000, 4000), (1813, 1209), (480, 320), (4000, 6000)] {
                for scale in [1.0, 1.5, 2.0] {
                    let visible = visible_placement(Base::Photo(placement), raster, bounds, window)
                        .expect("a visible widget");
                    assert_eq!(visible.clip, bounds, "the whole widget is on screen");
                    let (viewport, destination) =
                        physical_rects(visible.clip, visible.offset, visible.size, scale);
                    let (whole_viewport, whole_destination) =
                        whole_widget(placement, raster, bounds, scale);
                    let case = format!("{placement:?} {raster:?} at {scale}x in {bounds:?}");
                    assert_eq!(viewport, whole_viewport, "{case}");
                    assert!(
                        close(destination, whole_destination, 1e-3),
                        "{case}: {destination:?} against {whole_destination:?}"
                    );
                    assert_eq!(snapped(destination), snapped(whole_destination), "{case}");
                }
            }
        }
    }

    /// A widget only partly on screen — the viewport it is drawn in covers some of it — is drawn
    /// with that part alone, and the picture keeps the place the whole widget gives it.
    #[test]
    fn a_partly_covered_widget_places_the_picture_as_the_whole_widget_does() {
        let bounds = Rectangle::new(Point::new(20.0, 20.0), Size::new(1400.0, 860.0));
        let viewport = Rectangle::new(Point::ORIGIN, Size::new(700.0, 450.0));
        let visible = visible_placement(
            Base::Photo(Placement::Contain),
            (6000, 4000),
            bounds,
            viewport,
        )
        .expect("visible");
        assert_eq!(
            visible.clip,
            Rectangle::new(Point::new(20.0, 20.0), Size::new(680.0, 430.0))
        );
        let (viewport, destination) =
            physical_rects(visible.clip, visible.offset, visible.size, 2.0);
        assert_eq!(viewport, [40.0, 40.0, 1360.0, 860.0]);
        let (_, whole) = whole_widget(Placement::Contain, (6000, 4000), bounds, 2.0);
        assert!(close(destination, whole, 1e-3), "{destination:?}");
        assert_eq!(snapped(destination), snapped(whole));
    }

    /// Inside the percent-zoom scrollable the widget is the whole displayed box, and its origin is
    /// far above and left of the screen once scrolled. The scrollable hands its content the visible
    /// region shifted by the scroll offset and draws it translated back, so the primitive is drawn
    /// with the region itself, and the picture lands exactly where the whole translated box would
    /// have put it: the scroll offset, in physical pixels, at the region's corner.
    #[test]
    fn a_scrolled_widget_is_drawn_through_its_visible_part_at_the_same_place() {
        // A 6000 x 4000 exact render at 100% on a 2x display: a 3000 x 2000 logical box inside a
        // scrollable showing 960 x 820 at (300, 40).
        let scale = 2.0;
        let raster = (6000, 4000);
        let region = Rectangle::new(Point::new(300.0, 40.0), Size::new(960.0, 820.0));
        let bounds = Rectangle::new(region.position(), Size::new(3000.0, 2000.0));
        for scroll in [
            Vector::new(0.0, 0.0),
            Vector::new(1500.0, 900.0),
            Vector::new(2040.0, 1180.0),
            Vector::new(733.25, 17.5),
        ] {
            let visible = visible_placement(
                Base::Photo(Placement::Fill),
                raster,
                bounds,
                region + scroll,
            )
            .expect("a visible widget");
            assert_eq!(visible.clip, region + scroll, "{scroll:?}: all photo");
            assert_eq!(visible.offset, -scroll, "{scroll:?}");
            let drawn = translated(visible.clip, -scroll);
            assert_eq!(drawn, region, "{scroll:?}");
            let (viewport, destination) =
                physical_rects(drawn, visible.offset, visible.size, scale);
            assert_eq!(viewport, [600.0, 80.0, 1920.0, 1640.0], "{scroll:?}");
            let (_, whole) =
                whole_widget(Placement::Fill, raster, translated(bounds, -scroll), scale);
            assert_eq!(destination, whole, "{scroll:?}");
            // The region's first physical pixel shows the texel the scroll offset names: one
            // texel per physical pixel at 100%.
            let texel = (
                (viewport[0] - destination[0]) / destination[2] * raster.0 as f32,
                (viewport[1] - destination[1]) / destination[3] * raster.1 as f32,
            );
            assert_eq!(texel, (scroll.x * scale, scroll.y * scale), "{scroll:?}");
        }
    }

    /// The case that motivated drawing the visible part alone: a 9504 x 6336 photograph at 1600%
    /// on a 2x display is a box of 152064 x 101376 physical pixels, far beyond the 8192 a side the
    /// device allows a viewport and beyond the twice-that range its position may take. Wherever it
    /// is scrolled, the viewport handed to wgpu is the photo region of the window, and the picture
    /// still maps the scrolled texel to the region's corner.
    #[test]
    fn a_60_mp_photograph_at_1600_percent_keeps_the_gpu_viewport_inside_the_window() {
        let limit = LIMIT as f32;
        let scale = 2.0;
        let raster = (9504, 6336);
        let zoom = 16.0;
        let window = Size::new(1440.0 * scale, 900.0 * scale);
        let region = Rectangle::new(Point::new(252.0, 44.0), Size::new(936.0, 812.0));
        let size = Size::new(
            raster.0 as f32 * zoom / scale,
            raster.1 as f32 * zoom / scale,
        );
        let bounds = Rectangle::new(region.position(), size);
        // What the toolkit's shader widget would hand over: every one of these fails
        // wgpu's viewport validation.
        assert!(bounds.width * scale > limit && bounds.height * scale > limit);
        let far = Vector::new(size.width - region.width, size.height - region.height);
        assert!((region.x - far.x) * scale < -2.0 * limit);
        for scroll in [Vector::new(0.0, 0.0), far * 0.5, far] {
            let visible = visible_placement(
                Base::Photo(Placement::Fill),
                raster,
                bounds,
                region + scroll,
            )
            .expect("a visible widget");
            let drawn = translated(visible.clip, -scroll);
            let (viewport, destination) =
                physical_rects(drawn, visible.offset, visible.size, scale);
            let case = format!("scrolled {scroll:?}: viewport {viewport:?}");
            // Within the window, so within every limit wgpu checks: its size, and its position
            // within twice the texture limit of the origin.
            assert!(
                viewport[0] >= 0.0
                    && viewport[1] >= 0.0
                    && viewport[0] + viewport[2] <= window.width
                    && viewport[1] + viewport[3] <= window.height,
                "{case}"
            );
            assert!(viewport[2] <= limit && viewport[3] <= limit, "{case}");
            assert_eq!(drawn, region, "{case}: the region is all photo");
            // The picture is the whole zoomed extent, placed by the scroll offset.
            assert_eq!(
                [destination[2], destination[3]],
                [raster.0 as f32 * zoom, raster.1 as f32 * zoom]
            );
            let expected = [(region.x - scroll.x) * scale, (region.y - scroll.y) * scale];
            // Float rounding at these magnitudes is a few hundredths of a physical pixel.
            assert!(
                (destination[0] - expected[0]).abs() < 0.05
                    && (destination[1] - expected[1]).abs() < 0.05,
                "{case}: {destination:?} against {expected:?}"
            );
            // The texel at the region's centre is the one the scroll puts there, to within a
            // hundredth of a texel.
            let centre = (
                viewport[0] + viewport[2] / 2.0,
                viewport[1] + viewport[3] / 2.0,
            );
            let texel = (
                (centre.0 - destination[0]) / destination[2] * raster.0 as f32,
                (centre.1 - destination[1]) / destination[3] * raster.1 as f32,
            );
            let wanted = (
                (scroll.x + region.width / 2.0) * scale / zoom,
                (scroll.y + region.height / 2.0) * scale / zoom,
            );
            assert!(
                (texel.0 - wanted.0).abs() < 0.01 && (texel.1 - wanted.1).abs() < 0.01,
                "{case}: texel {texel:?}, expected {wanted:?}"
            );
        }
    }

    /// Nothing is drawn for a widget scrolled wholly out of view, or for a raster with no pixels.
    #[test]
    fn a_widget_out_of_view_draws_nothing() {
        let bounds = Rectangle::new(Point::ORIGIN, Size::new(3000.0, 2000.0));
        for viewport in [
            Rectangle::new(Point::new(3000.0, 0.0), Size::new(900.0, 800.0)),
            Rectangle::new(Point::new(-900.0, 0.0), Size::new(900.0, 800.0)),
            Rectangle::new(Point::new(0.0, 2000.0), Size::new(900.0, 800.0)),
        ] {
            assert!(
                visible_placement(Base::Photo(Placement::Fill), (6000, 4000), bounds, viewport)
                    .is_none(),
                "{viewport:?}"
            );
        }
        assert!(
            visible_placement(Base::Photo(Placement::Fill), (0, 4000), bounds, bounds).is_none()
        );
    }

    /// What the vertex shader does to one corner of one tile, on the CPU: the destination's corners
    /// snapped when asked, the tile's part of it, then, for a turned stage, the corner turned about
    /// the destination's centre.
    fn vertex(
        destination: [f32; 4],
        region: [f32; 4],
        turn: [f32; 4],
        corner: (f32, f32),
    ) -> (f32, f32) {
        let snap = |value: f32| {
            if turn[3] > 0.5 {
                value.round_ties_even()
            } else {
                value
            }
        };
        let (left, top) = (snap(destination[0]), snap(destination[1]));
        let (right, bottom) = (
            snap(destination[0] + destination[2]),
            snap(destination[1] + destination[3]),
        );
        let mix = |a: f32, b: f32, t: f32| a * (1.0 - t) + b * t;
        let start = (mix(left, right, region[0]), mix(top, bottom, region[1]));
        let end = (mix(left, right, region[2]), mix(top, bottom, region[3]));
        let position = (mix(start.0, end.0, corner.0), mix(start.1, end.1, corner.1));
        if turn[0] == 0.0 {
            return position;
        }
        let centre = ((left + right) * 0.5, (top + bottom) * 0.5);
        let (dx, dy) = (position.0 - centre.0, position.1 - centre.1);
        (
            centre.0 + dx * turn[1] - dy * turn[0],
            centre.1 + dx * turn[0] + dy * turn[1],
        )
    }

    /// The photograph is never turned: a zero angle is a zero sine, which the shader takes as no
    /// rotation at all, so its snapped corners are exactly the ones it had before the stage shared
    /// its shader.
    #[test]
    fn a_zero_angle_leaves_the_photograph_where_it_was_snapped() {
        assert_eq!(turn_uniform(0.0, 1.0, true), [0.0, 1.0, 1.0, 1.0]);
        assert_eq!(turn_uniform(0.0, 0.35, false), [0.0, 1.0, 0.35, 0.0]);
        let destination = [527.5, 128.25, 1784.5, 1189.75];
        let turn = turn_uniform(0.0, 1.0, true);
        let whole = [0.0, 0.0, 1.0, 1.0];
        assert_eq!(vertex(destination, whole, turn, (0.0, 0.0)), (528.0, 128.0));
        assert_eq!(
            vertex(destination, whole, turn, (1.0, 1.0)),
            (2312.0, 1318.0)
        );
    }

    /// A turned stage is one rigid rotation, whatever tiles hold it: every tile's corner is the
    /// whole picture's rotation of where it lay, so neighbouring tiles still share their edge at
    /// every angle and the picture's own corners land where the crop contract's matrix puts them.
    #[test]
    fn a_turned_stage_turns_every_tile_as_one_picture() {
        let size = (10000, 6000);
        let tiles = tile_layout(size, LIMIT);
        assert_eq!(tiles.len(), 2);
        let destination = [140.0, 90.5, 1250.0, 750.0];
        let centre = (
            destination[0] + destination[2] / 2.0,
            destination[1] + destination[3] / 2.0,
        );
        let (left, _) = tiles[0].placement(size, tiles[0].texture_size());
        let (right, _) = tiles[1].placement(size, tiles[1].texture_size());
        for degrees in [7.0_f32, -12.5, 44.0] {
            let angle = degrees.to_radians();
            let turn = turn_uniform(angle, 0.35, false);
            let (sin, cos) = angle.sin_cos();
            let rotate = |x: f32, y: f32| {
                let (dx, dy) = (x - centre.0, y - centre.1);
                (
                    centre.0 + dx * cos - dy * sin,
                    centre.1 + dx * sin + dy * cos,
                )
            };
            let near =
                |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3;
            for v in [0.0, 1.0] {
                let (a, b) = (
                    vertex(destination, left, turn, (1.0, v)),
                    vertex(destination, right, turn, (0.0, v)),
                );
                assert!(
                    near(a, b),
                    "{degrees}°: the seam split into {a:?} and {b:?}"
                );
            }
            for (region, corner, expected) in [
                (left, (0.0, 0.0), rotate(destination[0], destination[1])),
                (
                    right,
                    (1.0, 1.0),
                    rotate(
                        destination[0] + destination[2],
                        destination[1] + destination[3],
                    ),
                ),
            ] {
                let actual = vertex(destination, region, turn, corner);
                assert!(
                    near(actual, expected),
                    "{degrees}°: {actual:?} against {expected:?}"
                );
            }
        }
    }

    /// The stage is placed at its own rectangle inside the widget, and its bright part keeps its
    /// place relative to the visible part the primitive is drawn with, wherever that part begins.
    #[test]
    fn a_turned_stage_is_placed_at_its_rectangle_with_its_bright_part() {
        let turn = Turn {
            rect: Rectangle::new(Point::new(10.0, 20.0), Size::new(300.0, 200.0)),
            angle: 0.1,
            bright: Rectangle::new(Point::new(50.0, 60.0), Size::new(100.25, 80.0)),
            dim: 0.35,
        };
        let bounds = Rectangle::new(Point::new(40.0, 30.0), Size::new(800.0, 600.0));
        for viewport in [
            Rectangle::new(Point::ORIGIN, Size::new(1440.0, 900.0)),
            Rectangle::new(Point::new(100.0, 90.0), Size::new(300.0, 300.0)),
        ] {
            let visible = visible_placement(Base::Stage(turn), (4800, 3200), bounds, viewport)
                .expect("visible");
            let origin = visible.clip.position();
            assert_eq!(visible.offset, Point::new(50.0, 50.0) - origin);
            assert_eq!(visible.size, Size::new(300.0, 200.0));
            let (bright, dim) = visible.bright.expect("a bright part");
            assert_eq!(dim, 0.35);
            assert_eq!(
                (origin.x + bright.x, origin.y + bright.y),
                (90.0, 90.0),
                "{viewport:?}"
            );
            assert_eq!(bright.size(), turn.bright.size());
            // In physical pixels its corners are rounded as the toolkit rounds a scissor.
            assert_eq!(
                physical_bright(visible.clip, visible.bright, 2.0),
                [180.0, 180.0, 381.0, 340.0, 0.35]
            );
        }
        // The photograph has no bright part: everything is drawn at full opacity.
        let [.., x1, y1, dim] = physical_bright(bounds, None, 2.0);
        assert_eq!((x1, y1, dim), (f32::MAX, f32::MAX, 1.0));
        // A stage with no area is not drawn.
        let empty = Turn {
            rect: Rectangle::new(Point::ORIGIN, Size::new(0.0, 200.0)),
            ..turn
        };
        assert!(visible_placement(Base::Stage(empty), (4800, 3200), bounds, bounds).is_none());
    }
}

/// Headless GPU regression coverage for viewport photo residency and retirement.
/// A missing adapter is printed as a skip and must not be reported as native GPU evidence.
///
/// Each test builds its own pipeline with figures of its own ([`own_pipeline`]) and reads only those,
/// so the tests run in parallel and none waits for another's retirements.
#[cfg(test)]
mod gpu_surface_tests {
    use super::*;
    use iced::widget::shader::{Pipeline as _, Primitive as _};
    use luxforge_test_macros::slow;
    use luxforge_testbase::{wait_for, wait_until};
    use std::time::{Duration, Instant};

    /// A pipeline counting into figures of its own, never the process-wide ones.
    fn own_pipeline(device: &wgpu::Device, queue: &wgpu::Queue) -> PhotoPipeline {
        PhotoPipeline::with_figures(
            device,
            queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            Arc::default(),
        )
    }

    /// What `pipeline` has counted.
    fn diagnostics(pipeline: &PhotoPipeline) -> SurfaceDiagnostics {
        *pipeline.figures.diagnostics()
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        wait_for("the GPU request", || {
            match future.as_mut().poll(&mut context) {
                std::task::Poll::Ready(value) => Some(value),
                std::task::Poll::Pending => None,
            }
        })
    }

    /// A device of this host's default adapter, never one of wgpu's OpenGL backend: an instance
    /// of that backend holds an EGL display as long as the device lives, and a thread holding a
    /// clone of the device may drop the last one while the test process exits
    /// (`luxforge_gpu::adapters::open`).
    fn headless() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all() - wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::default()
        });
        let adapter =
            block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        eprintln!("adapter: {:?}", adapter.get_info());
        block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
    }

    /// [`headless`]'s device with `limit` as its largest texture.
    fn headless_with_texture_limit(limit: u32) -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all() - wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::default()
        });
        let adapter =
            block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        eprintln!("adapter: {:?}", adapter.get_info());
        let mut descriptor = wgpu::DeviceDescriptor::default();
        descriptor.required_limits.max_texture_dimension_2d = limit;
        block_on(adapter.request_device(&descriptor)).ok()
    }

    fn raster(width: u32, height: u32, version: u64) -> Frame {
        let pixels = Arc::new(vec![0u8; (width * height * 4) as usize]);
        Frame::new(pixels, width, height, version).expect("a whole raster")
    }

    fn solid_raster(width: u32, height: u32, version: u64, rgba: [u8; 4]) -> Frame {
        let pixels = Arc::new(
            vec![rgba; (width * height) as usize]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
        );
        Frame::new(pixels, width, height, version).expect("an opaque raster")
    }

    fn striped_raster(width: u32, height: u32, version: u64, colours: [[u8; 4]; 2]) -> Frame {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&colours[usize::from(x >= width / 2)]);
            }
        }
        Frame::new(Arc::new(pixels), width, height, version).expect("striped raster")
    }

    /// The surface every single-surface test draws on.
    const ID: SurfaceId = SurfaceId::new(0);

    fn full_primitive(frame: Frame) -> PhotoPrimitive {
        PhotoPrimitive {
            surface: ID,
            layers: vec![(Layer::Photo, frame)],
            viewport: None,
            region_overlays: [None, None],
            gpu: None,
            gpu_options: Default::default(),
            dissolve: None,
            source: None,
            window: None,
            rest: None,
            rest_under: false,
            overview: None,
            overview_draw: None,
            offset: Vector::new(0.0, 0.0),
            size: Size::new(64.0, 64.0),
            bright: None,
            angle: 0.0,
            snap: true,
        }
    }

    fn viewport_primitive(
        full: Option<(Frame, u64)>,
        current_content: u64,
        full_stage: (u32, u32),
    ) -> PhotoPrimitive {
        PhotoPrimitive {
            surface: ID,
            layers: Vec::new(),
            viewport: Some(ViewportFrames {
                full,
                current_content,
                full_stage,
            }),
            region_overlays: [None, None],
            gpu: None,
            gpu_options: Default::default(),
            dissolve: None,
            source: None,
            window: None,
            rest: None,
            rest_under: false,
            overview: None,
            overview_draw: None,
            offset: Vector::new(0.0, 0.0),
            size: Size::new(64.0, 64.0),
            bright: None,
            angle: 0.0,
            snap: true,
        }
    }

    /// Encode the real prepare and draw calls and read the 64×64 BGRA output. A distinct clear
    /// colour makes a blank or partially uncovered photograph visible to the assertion.
    fn paint(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &mut PhotoPipeline,
        primitive: &PhotoPrimitive,
    ) -> Vec<u8> {
        paint_frame(device, queue, pipeline, &[primitive])
            .pop()
            .expect("one output")
    }

    /// One frame as Iced renders it: every primitive prepared, then every one drawn — each here
    /// into a 64×64 BGRA target of its own — and one submit, so a uniform a later `prepare` writes
    /// is in place before an earlier primitive's draw executes. It does not trim: a test that
    /// ends the frame calls `trim` itself.
    fn paint_frame(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &mut PhotoPipeline,
        primitives: &[&PhotoPrimitive],
    ) -> Vec<Vec<u8>> {
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 64.0,
            height: 64.0,
        };
        let viewport = Viewport::with_physical_size(Size::new(64, 64), 1.0);
        for primitive in primitives {
            primitive.prepare(pipeline, device, queue, &bounds, &viewport);
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let readbacks: Vec<wgpu::Buffer> = primitives
            .iter()
            .map(|primitive| {
                let target = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("photo surface readback target"),
                    size: wgpu::Extent3d {
                        width: 64,
                        height: 64,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Bgra8UnormSrgb,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let view = target.create_view(&wgpu::TextureViewDescriptor::default());
                let readback = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("photo surface readback"),
                    size: 64 * 64 * 4,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("photo surface readback pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color {
                                    r: 0.0,
                                    g: 0.0,
                                    b: 1.0,
                                    a: 1.0,
                                }),
                                store: wgpu::StoreOp::Store,
                            },
                            depth_slice: None,
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    });
                    assert!(primitive.draw(pipeline, &mut pass));
                }
                encoder.copy_texture_to_buffer(
                    target.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &readback,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(64 * 4),
                            rows_per_image: Some(64),
                        },
                    },
                    wgpu::Extent3d {
                        width: 64,
                        height: 64,
                        depth_or_array_layers: 1,
                    },
                );
                readback
            })
            .collect();
        let index = queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        for readback in &readbacks {
            let sender = sender.clone();
            readback
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    sender.send(result).expect("readback receiver")
                });
        }
        wait(device, index);
        for _ in &readbacks {
            receiver
                .recv_timeout(Duration::from_secs(10))
                .expect("readback callback")
                .expect("readback mapping");
        }
        readbacks
            .iter()
            .map(|readback| {
                let bytes = readback.slice(..).get_mapped_range().to_vec();
                readback.unmap();
                bytes
            })
            .collect()
    }

    fn assert_solid_bgra(bytes: &[u8], expected: [u8; 4]) {
        for (index, pixel) in bytes.chunks_exact(4).enumerate() {
            assert_eq!(pixel, expected, "output pixel {index}");
        }
    }

    /// Wait for `pipeline`'s retirements, which its worker finishes when the GPU is done with them.
    fn settle(pipeline: &PhotoPipeline) {
        wait_until("the pipeline's retirements", || {
            pipeline.retiring.full.load(Ordering::Acquire) == 0
        });
    }

    /// Surface `id`'s photograph, placed at `offset` with `size` in the 64×64 target.
    fn placed(id: SurfaceId, frame: Frame, offset: Vector, size: Size) -> PhotoPrimitive {
        let mut primitive = full_primitive(frame);
        primitive.surface = id;
        primitive.offset = offset;
        primitive.size = size;
        primitive
    }

    /// The target's clear colour, as BGRA.
    const CLEAR: [u8; 4] = [255, 0, 0, 255];

    /// Assert the 64×64 output is `inside` over `[x0, y0, x1, y1]` and the clear colour elsewhere.
    fn assert_placed_bgra(bytes: &[u8], [x0, y0, x1, y1]: [usize; 4], inside: [u8; 4]) {
        for (index, pixel) in bytes.chunks_exact(4).enumerate() {
            let (x, y) = (index % 64, index / 64);
            let expected = if (x0..x1).contains(&x) && (y0..y1).contains(&y) {
                inside
            } else {
                CLEAR
            };
            assert_eq!(pixel, expected, "output pixel ({x}, {y})");
        }
    }

    fn writes(pipeline: &PhotoPipeline) -> u64 {
        pipeline.figures.writes.load(Ordering::Relaxed)
    }

    /// Two photographs of different sizes, colours and placements in one frame, as a side-by-side
    /// view would draw them. One set of slots and uniforms for both would draw whichever was
    /// prepared last in both places and upload both every frame.
    #[test]
    #[slow]
    fn two_surfaces_keep_their_own_textures_and_uniforms_and_closing_one_releases_only_its_slots() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let (a, b) = (SurfaceId::new(1), SurfaceId::new(2));
        let mut pipeline = own_pipeline(&device, &queue);
        let first = placed(
            a,
            solid_raster(20, 12, 1, [0, 255, 0, 255]),
            Vector::new(0.0, 0.0),
            Size::new(64.0, 64.0),
        );
        let second = placed(
            b,
            solid_raster(12, 20, 7, [255, 0, 0, 255]),
            Vector::new(16.0, 16.0),
            Size::new(32.0, 32.0),
        );
        for _ in 0..2 {
            let drawn = paint_frame(&device, &queue, &mut pipeline, &[&first, &second]);
            pipeline.trim();
            assert_solid_bgra(&drawn[0], [0, 255, 0, 255]);
            assert_placed_bgra(&drawn[1], [16, 16, 48, 48], [0, 0, 255, 255]);
        }
        // Two frames, one upload per surface: each upload is still gated on its own version.
        assert_eq!(writes(&pipeline), 2);
        assert_eq!(
            pipeline.figures.diagnostics_for(a).drawn_full_version,
            Some(1)
        );
        assert_eq!(
            pipeline.figures.diagnostics_for(b).drawn_full_version,
            Some(7)
        );
        let a_bytes = pipeline.surfaces[&a].full_bytes();
        let b_bytes = pipeline.surfaces[&b].full_bytes();
        assert!(a_bytes > 0 && b_bytes > 0);
        assert_eq!(
            diagnostics(&pipeline).full_resident_bytes,
            a_bytes + b_bytes
        );

        // The second surface closes: a frame draws only the first, and its end releases the
        // second's slots by id.
        let drawn = paint_frame(&device, &queue, &mut pipeline, &[&first]);
        pipeline.trim();
        assert_solid_bgra(&drawn[0], [0, 255, 0, 255]);
        assert!(!pipeline.surfaces.contains_key(&b));
        assert_eq!(pipeline.figures.diagnostics_for(b).drawn_full_version, None);
        settle(&pipeline);
        assert_eq!(pipeline.retiring.bytes(), 0);
        assert_eq!(diagnostics(&pipeline).full_resident_bytes, a_bytes);
        // The first kept its texture and its placement: drawn again, it uploads nothing.
        let drawn = paint_frame(&device, &queue, &mut pipeline, &[&first]);
        pipeline.trim();
        assert_solid_bgra(&drawn[0], [0, 255, 0, 255]);
        assert_eq!(writes(&pipeline), 2);
        assert_eq!(pipeline.surfaces[&a].full_bytes(), a_bytes);

        // Shown again, the second starts from empty slots, so its frame is written anew.
        let drawn = paint_frame(&device, &queue, &mut pipeline, &[&first, &second]);
        pipeline.trim();
        assert_solid_bgra(&drawn[0], [0, 255, 0, 255]);
        assert_placed_bgra(&drawn[1], [16, 16, 48, 48], [0, 0, 255, 255]);
        assert_eq!(writes(&pipeline), 3);
    }

    #[test]
    fn bucketed_full_upload_prepare_and_draw_use_only_current_texels() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        let blanks_before = diagnostics(&pipeline).blank_photo_draws;
        let first = full_primitive(solid_raster(20, 12, 1, [0, 255, 0, 255]));
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &first),
            [0, 255, 0, 255],
        );
        let second = full_primitive(solid_raster(12, 20, 2, [255, 0, 0, 255]));
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &second),
            [0, 0, 255, 255],
        );
        let third = full_primitive(solid_raster(9, 7, 3, [255, 255, 0, 255]));
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &third),
            [0, 255, 255, 255],
        );
        assert_eq!(pipeline.retiring.full.load(Ordering::Acquire), 0);
        assert_eq!(diagnostics(&pipeline).blank_photo_draws, blanks_before);
    }

    #[test]
    fn bucketed_tiled_shrink_matches_a_fresh_tiled_draw_at_seams_and_edges() {
        let Some((device, queue)) = headless_with_texture_limit(64) else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut reused = own_pipeline(&device, &queue);
        let old = full_primitive(striped_raster(
            96,
            48,
            1,
            [[255, 0, 0, 255], [0, 255, 0, 255]],
        ));
        paint(&device, &queue, &mut reused, &old);
        let new_frame = striped_raster(80, 40, 2, [[0, 0, 255, 255], [255, 255, 0, 255]]);
        let new = full_primitive(new_frame.clone());
        let actual = paint(&device, &queue, &mut reused, &new);
        assert_eq!(reused.retiring.full.load(Ordering::Acquire), 0);
        let mut fresh = own_pipeline(&device, &queue);
        let reference = paint(&device, &queue, &mut fresh, &full_primitive(new_frame));
        assert_eq!(
            actual, reference,
            "reused tile edge or seam sampled stale texels"
        );
        assert_ne!(actual[0..4], [0, 0, 255, 255], "the old edge was sampled");
    }

    /// A crop stage's texture is exactly its frame's size: the exact stage a percentage zoom shows
    /// is not kept to hold the display-size proxy a zoom back to Fit shows, and the resident bytes
    /// say so.
    #[test]
    fn a_crop_stage_texture_is_its_frames_size_and_never_kept_larger() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        assert!(pipeline.write(
            ID,
            &device,
            &queue,
            Layer::Stage,
            &raster(120, 80, 1),
            None,
            None
        ));
        pipeline.publish_diagnostics();
        assert_eq!(diagnostics(&pipeline).stage_resident_bytes, 120 * 80 * 4);
        assert!(pipeline.write(
            ID,
            &device,
            &queue,
            Layer::Stage,
            &raster(30, 20, 2),
            None,
            None
        ));
        pipeline.publish_diagnostics();
        assert_eq!(diagnostics(&pipeline).stage_resident_bytes, 30 * 20 * 4);
        assert_eq!(
            pipeline.surfaces[&ID].slots[Layer::Stage.index()]
                .as_ref()
                .map(|picture| picture.capacity),
            Some((30, 20))
        );
    }

    /// An opaque raster of vertical stripes: a white column in every four, black between. Its
    /// light averages to a quarter, which encodes as 137, where an average of the codes would be 64
    /// and a sampler that skips texels reads black.
    fn stripe_raster(width: u32, height: u32, version: u64) -> Frame {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _y in 0..height {
            for x in 0..width {
                let code = if x % 4 == 0 { 255 } else { 0 };
                pixels.extend_from_slice(&[code, code, code, 255]);
            }
        }
        Frame::new(Arc::new(pixels), width, height, version).expect("stripes")
    }

    /// `frame` on the default surface, drawn `size` physical pixels square from the target's origin.
    fn drawn_at(frame: &Frame, size: f32) -> PhotoPrimitive {
        let mut primitive = full_primitive(frame.clone());
        primitive.size = Size::new(size, size);
        primitive
    }

    /// The first `count` pixels of the target's first row as BGRA.
    fn row(bytes: &[u8], count: usize) -> Vec<[u8; 4]> {
        bytes
            .chunks_exact(4)
            .take(count)
            .map(|pixel| [pixel[0], pixel[1], pixel[2], pixel[3]])
            .collect()
    }

    /// A photograph drawn under half its size is held with a chain of linear-light mip levels,
    /// which the draw samples: stripes a fine four texels apart average to the light's quarter, 137,
    /// and no output pixel is black or white as the skipped texels would make it.
    #[test]
    fn a_photograph_drawn_under_half_its_size_is_sampled_from_linear_light_mips() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        let frame = stripe_raster(256, 256, 1);
        let drawn = paint(&device, &queue, &mut pipeline, &drawn_at(&frame, 64.0));
        for (index, pixel) in drawn.chunks_exact(4).enumerate() {
            for channel in &pixel[..3] {
                assert!(
                    channel.abs_diff(137) <= 2,
                    "output pixel {index} reads {pixel:?}, not the quarter-light grey 137"
                );
            }
        }
        // The chain is the slot's own, counted with it, and written once.
        let levels = mips::level_count((256, 256));
        assert_eq!(levels, 9);
        let chain = mips::chain_bytes((256, 256), levels);
        let base = 256 * 256 * 4;
        let figures = diagnostics(&pipeline);
        assert_eq!(figures.full_resident_bytes, chain);
        assert_eq!(figures.mip_resident_bytes, chain - base);
        assert_eq!(figures.mip_generations, 1);
        // Drawn again, nothing is written and nothing is generated again.
        let again = paint(&device, &queue, &mut pipeline, &drawn_at(&frame, 64.0));
        assert_eq!(again, drawn);
        assert_eq!(writes(&pipeline), 1);
        assert_eq!(diagnostics(&pipeline).mip_generations, 1);
        // A new version of the photograph rewrites level 0 and so its levels.
        let next = stripe_raster(256, 256, 2);
        paint(&device, &queue, &mut pipeline, &drawn_at(&next, 64.0));
        assert_eq!(writes(&pipeline), 2);
        assert_eq!(diagnostics(&pipeline).mip_generations, 2);
        assert_eq!(diagnostics(&pipeline).full_resident_bytes, chain);
    }

    /// The same photograph drawn at half its size or more has no chain, and is the plain bucketed
    /// texture it has always been.
    #[test]
    fn a_photograph_drawn_at_its_size_has_no_mip_levels_and_the_bytes_it_always_had() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        let frame = stripe_raster(64, 64, 1);
        for size in [64.0, 33.0] {
            let drawn = paint(&device, &queue, &mut pipeline, &drawn_at(&frame, size));
            if size == 64.0 {
                for (x, pixel) in row(&drawn, 64).iter().enumerate() {
                    let code = if x % 4 == 0 { 255 } else { 0 };
                    assert_eq!(*pixel, [code, code, code, 255], "column {x}");
                }
            }
        }
        let figures = diagnostics(&pipeline);
        assert_eq!(figures.mip_resident_bytes, 0);
        assert_eq!(figures.mip_generations, 0);
        assert_eq!(
            figures.full_resident_bytes,
            allocated_bytes(&tile_layout(full_capacity((64, 64), 8192), 8192))
        );
    }

    /// A photograph that was drawn at its size and is then drawn under half of it is rebuilt with a
    /// chain, once; drawn at its size again it keeps the chain and uploads nothing, and the
    /// chain's level 0 draws the same pixels. Closing the surface retires the whole chain.
    #[test]
    fn a_photograph_minified_after_being_drawn_at_its_size_gains_a_chain_it_then_keeps() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        let frame = stripe_raster(160, 160, 1);
        let plain = paint(&device, &queue, &mut pipeline, &drawn_at(&frame, 160.0));
        let plain_bytes = diagnostics(&pipeline).full_resident_bytes;
        assert_eq!(diagnostics(&pipeline).mip_resident_bytes, 0);
        paint(&device, &queue, &mut pipeline, &drawn_at(&frame, 64.0));
        let chain = mips::chain_bytes((160, 160), mips::level_count((160, 160)));
        assert_eq!(diagnostics(&pipeline).full_resident_bytes, chain);
        assert_eq!(
            diagnostics(&pipeline).mip_resident_bytes,
            chain - 160 * 160 * 4
        );
        assert_eq!(writes(&pipeline), 2);
        // The plain texture it replaced retires, and is no longer charged.
        settle(&pipeline);
        assert_eq!(pipeline.retiring.bytes(), 0);
        assert_ne!(plain_bytes, chain);
        // Back at its size: the chain stays, nothing is uploaded, and level 0 draws as it did.
        let at_size = paint(&device, &queue, &mut pipeline, &drawn_at(&frame, 160.0));
        assert_eq!(writes(&pipeline), 2);
        assert_eq!(diagnostics(&pipeline).full_resident_bytes, chain);
        for (a, b) in at_size.iter().zip(&plain) {
            assert!(a.abs_diff(*b) <= 2, "level 0 drew {a}, not {b}");
        }
        // The surface closes: its chain retires with it, at the end of the first frame without it.
        pipeline.trim();
        let other = placed(
            SurfaceId::new(9),
            solid_raster(8, 8, 1, [0, 255, 0, 255]),
            Vector::new(0.0, 0.0),
            Size::new(8.0, 8.0),
        );
        paint_frame(&device, &queue, &mut pipeline, &[&other]);
        pipeline.trim();
        assert!(!pipeline.surfaces.contains_key(&ID));
        settle(&pipeline);
        assert_eq!(pipeline.retiring.bytes(), 0);
        let figures = diagnostics(&pipeline);
        assert_eq!(figures.mip_resident_bytes, 0);
        assert_eq!(figures.retiring_bytes, 0);
        assert_eq!(
            figures.full_resident_bytes,
            allocated_bytes(&tile_layout(full_capacity((8, 8), 8192), 8192))
        );
    }

    /// A photograph wider than the device's texture is held in tiles, whose aprons would put a seam
    /// into every level, so it never has a chain: it is drawn through the bilinear sampler, and
    /// the desktop draws its display reduction instead.
    #[test]
    fn a_tiled_photograph_never_has_mip_levels() {
        let Some((device, queue)) = headless_with_texture_limit(64) else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        let frame = stripe_raster(100, 100, 1);
        assert!(!mips::admissible((100, 100), 64));
        paint(&device, &queue, &mut pipeline, &drawn_at(&frame, 40.0));
        let figures = diagnostics(&pipeline);
        assert_eq!(figures.mip_resident_bytes, 0);
        assert_eq!(figures.mip_generations, 0);
        assert!(figures.full_resident_bytes >= 100 * 100 * 4);
    }

    /// The upper-left, `width` by `height`, of level `level` of `texture`, as RGBA bytes.
    fn read_level(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        level: u32,
        (width, height): (u32, u32),
    ) -> Vec<u8> {
        let row = (width * 4).next_multiple_of(256);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mip readback"),
            size: u64::from(row * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let index = queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                sender.send(result).expect("readback receiver")
            });
        wait(device, index);
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("readback callback")
            .expect("readback mapping");
        let mapped = readback.slice(..).get_mapped_range().to_vec();
        readback.unmap();
        mapped
            .chunks_exact(row as usize)
            .flat_map(|line| line[..(width * 4) as usize].to_vec())
            .collect()
    }

    /// Each level is the mean, in linear light, of the 2 × 2 texels of the level above it, for an
    /// sRGB-typed texture and for the plain one a non-sRGB target gets, whose levels are still
    /// written through an sRGB view. A side of one texel repeats its edge, and an odd side drops
    /// its last texel as the GPU's own chains do.
    #[test]
    #[slow]
    fn each_mip_level_is_the_linear_light_mean_of_the_level_above_for_both_texture_formats() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let size = (13u32, 6u32);
        for target in [
            wgpu::TextureFormat::Bgra8UnormSrgb,
            wgpu::TextureFormat::Bgra8Unorm,
        ] {
            let pipeline = PhotoPipeline::with_figures(&device, &queue, target, Arc::default());
            let levels = mips::level_count(size);
            assert_eq!(levels, 4);
            let layout = tile_layout(size, 8192)[0];
            let tile = pipeline.tile(&device, Layer::Photo, layout, levels);
            let mut expected: Vec<u8> = (0..size.1)
                .flat_map(|y| {
                    (0..size.0).flat_map(move |x| {
                        [
                            ((x * 53 + y * 29) % 256) as u8,
                            ((x * 7 + y * 113) % 256) as u8,
                            ((x * x + y * 5) % 256) as u8,
                            255,
                        ]
                    })
                })
                .collect();
            queue.write_texture(
                tile.texture.as_image_copy(),
                &expected,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(size.0 * 4),
                    rows_per_image: Some(size.1),
                },
                wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
            );
            mips::MipPipeline::new(&device).generate(&device, &queue, &tile.texture, levels);
            let mut above = size;
            for level in 1..levels {
                let here = ((above.0 / 2).max(1), (above.1 / 2).max(1));
                let mut next = Vec::new();
                for y in 0..here.1 {
                    for x in 0..here.0 {
                        for channel in 0..4 {
                            let at = |dx: u32, dy: u32| {
                                let sx = (2 * x + dx).min(above.0 - 1);
                                let sy = (2 * y + dy).min(above.1 - 1);
                                expected[((sy * above.0 + sx) * 4) as usize + channel]
                            };
                            next.push(if channel == 3 {
                                at(0, 0)
                            } else {
                                luxforge_reference::srgb::code(
                                    (luxforge_reference::srgb::decode(at(0, 0))
                                        + luxforge_reference::srgb::decode(at(1, 0))
                                        + luxforge_reference::srgb::decode(at(0, 1))
                                        + luxforge_reference::srgb::decode(at(1, 1)))
                                        / 4.0,
                                )
                            });
                        }
                    }
                }
                let read = read_level(&device, &queue, &tile.texture, level, here);
                for (index, (got, want)) in read.iter().zip(&next).enumerate() {
                    assert!(
                        got.abs_diff(*want) <= 1,
                        "{target:?} level {level} byte {index}: the GPU wrote {got}, the linear-light mean is {want}"
                    );
                }
                expected = next;
                above = here;
            }
        }
    }

    #[test]
    #[slow]
    fn deferred_full_upload_draws_a_stale_photo_then_progresses_on_retirement() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        assert!(pipeline.write(
            ID,
            &device,
            &queue,
            Layer::Photo,
            &solid_raster(20, 12, 1, [0, 255, 0, 255]),
            Some(1),
            None,
        ));
        let busy = busy_gpu(&device, &queue, BUSY_SIZE, BUSY_COPIES);
        assert!(pipeline.write(
            ID,
            &device,
            &queue,
            Layer::Photo,
            &solid_raster(40, 20, 2, [255, 0, 0, 255]),
            Some(2),
            None,
        ));
        assert_eq!(pipeline.retiring.full.load(Ordering::Acquire), 1);
        let desired = viewport_primitive(
            Some((solid_raster(80, 40, 3, [255, 255, 0, 255]), 3)),
            3,
            (80, 40),
        );
        let blanks_before = diagnostics(&pipeline).blank_photo_draws;
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &desired),
            [0, 0, 255, 255],
        );
        let diagnostic = diagnostics(&pipeline);
        assert_eq!(diagnostic.blank_photo_draws, blanks_before);
        assert!(diagnostic.drawn_stale_photo);
        assert_eq!(diagnostic.drawn_content, None);
        assert_eq!(diagnostic.drawn_fallback_content, Some(2));
        assert!(diagnostic.full_resident_bytes + diagnostic.retiring_bytes <= 2 * FULL_BUDGET);
        assert!(pipeline.retiring.full.load(Ordering::Acquire) <= 1);
        wait(&device, busy);
        settle(&pipeline);
        assert_eq!(pipeline.retiring.bytes(), 0);
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &desired),
            [0, 255, 255, 255],
        );
        let diagnostic = diagnostics(&pipeline);
        assert!(!diagnostic.drawn_stale_photo);
        assert_eq!(diagnostic.drawn_content, Some(3));
    }

    #[test]
    #[slow]
    fn stale_fit_photo_suppresses_new_overlay_until_replacement_arrives() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        assert!(pipeline.write(
            ID,
            &device,
            &queue,
            Layer::Photo,
            &solid_raster(20, 12, 1, [255, 0, 0, 255]),
            None,
            None,
        ));
        let busy = busy_gpu(&device, &queue, BUSY_SIZE, BUSY_COPIES);
        assert!(pipeline.write(
            ID,
            &device,
            &queue,
            Layer::Photo,
            &solid_raster(40, 20, 2, [255, 0, 0, 255]),
            None,
            None,
        ));
        assert_eq!(pipeline.retiring.full.load(Ordering::Acquire), 1);
        let mut desired = full_primitive(solid_raster(80, 40, 3, [255, 255, 0, 255]));
        desired
            .layers
            .push((Layer::Clipping, solid_raster(80, 40, 1, [0, 255, 0, 255])));
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &desired),
            [0, 0, 255, 255],
        );
        let diagnostic = diagnostics(&pipeline);
        assert!(diagnostic.drawn_stale_photo);
        assert_eq!(diagnostic.drawn_clipping_version, None);
        wait(&device, busy);
        settle(&pipeline);
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &desired),
            [0, 255, 0, 255],
        );
        let diagnostic = diagnostics(&pipeline);
        assert!(!diagnostic.drawn_stale_photo);
        assert_eq!(diagnostic.drawn_clipping_version, Some(1));
    }

    #[test]
    fn blank_photo_draw_resets_all_previous_drawn_identities() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        let shown = viewport_primitive(
            Some((solid_raster(16, 16, 1, [255, 0, 0, 255]), 1)),
            1,
            (16, 16),
        );
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &shown),
            [0, 0, 255, 255],
        );
        let blank = viewport_primitive(None, 2, (16, 16));
        // Deliberately remove the previous photo: this test checks the blank diagnostic itself.
        pipeline
            .surfaces
            .get_mut(&ID)
            .expect("the shown surface")
            .slots[Layer::Photo.index()] = None;
        let before = diagnostics(&pipeline).blank_photo_draws;
        assert_solid_bgra(
            &paint(&device, &queue, &mut pipeline, &blank),
            [255, 0, 0, 255],
        );
        let diagnostic = diagnostics(&pipeline);
        assert_eq!(diagnostic.blank_photo_draws, before + 1);
        assert_eq!(diagnostic.drawn_content, None);
        assert_eq!(diagnostic.drawn_full_version, None);
        assert!(!diagnostic.drawn_stale_photo);
        assert_eq!(diagnostic.drawn_fallback_content, None);
    }

    /// Keep the GPU busy: `copies` copies between two `size`-byte buffers in one submission.
    fn busy_gpu(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: u64,
        copies: u32,
    ) -> wgpu::SubmissionIndex {
        let usage = wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST;
        let buffer = || {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("review.busy"),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let (a, b) = (buffer(), buffer());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        for index in 0..copies {
            if index % 2 == 0 {
                encoder.copy_buffer_to_buffer(&a, 0, &b, 0, size);
            } else {
                encoder.copy_buffer_to_buffer(&b, 0, &a, 0, size);
            }
        }
        queue.submit([encoder.finish()])
    }

    fn wait(device: &wgpu::Device, index: wgpu::SubmissionIndex) {
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .expect("device wait");
    }

    const BUSY_SIZE: u64 = 64 * 1024 * 1024;
    const BUSY_COPIES: u32 = 96;

    /// At Fit a proxy of new dimensions (rotation, crop, refit) replaces a small proxy.
    #[test]
    #[slow]
    fn review_a_fit_proxy_of_new_dimensions_is_drawn_in_the_frame_it_arrives() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        assert!(pipeline.write(
            ID,
            &device,
            &queue,
            Layer::Photo,
            &raster(1716, 1144, 1),
            None,
            None
        ));
        let busy = busy_gpu(&device, &queue, BUSY_SIZE, BUSY_COPIES);
        let wrote = pipeline.write(
            ID,
            &device,
            &queue,
            Layer::Photo,
            &raster(1144, 1716, 2),
            None,
            None,
        );
        let slot = pipeline.surfaces[&ID].slots[Layer::Photo.index()]
            .as_ref()
            .map(|picture| (picture.width, picture.height, picture.version));
        let retiring = pipeline.retiring.bytes();
        wait(&device, busy);
        settle(&pipeline);
        assert!(
            wrote && slot.is_some(),
            "the new Fit proxy was not written (wrote={wrote}) and the photo slot is {slot:?}: \
             the non-viewport draw has nothing to draw, although only {retiring} bytes were \
             retiring against a 512 MiB budget"
        );
    }

    /// Write a `width` × 200 photograph of content and version `version` into the test surface.
    fn write_photo(
        pipeline: &mut PhotoPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        version: u64,
    ) {
        assert!(pipeline.write(
            ID,
            device,
            queue,
            Layer::Photo,
            &raster(width, 200, version),
            Some(version),
            None,
        ));
    }

    /// Let `duration` of wall time pass. In the timing probes below it stands for the time a frame
    /// spends encoding before its submit, and gives the retirement worker the moment it would have
    /// in a real frame to take a retirement up: part of the scenario they time, which only they
    /// assert on, outside the default suite.
    fn let_pass(duration: Duration) {
        let from = Instant::now();
        wait_until("the probe's frame time passing", || {
            from.elapsed() >= duration
        });
    }

    /// Characterise the stall with a frame-sized GPU workload (prints only).
    #[test]
    #[ignore = "diagnostic timing probe; run after functional work is complete"]
    fn review_retirement_submit_stall_with_small_gpu_frames() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let pipeline = own_pipeline(&device, &queue);
        drop(pipeline);
        for copies in [2u32, 8, 24] {
            let mut gpus = Vec::new();
            let mut stalls = Vec::new();
            for round in 0..5u64 {
                let mut pipeline = own_pipeline(&device, &queue);
                let base = 10 + round * 10 + u64::from(copies) * 1000;
                write_photo(&mut pipeline, &device, &queue, 300, base);
                settle(&pipeline);
                write_photo(&mut pipeline, &device, &queue, 300, base + 1);
                settle(&pipeline);
                let index = busy_gpu(&device, &queue, 16 * 1024 * 1024, copies);
                let started = Instant::now();
                wait(&device, index);
                gpus.push(started.elapsed());
                let index = busy_gpu(&device, &queue, 16 * 1024 * 1024, copies);
                write_photo(&mut pipeline, &device, &queue, 1200, base + 2);
                let retiring = pipeline.retiring.full.load(Ordering::Acquire);
                assert!(
                    retiring > 0,
                    "diagnostic requires a real texture retirement"
                );
                // The rest of the frame's prepare and draw encoding before its submit.
                let_pass(Duration::from_micros(300));
                let started = Instant::now();
                queue.submit(None);
                stalls.push((retiring, started.elapsed()));
                wait(&device, index);
                settle(&pipeline);
            }
            eprintln!("{copies} copies: gpu frames {gpus:?}; (retiring, submit stall) {stalls:?}");
        }
    }

    /// Regression for the former retirement worker's `device.poll(Wait)` stall. The render
    /// thread's next `Queue::submit` must not wait for retirement.
    #[test]
    #[ignore = "diagnostic timing probe; run after functional work is complete"]
    fn review_retirement_never_blocks_a_render_thread_submit() {
        let Some((device, queue)) = headless() else {
            eprintln!("skipped: no GPU adapter");
            return;
        };
        let mut pipeline = own_pipeline(&device, &queue);
        // How long the busy workload takes on this GPU.
        let index = busy_gpu(&device, &queue, BUSY_SIZE, BUSY_COPIES);
        let started = Instant::now();
        wait(&device, index);
        let gpu = started.elapsed();
        // Control: an empty submit while the GPU is busy and nothing retires.
        let index = busy_gpu(&device, &queue, BUSY_SIZE, BUSY_COPIES);
        let_pass(Duration::from_millis(2));
        let started = Instant::now();
        queue.submit(None);
        let control = started.elapsed();
        wait(&device, index);
        // A photograph, then one of new dimensions retires it while the GPU is busy — what a
        // frame's `prepare` does before that frame's own submit.
        write_photo(&mut pipeline, &device, &queue, 300, 1);
        settle(&pipeline);
        let index = busy_gpu(&device, &queue, BUSY_SIZE, BUSY_COPIES);
        write_photo(&mut pipeline, &device, &queue, 1200, 3);
        let retiring = pipeline.retiring.full.load(Ordering::Acquire);
        assert!(
            retiring > 0,
            "diagnostic requires a real texture retirement"
        );
        let_pass(Duration::from_millis(2));
        let started = Instant::now();
        queue.submit(None);
        let blocked = started.elapsed();
        wait(&device, index);
        settle(&pipeline);
        eprintln!(
            "busy workload {gpu:?}; empty submit without retirement {control:?}; \
             with retirement in flight ({retiring} retiring) {blocked:?}"
        );
        assert!(
            blocked < Duration::from_millis(4),
            "the render thread's submit waited {blocked:?} for the retirement worker's GPU wait \
             (busy workload {gpu:?}, control submit {control:?})"
        );
    }
}
