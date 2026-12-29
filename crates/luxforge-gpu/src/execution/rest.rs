//! The picture at rest on the GPU, process-first (`docs/design/gpu-preview.md`, "The picture at
//! rest"; `docs/design/gpu-first.md`, stage 2): the stack drawn at full resolution in tiles, each
//! tile a region plan of the output stage over its own window of the source the pipeline holds
//! ([`super::GpuBoundary::derived`]), reduced as it is drawn into the view's size by an
//! area-weighted average of its linear light — the reduction the reference frame is held to at Fit
//! and below 100%.
//!
//! - **Tiles a frame.** A surface handed a picture at rest ([`GpuRest`]) draws its tiles in their
//!   order, the planner's, each slot shape's tiles together, one a frame and more while their
//!   estimated work stays within [`REST_FRAME_WORK`], through a slot of its own, the chain a gesture's frame runs, each tile a fresh evaluation of
//!   its own boundary, its pool's records forgotten — but a repair step's solved planes, which no
//!   window decides, so a stack's spots are solved once and not for every tile
//!   ([`Executor::keep_repairs`], as the tile runner keeps them) — whatever else the frame draws: the desktop
//!   hands a picture at rest only while no
//!   draft is open, so the frames a tile shares are at most a released gesture's last. The widget
//!   asks for the next frame while tiles remain, and for nothing after the last, so an idle editor
//!   sleeps once the picture is drawn.
//! - **The reduction.** After each tile one compute pass adds, for every view pixel the tile
//!   reaches, the tile's codes decoded through the output's table and weighted by the reduction's
//!   coverage across and down, into an `f32` accumulator of the view's size. Each view pixel is
//!   one invocation's, and the tiles are added in their fixed order, so the sums are the same every
//!   time. After the last tile one more pass quantizes the accumulator through the output's
//!   thresholds into the rest output, an `rgba8unorm` texture of the view's size the photograph's
//!   draw samples through its sRGB view, as it samples the CPU's frame.
//! - **A tile's codes.** Each tile's codes are in its slot's output, an `rgba8unorm` texture with
//!   texture binding, drawn without the clipping marks, the tile's own pixels at `(0, 0, width,
//!   height)`, its window's halo past them in the boundary only: [`RestSlot::tile_drawn`] encodes a
//!   reduction of the tile, the area average's and any other, before the slot draws the next tile
//!   into the same texture.
//! - **Abandoned, never stale.** A surface handed another picture at rest, or none, lets the one it
//!   draws go and starts over from its first tile, and the rest output is drawn only once its last
//!   tile is in it: in place of the photograph's frame and of a plan's output alike, dissolving in
//!   over the plan's output the frame before ([`RestFigures::dissolving`]).
//! - **The counts.** Every tile's codes are also added into the histogram and clipping counts
//!   ([`super::histogram`]), a tile's own rectangle at a time, so after the last tile the counts are
//!   the whole output stage's, read back without a wait ([`RestCounts`]). A picture at rest with no
//!   reduction to a view ([`GpuRest::reduction`]) is drawn for its counts alone: where the view
//!   draws the stage at its own size or larger — at 100% and above, through a percentage view's
//!   surface too — or while the clipping overlay's marks are the view plan's. It has no
//!   accumulator and no rest output, and draws nothing.
//! - **Bounds.** The accumulator takes sixteen bytes a view pixel, 128 MiB at the 8-megapixel
//!   display bounds ([`REST_VIEW_PIXELS`]); the rest output four; the coverage tables a few words
//!   a view row and column; the tile slot what a 100% region's slot over the tile's window takes;
//!   the counts the surface's reduction's 3,096 bytes and its kernel's table. Each is charged to
//!   the GPU-preview budget before it is created, and leaves through the retirement worker.
//! - **Staged sweeps.** A picture at rest handed with its stages ([`RestStages`]) is drawn in
//!   them where its stage textures fit the budget, its chained tiles otherwise: each sweep's tiles
//!   in order, the first sweep's boundaries cut from the source, a later sweep's copied out of the
//!   stage texture the sweep before it wrote ([`super::staged::StageHolder`]), the slot fitted for
//!   the tile first ([`Executor::fit`]). A sweep before the last writes its last link's output
//!   through an identity tail into the slot's intermediate, and its tile's rectangle of that is
//!   copied into its stage texture; the last sweep's tiles are reduced and counted as chained
//!   tiles are, and draw the same codes, since every texel a sweep writes is the whole stage's.
//!   The stage textures are charged before they are created and retire with the picture at rest.
//! - **Light sweeps.** A picture at rest reading a light behind a spatial step whose stage textures
//!   do not fit is handed light sweeps instead ([`RestLightSweep`]), drawn before its chained tiles:
//!   each tile of a sweep draws the steps before the light over its window, and its rectangle of
//!   the slot's tail intermediate is reduced into the light's block plane
//!   ([`super::light::LightReducer`]); after the sweep's last tile the light is selected and kept,
//!   and the chained tiles read it kept. A light the pipeline keeps already skips its sweep.
//! - **The overview.** A picture at rest handed with an overview ([`GpuRest::overview`]) reduces
//!   each of its final tiles a second time, by the same pass, into an accumulator of the minimap
//!   overview's size, and quantizes it after the last tile into a texture of its own, which then
//!   leaves the picture at rest for the surface's [`super::overview::OverviewStore`]. Its parts are
//!   charged to the overview's ledger ([`super::overview::OVERVIEW_GPU_BUDGET`]) after the rest's
//!   own; one it cannot reserve is refused by version, and the picture at rest is drawn without it.
//!   It yields to the picture at rest: a tile the budget refuses later, nothing retiring, lets the
//!   overview in progress go, refused by version, and is drawn a frame later without it.
//! - **Figures.** What its tiles did, for attributing a slow picture at rest
//!   ([`RestFigures`]): their evaluations summed — refits, rebinds, links run, lights encoded or
//!   restored, window texels — the frames a tile waited for a retirement, and each tile's GPU span
//!   from its preparation to when the queue reported it done ([`TileClock`]). Counters only.
use super::BoundaryTexture;
use super::histogram::{
    Counts, HistogramError, HistogramReadback, HistogramRect, HistogramReduction,
};
use super::{
    AxisCoverage, BoundaryFormat, Charged, GpuFallback, GpuPlan, GpuStep, Held, OUTPUT_FORMAT,
    SAMPLED_FORMAT, answered, buffer_capacity, staged::StageHolder, storage_buffer, tail::encoding,
    validate,
};
use crate::{Executor, Output, State, UNIFORM_SIZE};
use std::sync::Arc;

/// The most tiles a surface draws a frame, whatever their work: what bounds a frame's encoding on
/// the interface thread.
pub const REST_TILES_PER_FRAME: usize = 4;

/// The work a frame's tiles may carry together ([`tile_work`]), its first tile aside, which is
/// always drawn: three 2048 px tiles of one or two pointwise programs, two of up to six. A 2048 px
/// tile of a spatial operation leaves no room for a second, so a heavy stack is drawn a tile a
/// frame and a gesture started meanwhile waits behind one of its tiles at most.
pub const REST_FRAME_WORK: u64 = 3 << 25;

/// What a texel costs in [`tile_work`]'s unit, one pointwise program run at it: whatever its steps,
/// drawing, reducing and counting it, and a spatial operation's passes. Estimates, not
/// measurements: the M4 takes 2 to 4 ms a megapixel a spatial link and about 1 ms a megapixel a
/// pointwise tile.
const TEXEL_WORK: u64 = 6;
const SPATIAL_WORK: u64 = 16;

/// Whether a tile of `next` work is drawn in the frame that has drawn `work` already.
fn joins(work: u64, next: u64) -> bool {
    work == 0 || work + next <= REST_FRAME_WORK
}

/// The estimated work of drawing `plan`'s tile: its window's texels times what each costs, the
/// programs its steps run at it and a spatial operation's passes.
fn tile_work(plan: &GpuPlan) -> u64 {
    let (width, height) = plan.boundary.size();
    let steps: u64 = plan
        .steps
        .iter()
        .map(|step| {
            let passes = match step {
                GpuStep::Spatial(_) => SPATIAL_WORK,
                _ => 0,
            };
            passes + step.programs().count() as u64
        })
        .sum();
    u64::from(width) * u64::from(height) * (TEXEL_WORK + steps)
}

/// The most view pixels a picture at rest is reduced to: the display bounds' 8 megapixels, whose
/// accumulator takes 128 MiB.
pub const REST_VIEW_PIXELS: u64 = 1 << 23;

/// The side of the reduction's and the quantization's workgroups.
const GROUP: u32 = 8;

/// The words of the passes' parameters: the tile's rectangle of the output stage, the view pixels
/// it reaches, the view's size and where each coverage table starts.
const PARAMS: usize = 16;

/// A picture at rest a surface is handed: plain data, as every plan is, so this crate names no core
/// type.
#[derive(Clone, Debug)]
pub struct GpuRest {
    /// Changes whenever the tiles or the reduction do: a picture at rest to draw anew.
    pub version: u64,
    /// The tiles' plans, in the order they are drawn, each slot shape's together, row by row
    /// within a shape: each a region plan of the output stage at full scale, its region the tile,
    /// its boundary derived from the source. They cover the output stage once, which the counts
    /// are the whole stage's for.
    pub tiles: Arc<[GpuPlan]>,
    /// The reduction of the tiles to the view's size, which is the picture drawn; `None` draws
    /// the tiles for their counts alone, and nothing on screen.
    pub reduction: Option<RestReduction>,
    /// The same picture in staged sweeps, drawn in place of the tiles above where its stage
    /// textures fit the budget; `None` draws the tiles, chained.
    pub stages: Option<RestStages>,
    /// Drawn chained, the light sweeps that compute each light behind a spatial step its tiles read
    /// first, with no stage texture; empty for none.
    pub light_sweeps: Arc<[RestLightSweep]>,
    /// The minimap overview its final tiles are reduced to as well, beside the view's reduction:
    /// `None` for none. The tiles, the view and the counts are the same either way.
    pub overview: Option<super::overview::RestOverview>,
}

/// A light sweep of a picture at rest (the core's `GpuLightSweep`): plain data, as the tiles are.
#[derive(Clone, Debug)]
pub struct RestLightSweep {
    /// The light it computes: its own step alone, read kept under its input's key
    /// ([`super::light::LightInput::Kept`], with no stand-in).
    pub light: super::light::GpuLight,
    /// Its tiles' side, a multiple of the light's block, and the format their output is held in,
    /// the boundary's.
    pub side: u32,
    pub format: BoundaryFormat,
    /// Its tiles' plans, row by row over the content stage: each a region plan of the steps before
    /// the light through an identity tail whose intermediate holds their output over the window,
    /// its region the tile's rectangle of the light's stage.
    pub tiles: Arc<[GpuPlan]>,
}

impl RestLightSweep {
    /// Its light's input key, when the light is read kept.
    fn key(&self) -> Option<u64> {
        match self.light.input {
            super::light::LightInput::Kept { key, .. } => Some(key),
            _ => None,
        }
    }

    fn valid(&self) -> bool {
        self.key().is_some()
            && !self.tiles.is_empty()
            && self.tiles.iter().all(|plan| plan.region.is_some())
    }
}

/// A picture at rest in staged sweeps: plain data, as the tiles are.
#[derive(Clone, Debug)]
pub struct RestStages {
    /// The content stage every stage texture holds, and how its texels are held: the boundary's
    /// format, as a chain's intermediates are.
    pub stage: (u32, u32),
    pub format: BoundaryFormat,
    /// How many stage textures the sweeps use in turn.
    pub textures: u32,
    /// The sweeps in the order they are drawn, at least two.
    pub sweeps: Arc<[RestSweep]>,
}

/// One sweep of a staged picture at rest.
#[derive(Clone, Debug)]
pub struct RestSweep {
    /// Its tiles' plans, in the order they are drawn, each a region plan: of the content stage,
    /// through an identity tail whose intermediate holds its last link's output, for a sweep before
    /// the last; of the output stage, as a chained tile's, for the last.
    pub tiles: Arc<[GpuPlan]>,
    /// The stage texture its boundaries are copied out of, each a window of the content stage
    /// ([`super::GpuBoundary::staged`]); `None` for the first, whose boundaries are cut from the
    /// source.
    pub reads: Option<u32>,
    /// What that texture holds, as a key two pictures of one source share when their stacks differ
    /// only from this sweep on; `None` where the caller does not say.
    pub input: Option<u64>,
    /// The stage texture its tiles' rectangles are copied into; `None` for the last.
    pub writes: Option<u32>,
    /// The rectangle of the texture it reads copied into the one it writes before its first tile's,
    /// where its tiles cover only a part of it: a masked sweep's, which leaves the rest as it is.
    pub carries: Option<[u32; 4]>,
}

impl RestStages {
    /// Whether it can be drawn: textures within the holder's count, every sweep but the first
    /// reading a texture and every one but the last writing one, its tiles region plans, a later
    /// sweep's boundaries staged windows of the stage and an earlier sweep's plans ending in an
    /// identity tail over the stage.
    fn valid(&self) -> bool {
        let count = self.sweeps.len();
        let texture = |index: Option<u32>| index.is_none_or(|index| index < self.textures);
        count >= 2
            && (1..=super::staged::STAGE_TEXTURES).contains(&self.textures)
            && self.sweeps.iter().enumerate().all(|(index, sweep)| {
                let last = index == count - 1;
                sweep.reads.is_none() == (index == 0)
                    && sweep.writes.is_none() == last
                    && texture(sweep.reads)
                    && texture(sweep.writes)
                    && (sweep.carries.is_none()
                        || (index > 0 && !last && sweep.reads != sweep.writes))
                    && !sweep.tiles.is_empty()
                    && sweep.tiles.iter().all(|plan| {
                        plan.region.is_some()
                            && plan.boundary.format() == self.format
                            && (index == 0 || plan.boundary.is_staged())
                            && (last || plan.steps.iter().any(
                                |step| matches!(step, GpuStep::Geometry(tail) if tail.identity()),
                            ))
                    })
            })
    }
}

/// A picture at rest's reduction of the output stage to the view's size.
#[derive(Clone, Debug, PartialEq)]
pub struct RestReduction {
    /// The view's size the output stage is reduced to.
    pub view: (u32, u32),
    /// The reduction's coverage of the output stage across and down: for each view column and row,
    /// the output pixels it averages and their weights.
    pub across: AxisCoverage,
    pub down: AxisCoverage,
}

impl GpuRest {
    /// Whether its tiles read a light behind a spatial step, which only its staged sweeps compute
    /// ([`super::light::LightInput`]): drawn chained it would have none.
    fn reads_staged_lights(&self) -> bool {
        self.tiles.iter().any(|tile| {
            tile.lights.iter().any(|light| {
                matches!(
                    light.input,
                    super::light::LightInput::Kept { stand_in: None, .. }
                        | super::light::LightInput::Stage { .. }
                )
            })
        })
    }

    /// Whether it can be drawn: every tile a region plan and, with a reduction, a view within the
    /// bounds with coverage tables of its size.
    fn valid(&self) -> bool {
        !self.tiles.is_empty()
            && self.tiles.iter().all(|tile| tile.region.is_some())
            && self.reduction.as_ref().is_none_or(RestReduction::valid)
            && self
                .overview
                .as_ref()
                .is_none_or(|overview| overview.reduction.valid())
            && self.light_sweeps.iter().all(RestLightSweep::valid)
    }
}

impl RestReduction {
    /// A view within the bounds, and coverage tables of the view's size.
    fn valid(&self) -> bool {
        let axis = |coverage: &AxisCoverage, size: u32| {
            coverage.first.len() == size as usize
                && coverage.offsets.len() == size as usize + 1
                && coverage.offsets.windows(2).all(|pair| pair[0] <= pair[1])
                && coverage
                    .offsets
                    .last()
                    .is_some_and(|last| *last as usize == coverage.weights.len())
        };
        self.view.0 > 0
            && self.view.1 > 0
            && u64::from(self.view.0) * u64::from(self.view.1) <= REST_VIEW_PIXELS
            && axis(&self.across, self.view.0)
            && axis(&self.down, self.view.1)
    }

    /// The coverage tables as the passes read them, across then down, each its first output
    /// pixels, its offsets and its weights' `f32` bits, and where each of the six starts.
    fn tables(&self) -> (Vec<u32>, [u32; 6]) {
        let mut words = Vec::new();
        let mut starts = [0; 6];
        for (axis, coverage) in [&self.across, &self.down].into_iter().enumerate() {
            starts[3 * axis] = words.len() as u32;
            words.extend_from_slice(&coverage.first);
            starts[3 * axis + 1] = words.len() as u32;
            words.extend_from_slice(&coverage.offsets);
            starts[3 * axis + 2] = words.len() as u32;
            words.extend(coverage.weights.iter().map(|weight| weight.to_bits()));
        }
        (words, starts)
    }
}

/// The view indices along one axis whose coverage meets the output pixels `[from, to)`: the half-
/// open range a tile of them reaches. `O(view)`.
fn reach(coverage: &AxisCoverage, from: u32, to: u32) -> (u32, u32) {
    let mut reached = None;
    for (index, first) in coverage.first.iter().enumerate() {
        let count = coverage.offsets[index + 1] - coverage.offsets[index];
        if *first < to && first + count > from {
            let (start, _) = reached.get_or_insert((index as u32, index as u32 + 1));
            reached = Some((*start, index as u32 + 1));
        }
    }
    reached.unwrap_or((0, 0))
}

/// What one frame's evaluation of a surface's slot did ([`Executor::evaluate_lit`]): the
/// figures a measurement attributes a slow tick or tile by. Plain counters, added as the slot
/// works, so they cost nothing per texel and allocate nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvaluationFigures {
    /// Slots replaced by one of another shape: a window of another size refits the slot, its pool
    /// and its light planes with it.
    pub refits: u32,
    /// Buffers outgrown and bound again — the last link's or a link's words or blocks, a light
    /// link's blocks — each forgetting what the link it binds held, so the link runs whole.
    pub rebinds: u32,
    /// The chain's links that encoded passes, its last among them, over every evaluation of the
    /// frame: a refit with lights fits the slot first and runs each link once, with them.
    pub links_run: u32,
    /// Compute passes the spatial steps dispatched.
    pub spatial_passes: u64,
    /// Light links whose passes were encoded, and lights copied in from the pipeline's kept lights
    /// instead ([`super::light::LightCache`]).
    pub lights_encoded: u32,
    pub lights_restored: u32,
    /// The boundary's texels, the window the links run over, and those texels times the links
    /// that ran: what the frame's links drew.
    pub window_texels: u64,
    pub link_texels: u64,
    /// Evaluations that ran each link only where the plan's change reached, and those that ran
    /// every link over the whole window; and the texels the links that ran reached, the window's
    /// for a whole evaluation's.
    pub incremental: u32,
    pub whole: u32,
    pub reached_texels: u64,
    /// Links that, on an incremental evaluation, ran every pass over the whole window once because
    /// their planes did not hold what their mask now needs: a painted mask grown past where its
    /// planes were written.
    pub refilled: u32,
    /// The texels the spatial passes that ran wrote, each over its own rectangle of its plane: the
    /// spatial work, where [`Self::spatial_passes`] counts passes dispatched over nothing too.
    pub spatial_texels: u64,
}

impl EvaluationFigures {
    /// `other` added to these, a window's texels summed.
    fn add(&mut self, other: &Self) {
        self.refits += other.refits;
        self.rebinds += other.rebinds;
        self.links_run += other.links_run;
        self.spatial_passes += other.spatial_passes;
        self.lights_encoded += other.lights_encoded;
        self.lights_restored += other.lights_restored;
        self.window_texels += other.window_texels;
        self.link_texels += other.link_texels;
        self.incremental += other.incremental;
        self.whole += other.whole;
        self.reached_texels += other.reached_texels;
        self.refilled += other.refilled;
        self.spatial_texels += other.spatial_texels;
    }
}

/// When the GPU finished each tile of a picture at rest, as far as the interface learns it without
/// waiting ([`super::timing`]): from the start of the tile's preparation to the first submit or
/// poll after the GPU finished every submission so far, an upper bound. The device Iced creates has
/// no timestamp queries, so this is the per-tile GPU span. Summed and its largest kept.
#[derive(Default)]
struct TileClock {
    tiles: std::sync::atomic::AtomicU64,
    total_us: std::sync::atomic::AtomicU64,
    max_us: std::sync::atomic::AtomicU64,
}

impl TileClock {
    /// Ask the queue to report the tile prepared since `started` once the GPU has finished every
    /// submission so far. Call it right after the tile's last submit.
    fn follow(self: &Arc<Self>, queue: &wgpu::Queue, started: std::time::Instant) {
        let clock = Arc::clone(self);
        queue.on_submitted_work_done(move || {
            use std::sync::atomic::Ordering;
            let us = started.elapsed().as_micros() as u64;
            clock.tiles.fetch_add(1, Ordering::Relaxed);
            clock.total_us.fetch_add(us, Ordering::Relaxed);
            clock.max_us.fetch_max(us, Ordering::Relaxed);
        });
    }

    /// The tiles reported, their spans' sum and the largest, in microseconds.
    fn read(&self) -> (u32, u64, u64) {
        use std::sync::atomic::Ordering;
        (
            self.tiles.load(Ordering::Relaxed) as u32,
            self.total_us.load(Ordering::Relaxed),
            self.max_us.load(Ordering::Relaxed),
        )
    }
}

/// What a surface's diagnostics say of its picture at rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestFigures {
    pub version: u64,
    pub tiles: u32,
    /// The tiles drawn and reduced so far.
    pub drawn: u32,
    /// Every tile is reduced and the rest output quantized: the photograph can be drawn from it.
    pub done: bool,
    /// The next tile waits for its sequence to compile, its source to upload, or the slots released
    /// before it to retire: no frame is asked for it until then.
    pub waiting: bool,
    /// The rest output, its last tile just in, is dissolving in over the plan's output the surface
    /// drew before it: frames are asked for until the dissolve ends.
    pub dissolving: bool,
    /// The interface thread's time, in microseconds, its frames' `prepare` spent drawing its tiles
    /// and quantizing them: what the status bar names as the picture at rest's render.
    pub prepare_us: u64,
    /// Why a tile, or the rest's own textures, could not be drawn: the picture at rest is then the
    /// caller's to draw otherwise.
    pub fallback: Option<GpuFallback>,
    /// The tiles are drawn for their counts alone ([`GpuRest::reduction`] `None`).
    pub counts_only: bool,
    /// The staged sweeps its tiles are drawn in ([`GpuRest::stages`]); zero for chained tiles.
    pub sweeps: u32,
    /// It started from the stage texture the picture before it left ([`KeptStage`]) and draws its
    /// last sweep alone.
    pub resumed: bool,
    /// What its tiles' evaluations did, summed over the tiles drawn: refits, rebinds, links run,
    /// lights encoded or restored, and the windows' texels.
    pub evaluation: EvaluationFigures,
    /// Frames a tile waited for slots released before it to retire, the budget holding it only
    /// then.
    pub retirement_waits: u32,
    /// The tiles whose GPU span the queue has reported, the spans' sum and the largest, in
    /// microseconds ([`TileClock`]): an upper bound, the wait for the next submit in it.
    pub gpu_tiles: u32,
    pub gpu_us: u64,
    pub gpu_max_us: u64,
}

/// The histogram and clipping counts of a picture at rest's tiles, or of a gesture's frame, as
/// the surface holds them: still being counted, on their way back from the GPU, or why there are
/// none. Its clones answer alike.
#[derive(Clone, Debug)]
pub enum RestCounts {
    /// Tiles remain to be counted.
    Counting,
    /// The last tile is counted and the counts are read back ([`HistogramReadback`]).
    Reading(HistogramReadback),
    /// No counts: the reduction could not be made or a tile could not be counted.
    Failed(HistogramError),
}

impl RestCounts {
    /// What a caller is told now, read without waiting.
    pub fn outcome(&self) -> CountsOutcome {
        match self {
            Self::Counting => CountsOutcome::Counting,
            Self::Reading(readback) => match readback.poll() {
                None => CountsOutcome::Counting,
                Some(Ok(counts)) => CountsOutcome::Ready(Box::new(counts)),
                Some(Err(error)) => CountsOutcome::Failed(error),
            },
            Self::Failed(error) => CountsOutcome::Failed(error.clone()),
        }
    }

    /// Whether counts are still on their way.
    pub fn pending(&self) -> bool {
        matches!(self.outcome(), CountsOutcome::Counting)
    }
}

/// A gesture's tick counted: the boundary and the revision of the frame it drew, that frame's
/// size, and its counts.
#[derive(Clone, Debug)]
pub struct TickCounted {
    pub boundary: u64,
    pub revision: u64,
    pub size: (u32, u32),
    pub counts: RestCounts,
}

impl TickCounted {
    /// As the desktop reads it, without a wait.
    pub fn read(&self) -> TickCounts {
        TickCounts {
            boundary: self.boundary,
            revision: self.revision,
            size: self.size,
            counts: self.counts.outcome(),
        }
    }
}

/// The counts of the frame a gesture's tick drew, the frame on screen in motion, as the desktop
/// reads them (`TickCounted::read`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TickCounts {
    /// The boundary the tick's plan was drawn over, and the draft revision it was drawn for.
    pub boundary: u64,
    pub revision: u64,
    /// The frame's size: the displayed-size proxy at Fit and below 100%, the visible region's at
    /// 100% and above.
    pub size: (u32, u32),
    pub counts: CountsOutcome,
}

/// Counts as the desktop reads them (`TickCounted::read`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CountsOutcome {
    /// Not counted yet, or on their way back from the GPU.
    Counting,
    /// The counts, exact over the codes counted.
    Ready(Box<Counts>),
    /// Why there are none.
    Failed(HistogramError),
}

/// The reduction's and the quantization's passes, made once, the first time a surface of the
/// pipeline is handed a picture at rest.
pub struct RestPasses {
    reduce_layout: wgpu::BindGroupLayout,
    reduce: wgpu::ComputePipeline,
    quantize_layout: wgpu::BindGroupLayout,
    quantize: wgpu::ComputePipeline,
}

impl RestPasses {
    /// The passes on `device`, or why there are none: no output encoding installed yet, whose
    /// table and thresholds they decode and quantize through, or a shader the device refused.
    pub fn new(device: &wgpu::Device) -> Result<Self, String> {
        let source = shader(encoding()?);
        validate(&source)?;
        let entry = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let storage = |read_only: bool| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        device.push_error_scope(wgpu::ErrorFilter::Internal);
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let reduce_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("luxforge.gpu_rest.reduce_layout"),
            entries: &[
                entry(0, uniform),
                entry(1, storage(true)),
                entry(2, storage(false)),
                entry(
                    3,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
            ],
        });
        let quantize_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("luxforge.gpu_rest.quantize_layout"),
            // The accumulator as the module declares it, read and written, though this pass reads
            // it only.
            entries: &[
                entry(0, uniform),
                entry(2, storage(false)),
                entry(
                    4,
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: OUTPUT_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("luxforge.gpu_rest.shader"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = |layout: &wgpu::BindGroupLayout, entry: &str| {
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("luxforge.gpu_rest.pipeline_layout"),
                bind_group_layouts: &[layout],
                push_constant_ranges: &[],
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("luxforge.gpu_rest.pipeline"),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let reduce = pipeline(&reduce_layout, "lf_rest_reduce");
        let quantize = pipeline(&quantize_layout, "lf_rest_quantize");
        let validation = answered(device.pop_error_scope());
        let internal = answered(device.pop_error_scope());
        match (validation, internal) {
            (Some(None), Some(None)) => Ok(Self {
                reduce_layout,
                reduce,
                quantize_layout,
                quantize,
            }),
            (Some(Some(error)), _) | (_, Some(Some(error))) => Err(error.to_string()),
            _ => Err("the rest passes' error scopes were not answered without waiting".into()),
        }
    }
}

/// The reduction and the quantization over the output `encoding`'s table and thresholds.
fn shader(encoding: &str) -> String {
    format!(
        "{encoding}
@group(0) @binding(0) var<uniform> lf_rest_params: array<vec4<u32>, 4>;
@group(0) @binding(1) var<storage, read> lf_rest_tables: array<u32>;
@group(0) @binding(2) var<storage, read_write> lf_rest_sums: array<vec4<f32>>;
@group(0) @binding(3) var lf_rest_tile: texture_2d<f32>;

// Each view pixel the tile reaches: the tile's codes it covers, decoded and weighted across, then
// down, added to what the tiles before added. One invocation a view pixel, so nothing races.
@compute @workgroup_size({GROUP}, {GROUP}, 1)
fn lf_rest_reduce(@builtin(global_invocation_id) id: vec3<u32>) {{
    let tile = lf_rest_params[0];
    let view = lf_rest_params[1];
    let across = lf_rest_params[2];
    let down = lf_rest_params[3];
    let x = view.x + id.x;
    let y = view.y + id.y;
    if x >= view.z || y >= view.w {{
        return;
    }}
    let column = lf_rest_tables[across.y + x];
    let columns = vec2<u32>(lf_rest_tables[across.z + x], lf_rest_tables[across.z + x + 1u]);
    let row = lf_rest_tables[down.x + y];
    let rows = vec2<u32>(lf_rest_tables[down.y + y], lf_rest_tables[down.y + y + 1u]);
    var sum = vec3<f32>(0.0);
    for (var j = rows.x; j < rows.y; j = j + 1u) {{
        let sy = row + (j - rows.x);
        if sy < tile.y || sy >= tile.w {{
            continue;
        }}
        var along = vec3<f32>(0.0);
        for (var i = columns.x; i < columns.y; i = i + 1u) {{
            let sx = column + (i - columns.x);
            if sx < tile.x || sx >= tile.z {{
                continue;
            }}
            let texel = textureLoad(lf_rest_tile, vec2<i32>(i32(sx - tile.x), i32(sy - tile.y)), 0);
            let code = vec3<u32>(round(texel.rgb * 255.0));
            let linear = vec3<f32>(
                lf_output_decode(code.r),
                lf_output_decode(code.g),
                lf_output_decode(code.b),
            );
            along = along + bitcast<f32>(lf_rest_tables[across.w + i]) * linear;
        }}
        sum = sum + bitcast<f32>(lf_rest_tables[down.z + j]) * along;
    }}
    let at = y * across.x + x;
    lf_rest_sums[at] = lf_rest_sums[at] + vec4<f32>(sum, 0.0);
}}

@group(0) @binding(4) var lf_rest_output: texture_storage_2d<rgba8unorm, write>;

// Every view pixel's average quantized as the output is: its codes over 255, opaque.
@compute @workgroup_size({GROUP}, {GROUP}, 1)
fn lf_rest_quantize(@builtin(global_invocation_id) id: vec3<u32>) {{
    let width = lf_rest_params[2].x;
    let height = lf_rest_params[3].w;
    if id.x >= width || id.y >= height {{
        return;
    }}
    let sum = lf_rest_sums[id.y * width + id.x];
    let codes = vec3<f32>(
        f32(lf_output_code(sum.r)),
        f32(lf_output_code(sum.g)),
        f32(lf_output_code(sum.b)),
    );
    textureStore(lf_rest_output, vec2<i32>(id.xy), vec4<f32>(codes / 255.0, 1.0));
}}
"
    )
}

/// What a picture at rest's reduction to the view holds besides its tile slot, which retires as one.
pub struct RestParts {
    sums: Charged,
    tables: Charged,
    params: Charged,
    output: Output,
}

/// The most a stage texture kept between pictures at rest takes: a 24-megapixel JPEG's is 192 MB
/// and a RAW's 384 MB. A larger photograph's is let go, and every picture of it drawn whole.
pub const KEPT_STAGE_BYTES: u64 = 512 << 20;

/// The stage texture the last sweep of the picture at rest before read: the whole stack up to that
/// sweep at full resolution. A picture whose stack differs only after it — a vignette, a crop, the
/// last mask's Presence — draws its last sweep alone. Charged to the GPU-preview budget, which
/// lets it go before it refuses anything else.
pub(crate) struct KeptStage {
    /// What it holds ([`RestSweep::input`]).
    key: u64,
    /// The rectangle of the stage it holds it over, `[x0, y0, x1, y1)`.
    covers: [u32; 4],
    format: BoundaryFormat,
    holder: StageHolder,
}

/// The rectangle holding every one of `rects`, `[x0, y0, x1, y1)`; `None` for none.
fn bounding(rects: impl Iterator<Item = [u32; 4]>) -> Option<[u32; 4]> {
    rects.reduce(|a, b| {
        [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]
    })
}

fn contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

/// What `tiles` of a later sweep read of the stage: their windows, and all of it where one reads a
/// light the whole of it is reduced to.
fn needed(tiles: &[GpuPlan]) -> Option<[u32; 4]> {
    let light = tiles.iter().flat_map(|tile| tile.lights.iter());
    let whole = light
        .filter(|light| matches!(light.input, super::light::LightInput::Stage { .. }))
        .map(|light| [0, 0, light.stage.0, light.stage.1]);
    let windows = tiles.iter().map(|tile| {
        let [x, y] = tile.texels.origin.map(|at| at.max(0.0) as u32);
        let (width, height) = tile.boundary.size();
        [x, y, x + width, y + height]
    });
    bounding(windows.chain(whole))
}

/// The rectangle of the stage `tiles` of an earlier sweep write.
fn written_over(tiles: &[GpuPlan]) -> Option<[u32; 4]> {
    bounding(tiles.iter().filter_map(|tile| Some(tile.region?.rect)))
}

/// A picture at rest's reduction to the view: its coverage, its parts and the rest output's
/// storage view.
struct Reduce {
    view: (u32, u32),
    across: AxisCoverage,
    down: AxisCoverage,
    starts: [u32; 6],
    parts: RestParts,
    /// The rest output as the quantization writes it.
    storage: wgpu::TextureView,
}

/// A surface's picture at rest: its tiles, the slot they are drawn through, how far it has got,
/// the reduction to the view with its accumulator and rest output, and the counts.
pub struct RestSlot {
    version: u64,
    /// Every tile it draws, in order: the chained tiles, or each sweep's in turn.
    tiles: Arc<[GpuPlan]>,
    /// For a staged picture, each tile's place among the sweeps, indexed as the tiles; empty for
    /// chained tiles, every one the output's.
    places: Vec<Place>,
    /// The stage textures a staged picture's sweeps write and read, charged; empty when chained.
    stages: Vec<StageHolder>,
    /// The format they hold, which a light reduced from one reads ([`super::light::StagesIn`]).
    stage_format: Option<BoundaryFormat>,
    /// The first tile whose codes are the output's: the last sweep's first, or the first.
    first_output: usize,
    /// The staged sweeps its tiles are drawn in; zero for chained tiles.
    sweeps: u32,
    /// It draws its last sweep alone, from a kept stage texture.
    resumed: bool,
    /// What the last sweep's stage texture is kept as once it is whole: its key, the rectangle of
    /// the stage it holds and its place among the textures.
    keeps: Option<(u64, [u32; 4], usize)>,
    /// The light sweeps drawn before its chained tiles, and the reducer of the one being drawn.
    light_sweeps: Arc<[RestLightSweep]>,
    reducer: Option<super::light::LightReducer>,
    /// The next tile to draw.
    next: usize,
    /// Why a tile could not be drawn; the rest draws nothing more.
    fallback: Option<GpuFallback>,
    /// The slot every tile is drawn through, apart from the surface's own GPU slot, which a
    /// gesture's plan keeps.
    tile: Box<State>,
    /// The reduction to the view's size; `None` for the counts' tiles alone.
    reduce: Option<Reduce>,
    /// The bytes of the reduction's parts, charged.
    bytes: u64,
    /// The minimap overview's reduction in progress, until its last tile is in and the finished
    /// overview leaves for the surface's store.
    overview: Option<OverviewReduce>,
    /// An overview in progress let go for a tile the budget refused, and why, until the surface
    /// records its refusal.
    overview_yielded: Option<(u64, GpuFallback)>,
    /// The rest output holds every tile's reduction, quantized, and the counts are read back.
    done: bool,
    /// The last frame found the next tile waiting for its sequence, its source or a retirement.
    waiting: bool,
    /// The interface thread's time its tiles and quantization took so far.
    prepare_us: u64,
    /// The tiles' histogram and clipping counts.
    counts: RestCounts,
    /// What the tiles' evaluations did, summed, and the frames a tile waited for a retirement.
    evaluation: EvaluationFigures,
    retirement_waits: u32,
    /// Each tile's GPU span, as the queue reports it.
    clock: Arc<TileClock>,
}

/// A picture at rest's minimap overview in progress: its version, its reduction and what its parts
/// are charged to the overview's ledger.
struct OverviewReduce {
    version: u64,
    reduce: Reduce,
    bytes: u64,
    /// Every tile is reduced and quantized: the overview is finished.
    done: bool,
}

/// A staged tile's place: the stage texture its boundary is copied out of, and the one its
/// rectangle is copied into, a tile that writes none being the output's.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    reads: Option<u32>,
    writes: Option<u32>,
    /// What is copied from the one into the other before its rectangle, its sweep's first tile's
    /// ([`RestSweep::carries`]).
    carries: Option<[u32; 4]>,
    /// For a light sweep's tile, the sweep, and the place of the tile after its last.
    light: Option<(usize, usize)>,
}

impl RestSlot {
    /// The rest output, once its last tile is in it; none for the counts' tiles alone.
    pub fn output(&self) -> Option<&Output> {
        self.reduce
            .as_ref()
            .filter(|_| self.done)
            .map(|reduce| &reduce.parts.output)
    }

    pub fn figures(&self) -> RestFigures {
        let (gpu_tiles, gpu_us, gpu_max_us) = self.clock.read();
        RestFigures {
            evaluation: self.evaluation,
            retirement_waits: self.retirement_waits,
            gpu_tiles,
            gpu_us,
            gpu_max_us,
            version: self.version,
            tiles: self.tiles.len() as u32,
            drawn: self.next as u32,
            done: self.done,
            waiting: self.waiting,
            prepare_us: self.prepare_us,
            dissolving: false,
            fallback: self.fallback,
            counts_only: self.reduce.is_none(),
            sweeps: self.sweeps,
            resumed: self.resumed,
        }
    }

    /// Its version, and its counts as they stand.
    pub fn counts(&self) -> (u64, RestCounts) {
        (self.version, self.counts.clone())
    }

    /// The overview version it reduces its tiles to now, if any.
    pub fn overview_version(&self) -> Option<u64> {
        self.overview.as_ref().map(|overview| overview.version)
    }

    /// Whether tiles remain to draw, which the widget asks the next frame for.
    pub fn pending(&self) -> bool {
        !self.done && self.fallback.is_none()
    }
}

impl Reduce {
    /// The tile just drawn, `plan`, its codes in `texture` at `(0, 0, width, height)`: encode its
    /// share of the area average into the accumulator.
    fn tile_drawn(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        passes: &RestPasses,
        texture: &wgpu::Texture,
        plan: &GpuPlan,
    ) {
        let Some(region) = plan.region else {
            return;
        };
        let [x0, y0, x1, y1] = region.rect;
        let (vx0, vx1) = reach(&self.across, x0, x1);
        let (vy0, vy1) = reach(&self.down, y0, y1);
        if vx0 >= vx1 || vy0 >= vy1 {
            return;
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("luxforge.gpu_rest.reduce_bindings"),
            layout: &passes.reduce_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.parts.params.buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.parts.tables.buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.parts.sums.buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("luxforge.gpu_rest.reduce"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&passes.reduce);
        pass.set_bind_group(0, &bindings, &[]);
        pass.dispatch_workgroups((vx1 - vx0).div_ceil(GROUP), (vy1 - vy0).div_ceil(GROUP), 1);
    }

    /// The parameters of a pass over the tile `rect` of the output stage.
    fn params(&self, rect: [u32; 4]) -> [u32; PARAMS] {
        let [x0, y0, x1, y1] = rect;
        let (vx0, vx1) = reach(&self.across, x0, x1);
        let (vy0, vy1) = reach(&self.down, y0, y1);
        let s = self.starts;
        [
            x0,
            y0,
            x1,
            y1,
            vx0,
            vy0,
            vx1,
            vy1,
            self.view.0,
            s[0],
            s[1],
            s[2],
            s[3],
            s[4],
            s[5],
            self.view.1,
        ]
    }

    /// Quantize the accumulator into the rest output, once its last tile is in.
    fn quantize(&self, device: &wgpu::Device, queue: &wgpu::Queue, passes: &RestPasses) {
        queue.write_buffer(
            &self.parts.params.buffer,
            0,
            &le_bytes(&self.params([0; 4])),
        );
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("luxforge.gpu_rest.quantize_bindings"),
            layout: &passes.quantize_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.parts.params.buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.parts.sums.buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&self.storage),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("luxforge.gpu_rest.quantize_encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("luxforge.gpu_rest.quantize"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&passes.quantize);
            pass.set_bind_group(0, &bindings, &[]);
            pass.dispatch_workgroups(self.view.0.div_ceil(GROUP), self.view.1.div_ceil(GROUP), 1);
        }
        queue.submit([encoder.finish()]);
    }
}

fn le_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// The surface's histogram reduction, made the first time it counts and kept for its life: the
/// kernel compiled once, its counts buffer cleared for each picture at rest. Why there is none.
fn reduction<'a>(
    pipeline: &Executor,
    device: &wgpu::Device,
    held: &'a mut Option<HistogramReduction>,
) -> Result<&'a mut HistogramReduction, HistogramError> {
    if held.is_none() {
        *held = Some(HistogramReduction::new(pipeline, device)?);
    }
    Ok(held.as_mut().expect("made above"))
}

/// What a reduction to the view charges the budget, by its parts.
struct ReductionBytes {
    sums: u64,
    tables: u64,
    params: u64,
    output: u64,
}

impl ReductionBytes {
    /// `reduction`'s on `device`, its tables `words` long.
    fn of(
        device: &wgpu::Device,
        reduction: &RestReduction,
        words: usize,
    ) -> Result<Self, GpuFallback> {
        let texels = u64::from(reduction.view.0) * u64::from(reduction.view.1);
        Ok(Self {
            sums: buffer_capacity(device, texels * 16)?,
            tables: buffer_capacity(device, (words.max(1) * 4) as u64)?,
            params: (PARAMS * 4) as u64,
            output: texels * 4,
        })
    }

    fn total(&self) -> u64 {
        self.sums + self.tables + self.params + self.output + UNIFORM_SIZE as u64
    }
}

impl Executor {
    /// Draw `surface`'s picture at rest, `rest`: another version than the one it holds starts over,
    /// none lets it go. A frame draws one tile, and more while their estimated work together stays
    /// within [`REST_FRAME_WORK`], [`REST_TILES_PER_FRAME`] at most; each is counted, and the last
    /// quantizes the rest output and reads the counts back. A tile the stage cannot draw
    /// yet — its sequence compiling, its source uploading — waits for a later frame; any other
    /// fallback stops the picture at rest, naming why. No tile is drawn while the surface's lean slot
    /// is part way through its picture ([`GpuFallback::Drawing`]).
    pub fn prepare_rest(
        &mut self,
        surface: &mut State,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        rest: Option<&GpuRest>,
    ) {
        let Some(rest) = rest else {
            self.release_rest(surface);
            return;
        };
        // While the surface's own picture is drawn a submission a frame, which takes the budget's
        // room, the tiles wait: the frames it asks for bring the one that goes on with them.
        if surface.drawing {
            return;
        }
        // The view waits for a light that no sweep still to come computes, let go for a drag's
        // since: every sweep again, once, none skipped for a stage texture kept from before.
        if surface.lights_wanted {
            self.release_kept_stage();
            if surface.relit != Some(rest.version)
                && surface
                    .rest
                    .as_ref()
                    .is_some_and(|slot| slot.done || slot.resumed)
            {
                surface.relit = Some(rest.version);
                self.release_rest(surface);
                self.release_kept_stage();
                self.figures.wake();
            }
        }
        if surface
            .rest
            .as_ref()
            .is_none_or(|slot| slot.version != rest.version)
        {
            self.release_rest(surface);
            surface.rest_refused = None;
            if !rest.valid() {
                surface.rest_refused = Some((rest.version, GpuFallback::PipelineFailed));
                return;
            }
            // What the surface drew before may still be retiring, the last picture's slot or its
            // own: the stage textures are created once the budget holds them, a frame later.
            if self.stages_wait(device, rest) {
                return;
            }
            // What drew the picture on screen is room these sweeps need: its output stays shown,
            // and the next plan is drawn whole.
            if self.stages_lack(device, rest)
                && let Some(slot) = surface.gpu.as_mut().filter(|slot| slot.trimmable())
                && self.trim(slot, device).is_ok()
            {
                self.figures.wake();
                return;
            }
            match self.allocate_rest(device, queue, rest) {
                Ok(mut slot) => {
                    if let Err(error) = reduction(self, device, &mut surface.histogram) {
                        slot.counts = RestCounts::Failed(error);
                    }
                    // The overview after the rest's own parts: one that cannot be reserved is
                    // refused by version, and the rest is drawn without it.
                    if let Some(overview) = &rest.overview {
                        let charge = |bytes| self.charge_overview(bytes);
                        match self.allocate_reduction(device, queue, &overview.reduction, charge) {
                            Ok((reduce, bytes)) => {
                                slot.overview = Some(OverviewReduce {
                                    version: overview.version,
                                    reduce,
                                    bytes,
                                    done: false,
                                });
                            }
                            Err(fallback) => {
                                surface.overview_refused(overview.version, fallback);
                            }
                        }
                    }
                    surface.rest = Some(Box::new(slot));
                }
                Err(fallback) => {
                    surface.rest_refused = Some((rest.version, fallback));
                    return;
                }
            }
        }
        let Some(slot) = surface.rest.as_deref_mut() else {
            return;
        };
        if !slot.pending() {
            return;
        }
        let passes = match slot.reduce.is_some() || slot.overview.is_some() {
            false => None,
            true => match self.gpu.rest_passes(device) {
                Some(Ok(passes)) => Some(Arc::clone(passes)),
                _ => {
                    slot.fallback = Some(GpuFallback::PipelineFailed);
                    return;
                }
            },
        };
        let started = std::time::Instant::now();
        self.draw_rest(
            slot,
            surface.histogram.as_mut(),
            device,
            queue,
            passes.as_deref(),
        );
        slot.prepare_us += started.elapsed().as_micros() as u64;
        if let Some((version, fallback)) = slot.overview_yielded.take() {
            surface.overview_refused(version, fallback);
        }
        let Some(slot) = surface.rest.as_deref_mut() else {
            return;
        };
        // A finished overview leaves the picture at rest for the surface's store, its accumulator,
        // tables and parameters retired; the texture stays charged to the overview's ledger.
        if let Some(overview) = slot.overview.take_if(|overview| overview.done) {
            let OverviewReduce {
                version,
                reduce,
                bytes,
                ..
            } = overview;
            let RestParts {
                sums,
                tables,
                params,
                output,
            } = reduce.parts;
            let kept = super::overview::texture_bytes((output.width, output.height));
            self.retire_overview(
                super::overview::OverviewHeld::Buffers(vec![sums, tables, params]),
                bytes - kept,
            );
            self.adopt_overview(
                surface,
                super::overview::Finished {
                    version,
                    output,
                    bytes: kept,
                },
            );
        }
    }

    /// Whether the budget cannot hold the stage textures `rest` is drawn in now, and may once what is
    /// retiring has retired.
    fn stages_wait(&self, device: &wgpu::Device, rest: &GpuRest) -> bool {
        // Read before what is in use: a retirement returns its charge before it counts as ended.
        let retiring = self
            .figures
            .retirement_pending
            .load(std::sync::atomic::Ordering::Acquire)
            > 0;
        retiring && self.stages_lack(device, rest)
    }

    /// Whether the budget cannot hold the stage textures `rest` is drawn in now, beside its
    /// reduction to the view, which is charged before them.
    fn stages_lack(&self, device: &wgpu::Device, rest: &GpuRest) -> bool {
        let Some(stages) = rest.stages.as_ref().filter(|stages| stages.valid()) else {
            return false;
        };
        let (width, height) = stages.stage;
        let bytes = u64::from(width)
            * u64::from(height)
            * stages.format.texel_bytes() as u64
            * u64::from(stages.textures)
            + rest
                .reduction
                .as_ref()
                .and_then(|reduction| {
                    let (words, _) = reduction.tables();
                    ReductionBytes::of(device, reduction, words.len()).ok()
                })
                .map_or(0, |bytes| bytes.total());
        let kept = self
            .kept_stage
            .as_ref()
            .map_or(0, |kept| kept.holder.bytes());
        let preview = &self.figures.preview;
        preview.in_use().saturating_add(bytes) > preview.budget().saturating_add(kept)
    }

    /// The tiles `slot` draws this frame, each reduced to the view and counted, and after its last
    /// the quantization and the counts' readback: what one frame's `prepare` spends on a picture at
    /// rest. `passes` are the reduction's, for a picture at rest with one.
    fn draw_rest(
        &mut self,
        slot: &mut RestSlot,
        mut histogram: Option<&mut HistogramReduction>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        passes: Option<&RestPasses>,
    ) {
        let mut work = 0;
        for _ in 0..REST_TILES_PER_FRAME {
            let Some(plan) = slot.tiles.get(slot.next).cloned() else {
                break;
            };
            let tile_work = tile_work(&plan);
            if !joins(work, tile_work) {
                break;
            }
            // A fresh evaluation of the tile's own boundary: nothing the slot holds of another
            // tile is reused, but a repair step's solved planes, which no window decides.
            self.keep_repairs(&mut slot.tile, &plan);
            if let Some(tile) = slot.tile.gpu.as_mut() {
                tile.forget_evaluation();
            }
            slot.waiting = false;
            let started = std::time::Instant::now();
            let place = slot.places.get(slot.next).copied();
            // A light sweep's tile: skipped with its sweep where the light is kept already, its
            // reducer made at its first tile.
            if let Some((sweep, end)) = place.and_then(|place| place.light) {
                match self.light_sweep_start(slot, device, queue, sweep) {
                    Ok(true) => {}
                    Ok(false) => {
                        slot.next = end;
                        continue;
                    }
                    Err(GpuFallback::Compiling) => {
                        slot.waiting = true;
                        return;
                    }
                    Err(fallback) => {
                        if !self.yield_overview(slot, &fallback) {
                            slot.fallback = Some(fallback);
                            self.release_gpu(&mut slot.tile);
                        }
                        return;
                    }
                }
            }
            work += tile_work;
            // A later sweep's boundary: the slot fitted for it, then its window copied out of the
            // stage texture the sweep before it wrote.
            // What the fit and the evaluation did, whatever they answered: a refit or a light
            // encoded before a wait is work done. Each starts its figures afresh.
            slot.tile.evaluation = EvaluationFigures::default();
            let copied = match place.and_then(|place| place.reads) {
                Some(reads) => self.copy_out(slot, device, queue, &plan, reads),
                None => Ok(()),
            };
            slot.evaluation.add(&slot.tile.evaluation);
            let evaluated = copied.and_then(|()| {
                // A light behind a spatial step is reduced from the stage texture the tile's sweep
                // reads, before its first tile, and kept for the rest.
                let stages = slot.stage_format.map(|format| super::light::StagesIn {
                    holders: &slot.stages,
                    format,
                });
                let evaluated =
                    self.evaluate_staged(&mut slot.tile, device, queue, &plan, None, stages);
                slot.evaluation.add(&slot.tile.evaluation);
                evaluated
            });
            match evaluated {
                Ok(_) => {}
                Err(
                    GpuFallback::Compiling
                    | GpuFallback::SourceUploading { .. }
                    | GpuFallback::Drawing,
                ) => {
                    slot.waiting = true;
                    return;
                }
                // The budget holds this tile once what the tiles before it released has retired,
                // their slots refitted to another window's size: it is drawn a frame later, as a
                // tick waits for the slot it replaces.
                Err(refused @ GpuFallback::BudgetExceeded { .. })
                    if self.retiring_since(&refused) =>
                {
                    slot.waiting = true;
                    slot.retirement_waits += 1;
                    return;
                }
                Err(fallback) => {
                    if !self.yield_overview(slot, &fallback) {
                        slot.fallback = Some(fallback);
                        self.release_gpu(&mut slot.tile);
                    }
                    return;
                }
            }
            // A light sweep's tile: its rectangle of the steps' output reduced into the light's block
            // plane, and after the sweep's last the light selected and kept.
            if let Some((sweep, end)) = place.and_then(|place| place.light) {
                if let Err(fallback) = self.light_sweep_tile(slot, device, queue, &plan, sweep, end)
                {
                    slot.fallback = Some(fallback);
                    self.release_gpu(&mut slot.tile);
                    return;
                }
                slot.clock.follow(queue, started);
                slot.next += 1;
                continue;
            }
            // A sweep before the last: its tile's rectangle of its last link's output, which its
            // identity tail's intermediate holds over the window, copied into its stage texture.
            if let Some(writes) = place.and_then(|place| place.writes) {
                let copied = slot
                    .tile
                    .gpu
                    .as_ref()
                    .zip(slot.stages.get(writes as usize))
                    .zip(plan.region)
                    .and_then(|((tile, stage), region)| {
                        let intermediate = &tile.intermediate.as_ref()?.texture;
                        let origin = plan.texels.origin.map(|at| at.max(0.0) as u32);
                        let [x0, y0, _, _] = region.rect;
                        let mut encoder =
                            device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                                label: Some("luxforge.gpu_rest.stage_in_encoder"),
                            });
                        if let Some((from, rect)) = place.and_then(|place| {
                            let from = slot.stages.get(place.reads? as usize)?;
                            Some((from, place.carries?))
                        }) {
                            from.carry(&mut encoder, stage, rect);
                        }
                        stage.copy_in(
                            &mut encoder,
                            intermediate,
                            (x0 - origin[0], y0 - origin[1]),
                            region.rect,
                        );
                        Some(encoder.finish())
                    });
                match copied {
                    Some(commands) => queue.submit([commands]),
                    None => {
                        slot.fallback = Some(GpuFallback::PipelineFailed);
                        self.release_gpu(&mut slot.tile);
                        return;
                    }
                };
                slot.clock.follow(queue, started);
                slot.next += 1;
                continue;
            }
            let Some(texture) = slot
                .tile
                .gpu
                .as_ref()
                .map(|tile| tile.output().tiles[0].texture.clone())
            else {
                slot.fallback = Some(GpuFallback::PipelineFailed);
                return;
            };
            let rect = plan.region.map_or([0; 4], |region| region.rect);
            let first = slot.next == slot.first_output;
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("luxforge.gpu_rest.tile_encoder"),
            });
            // The view's reduction and the overview's, each its own accumulator and parameters,
            // from the same codes.
            let overview = slot.overview.as_ref().map(|overview| &overview.reduce);
            for reduce in slot.reduce.iter().chain(overview) {
                let Some(passes) = passes else {
                    break;
                };
                queue.write_buffer(
                    &reduce.parts.params.buffer,
                    0,
                    &le_bytes(&reduce.params(rect)),
                );
                if first {
                    encoder.clear_buffer(&reduce.parts.sums.buffer, 0, None);
                }
                reduce.tile_drawn(device, &mut encoder, passes, &texture, &plan);
            }
            // The tile's own codes, at the output's first texels, past its halo: counted into the
            // whole stage's counts, which its first tile clears.
            if let (RestCounts::Counting, Some(histogram)) =
                (&slot.counts, histogram.as_deref_mut())
            {
                if first {
                    histogram.clear(&mut encoder);
                }
                let [x0, y0, x1, y1] = rect;
                let counted = histogram.reduce(
                    &mut encoder,
                    &texture,
                    HistogramRect {
                        x: 0,
                        y: 0,
                        width: x1 - x0,
                        height: y1 - y0,
                    },
                );
                if let Err(error) = counted {
                    slot.counts = RestCounts::Failed(error);
                }
            }
            queue.submit([encoder.finish()]);
            slot.clock.follow(queue, started);
            slot.next += 1;
        }
        if slot.next < slot.tiles.len() {
            return;
        }
        // The counts' staging copy the budget holds only once what the tiles released has retired
        // waits a frame for the retirement, as a tile does: refused now, the picture at rest would
        // lose counts its own budget holds.
        let preview = &self.figures.preview;
        if matches!(slot.counts, RestCounts::Counting)
            && histogram.is_some()
            && preview
                .in_use()
                .saturating_add(super::histogram::COUNT_BYTES)
                > preview.budget()
            && self
                .figures
                .retirement_pending
                .load(std::sync::atomic::Ordering::Acquire)
                > 0
        {
            slot.waiting = true;
            slot.retirement_waits += 1;
            return;
        }
        slot.waiting = false;
        // The last tile is in: quantize the accumulator into the rest output, read the counts back
        // and let the tile slot go, which nothing draws again.
        if let (Some(reduce), Some(passes)) = (&mut slot.reduce, passes) {
            reduce.quantize(device, queue, passes);
            reduce.parts.output.version = slot.version;
        }
        if let (Some(overview), Some(passes)) = (&mut slot.overview, passes) {
            overview.reduce.quantize(device, queue, passes);
            overview.reduce.parts.output.version = overview.version;
            overview.done = true;
        }
        if let (RestCounts::Counting, Some(histogram)) = (&slot.counts, histogram) {
            let encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("luxforge.gpu_rest.counts_encoder"),
            });
            slot.counts = RestCounts::Reading(histogram.read_back(queue, encoder));
        }
        slot.done = true;
        self.release_gpu(&mut slot.tile);
        // This picture reads the stage textures no more; the next may start from the last.
        self.release_stages(slot);
        self.figures.wake();
    }

    /// Let `slot`'s overview in progress go for a tile the budget refused with `fallback`: retired,
    /// refused by version, and the tile drawn a frame later, once the retirement returns its
    /// charge. The overview never costs the picture at rest its tiles. False, changing nothing,
    /// for another fallback or with no overview in progress.
    fn yield_overview(&self, slot: &mut RestSlot, fallback: &GpuFallback) -> bool {
        if !matches!(fallback, GpuFallback::BudgetExceeded { .. }) {
            return false;
        }
        let Some(overview) = slot.overview.take() else {
            return false;
        };
        self.retire_overview(
            super::overview::OverviewHeld::Parts(Box::new(overview.reduce.parts)),
            overview.bytes,
        );
        slot.overview_yielded = Some((overview.version, *fallback));
        slot.waiting = true;
        slot.retirement_waits += 1;
        true
    }

    /// Fit `slot`'s tile slot for `plan`, a later sweep's tile, and copy its boundary, the window
    /// of the content stage its texel map starts at, out of stage texture `reads`; the slot then
    /// holds the boundary's version, and evaluates its links from it.
    fn copy_out(
        &mut self,
        slot: &mut RestSlot,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &GpuPlan,
        reads: u32,
    ) -> Result<(), GpuFallback> {
        self.fit(&mut slot.tile, device, queue, plan)?;
        let tile = slot.tile.gpu.as_mut().ok_or(GpuFallback::PipelineFailed)?;
        let stage = slot
            .stages
            .get(reads as usize)
            .ok_or(GpuFallback::PipelineFailed)?;
        let origin = plan.texels.origin.map(|at| at.max(0.0) as u32);
        let (width, height) = plan.boundary.size();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("luxforge.gpu_rest.stage_out_encoder"),
        });
        stage.copy_out(
            &mut encoder,
            &tile.boundary,
            [origin[0], origin[1], width, height],
        );
        queue.submit([encoder.finish()]);
        tile.boundary_version = Some(plan.boundary.version());
        tile.uploading = None;
        Ok(())
    }

    /// Begin light sweep `sweep` of `slot` at its first tile: `false` where the pipeline keeps its
    /// light already, so the sweep is skipped; otherwise its light step's sequence ready and its
    /// reducer made, charged. A later tile of the sweep finds the reducer made.
    fn light_sweep_start(
        &mut self,
        slot: &mut RestSlot,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        sweep: usize,
    ) -> Result<bool, GpuFallback> {
        if slot.reducer.is_some() {
            return Ok(true);
        }
        let planned = slot
            .light_sweeps
            .get(sweep)
            .cloned()
            .ok_or(GpuFallback::PipelineFailed)?;
        let key = planned.key().ok_or(GpuFallback::PipelineFailed)?;
        if self.keeps_light(&planned.light, key) {
            return Ok(false);
        }
        self.gpu.pipeline(
            device,
            &planned.light.steps,
            super::light::LIGHT_FORMAT,
            &self.figures.preview,
        )?;
        slot.reducer = Some(self.light_reducer(
            device,
            queue,
            &planned.light,
            planned.format,
            planned.side,
        )?);
        Ok(true)
    }

    /// Light sweep `sweep`'s tile `plan`, just evaluated by `slot`'s tile slot: its rectangle of the
    /// steps' output, which the slot's tail intermediate holds over the window, reduced into the
    /// light's block plane; and at `end`, past the sweep's last tile, the light selected and kept
    /// and the reducer let go.
    fn light_sweep_tile(
        &mut self,
        slot: &mut RestSlot,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &GpuPlan,
        sweep: usize,
        end: usize,
    ) -> Result<(), GpuFallback> {
        let planned = slot
            .light_sweeps
            .get(sweep)
            .cloned()
            .ok_or(GpuFallback::PipelineFailed)?;
        let (compiled, _) = self.gpu.pipeline(
            device,
            &planned.light.steps,
            super::light::LIGHT_FORMAT,
            &self.figures.preview,
        )?;
        let support = self.gpu.support.clone().ok_or(GpuFallback::NoAdapter)?;
        let region = plan.region.ok_or(GpuFallback::PipelineFailed)?;
        let origin = plan.texels.origin.map(|at| at.max(0.0) as u32);
        let [x0, y0, _, _] = region.rect;
        let intermediate = slot
            .tile
            .gpu
            .as_ref()
            .and_then(|tile| tile.intermediate.as_ref())
            .map(|intermediate| intermediate.texture.clone())
            .ok_or(GpuFallback::PipelineFailed)?;
        let reducer = slot.reducer.as_mut().ok_or(GpuFallback::PipelineFailed)?;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("luxforge.gpu_rest.light_sweep_encoder"),
        });
        reducer.reduce(
            (device, &mut encoder),
            (&compiled, &support),
            &intermediate,
            (x0 - origin[0], y0 - origin[1]),
            region.rect,
        )?;
        if slot.next + 1 == end {
            reducer.select((device, &mut encoder), (&compiled, &support))?;
            let key = planned.key().ok_or(GpuFallback::PipelineFailed)?;
            let reducer = slot.reducer.take().expect("the sweep's reducer");
            self.keep_reduced(device, &mut encoder, &reducer, &planned.light, key)?;
            queue.submit([encoder.finish()]);
            self.retire_reducer(reducer);
        } else {
            queue.submit([encoder.finish()]);
        }
        Ok(())
    }

    /// Retire `slot`'s stage textures, through the retirement worker, but the one its last sweep
    /// reads, once every tile before that sweep is in it ([`KeptStage`]).
    fn release_stages(&mut self, slot: &mut RestSlot) {
        let mut stages = std::mem::take(&mut slot.stages);
        let whole = slot.next >= slot.first_output;
        if let Some((key, covers, at)) = slot.keeps.take().filter(|_| whole)
            && let Some(format) = slot.stage_format
            && stages
                .get(at)
                .is_some_and(|holder| holder.bytes() <= KEPT_STAGE_BYTES)
        {
            self.release_kept_stage();
            self.kept_stage = Some(KeptStage {
                key,
                covers,
                format,
                holder: stages.swap_remove(at),
            });
        }
        let bytes = stages.iter().map(StageHolder::bytes).sum();
        let textures: Vec<wgpu::Texture> = stages
            .into_iter()
            .flat_map(StageHolder::into_textures)
            .collect();
        if !textures.is_empty() {
            self.retire_preview(Held::Stage(textures), bytes);
        }
    }

    /// Retire the stage texture kept between pictures at rest, if one is.
    pub(crate) fn release_kept_stage(&mut self) {
        if let Some(kept) = self.kept_stage.take() {
            let bytes = kept.holder.bytes();
            self.retire_preview(Held::Stage(kept.holder.into_textures()), bytes);
        }
    }

    /// Retire `surface`'s picture at rest, if it holds one: its tile slot and its own parts.
    pub fn release_rest(&mut self, surface: &mut State) {
        let Some(mut slot) = surface.rest.take() else {
            return;
        };
        self.release_gpu(&mut slot.tile);
        self.release_stages(&mut slot);
        if let Some(reducer) = slot.reducer.take() {
            self.retire_reducer(reducer);
        }
        let RestSlot {
            reduce,
            bytes,
            overview,
            ..
        } = *slot;
        if let Some(reduce) = reduce {
            self.retire_preview(Held::Rest(Box::new(reduce.parts)), bytes);
        }
        // An overview in progress goes with it, never half reduced.
        if let Some(overview) = overview {
            self.retire_overview(
                super::overview::OverviewHeld::Parts(Box::new(overview.reduce.parts)),
                overview.bytes,
            );
        }
    }

    /// A picture at rest's slot for `rest`, with its reduction's parts where it has one, charged
    /// before anything is created: the accumulator, the coverage tables, the passes' parameters and
    /// the rest output with its placement.
    fn allocate_rest(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        rest: &GpuRest,
    ) -> Result<RestSlot, GpuFallback> {
        let (reduce, bytes) = match &rest.reduction {
            None => (None, 0),
            Some(reduction) => {
                let charge = |bytes| self.figures.preview.charge(bytes);
                let (reduce, bytes) = self.allocate_reduction(device, queue, reduction, charge)?;
                (Some(reduce), bytes)
            }
        };
        // Staged where every stage texture fits the budget, each charged before it is created;
        // chained otherwise, with what was created let go.
        let mut stages = Vec::new();
        let staged = rest.stages.as_ref().filter(|stages| stages.valid());
        // Why the stage textures are not held: a picture reading a light only they compute
        // ([`super::light::LightInput::Stage`]) is not drawn chained, with no light, but refused.
        let mut unstaged = GpuFallback::PipelineFailed;
        // What the picture before it left of its last sweep's input: where this one reads the same,
        // its last sweep is all it draws; where it reads another, the texture is one of its own.
        let last = staged.and_then(|planned| planned.sweeps.last());
        let reads = last.and_then(|sweep| sweep.input.zip(needed(&sweep.tiles)));
        let mut resumed = None;
        let fits = |kept: &KeptStage, planned: &RestStages| {
            kept.holder.stage() == planned.stage && kept.format == planned.format
        };
        if let Some(planned) = staged
            && let Some(kept) = self.kept_stage.take_if(|kept| fits(kept, planned))
        {
            if let Some((key, window)) = reads
                && kept.key == key
                && contains(kept.covers, window)
            {
                resumed = Some((key, kept.covers));
            }
            stages.push(kept.holder);
        }
        self.release_kept_stage();
        if let Some(planned) = staged
            && resumed.is_none()
        {
            for _ in stages.len()..planned.textures as usize {
                match StageHolder::create(
                    device,
                    planned.stage,
                    planned.format.texture(),
                    |bytes| self.figures.preview.charge(bytes),
                ) {
                    Ok(holder) => stages.push(holder),
                    Err(fallback) => {
                        unstaged = fallback;
                        break;
                    }
                }
            }
        }
        let keeps = match (resumed, staged, last, reads) {
            (Some((key, covers)), ..) => Some((key, covers, 0)),
            (None, Some(planned), Some(last), Some((key, _))) => {
                let written = planned.sweeps.iter().rev().nth(1);
                written
                    .and_then(|sweep| sweep.carries.or_else(|| written_over(&sweep.tiles)))
                    .zip(last.reads)
                    .map(|(covers, at)| (key, covers, at as usize))
            }
            _ => None,
        };
        let (tiles, places, first_output, sweeps) = match staged {
            Some(planned) if resumed.is_some() => {
                let last = planned.sweeps.last().expect("a last sweep");
                let mut tiles = last.tiles.to_vec();
                // The one texture held is the first, whichever the sweep before would have written.
                for light in tiles.iter_mut().flat_map(|tile| tile.lights.iter_mut()) {
                    if let super::light::LightInput::Stage { texture, .. } = &mut light.input {
                        *texture = 0;
                    }
                }
                let place = Place {
                    reads: Some(0),
                    ..Place::default()
                };
                let places = vec![place; tiles.len()];
                (Arc::from(tiles), places, 0, 1)
            }
            Some(planned) if stages.len() == planned.textures as usize => {
                let mut tiles = Vec::new();
                let mut places = Vec::new();
                for sweep in planned.sweeps.iter() {
                    tiles.extend(sweep.tiles.iter().cloned());
                    places.extend((0..sweep.tiles.len()).map(|at| Place {
                        reads: sweep.reads,
                        writes: sweep.writes,
                        carries: sweep.carries.filter(|_| at == 0),
                        light: None,
                    }));
                }
                let first_output =
                    tiles.len() - planned.sweeps.last().map_or(0, |sweep| sweep.tiles.len());
                (
                    Arc::from(tiles),
                    places,
                    first_output,
                    planned.sweeps.len() as u32,
                )
            }
            _ => {
                let stage_bytes = stages.iter().map(StageHolder::bytes).sum();
                let textures: Vec<wgpu::Texture> = stages
                    .drain(..)
                    .flat_map(StageHolder::into_textures)
                    .collect();
                if !textures.is_empty() {
                    self.retire_preview(Held::Stage(textures), stage_bytes);
                }
                if rest.reads_staged_lights() && rest.light_sweeps.is_empty() {
                    if let Some(reduce) = reduce {
                        self.retire_preview(Held::Rest(Box::new(reduce.parts)), bytes);
                    }
                    return Err(unstaged);
                }
                // The light sweeps first, then the chained tiles, which read their lights kept.
                let mut tiles: Vec<GpuPlan> = Vec::new();
                let mut places = Vec::new();
                for (index, sweep) in rest.light_sweeps.iter().enumerate() {
                    let end = tiles.len() + sweep.tiles.len();
                    tiles.extend(sweep.tiles.iter().cloned());
                    places.extend(sweep.tiles.iter().map(|_| Place {
                        light: Some((index, end)),
                        ..Place::default()
                    }));
                }
                if tiles.is_empty() {
                    (Arc::clone(&rest.tiles), Vec::new(), 0, 0)
                } else {
                    let first_output = tiles.len();
                    tiles.extend(rest.tiles.iter().cloned());
                    places.extend(rest.tiles.iter().map(|_| Place::default()));
                    (Arc::from(tiles), places, first_output, 0)
                }
            }
        };
        Ok(RestSlot {
            version: rest.version,
            tiles,
            places,
            stage_format: rest.stages.as_ref().map(|planned| planned.format),
            stages,
            first_output,
            sweeps,
            resumed: resumed.is_some(),
            keeps: keeps.filter(|_| sweeps > 0),
            light_sweeps: Arc::clone(&rest.light_sweeps),
            reducer: None,
            next: 0,
            fallback: None,
            tile: Box::new(State {
                repairs: Some(Vec::new()),
                ..self.new_surface()
            }),
            reduce,
            bytes,
            overview: None,
            overview_yielded: None,
            done: false,
            waiting: false,
            prepare_us: 0,
            counts: RestCounts::Counting,
            evaluation: EvaluationFigures::default(),
            retirement_waits: 0,
            clock: Arc::default(),
        })
    }

    /// A reduction's parts for `reduction`, and what they are charged, charged by `charge` — the
    /// GPU-preview budget, or the overview's ledger within it — before anything is created.
    fn allocate_reduction(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        reduction: &RestReduction,
        charge: impl FnOnce(u64) -> Result<(), GpuFallback>,
    ) -> Result<(Reduce, u64), GpuFallback> {
        let (width, height) = reduction.view;
        let (words, starts) = reduction.tables();
        let sized = ReductionBytes::of(device, reduction, words.len())?;
        let (sums_bytes, table_bytes, params_bytes) = (sized.sums, sized.tables, sized.params);
        let bytes = sized.total();
        charge(bytes)?;
        let sums = Charged {
            buffer: storage_buffer(device, "luxforge.gpu_rest.sums", sums_bytes),
            bytes: sums_bytes,
        };
        let tables = Charged {
            buffer: storage_buffer(device, "luxforge.gpu_rest.tables", table_bytes),
            bytes: table_bytes,
        };
        queue.write_buffer(&tables.buffer, 0, &le_bytes(&words));
        let params = Charged {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("luxforge.gpu_rest.params"),
                size: params_bytes,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            bytes: params_bytes,
        };
        // Written through its storage view as the codes the quantization computes, sampled through
        // an sRGB-typed view, as the photograph's textures are, and copied out by a headless read.
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("luxforge.gpu_rest.output"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[SAMPLED_FORMAT],
        });
        let storage = texture.create_view(&wgpu::TextureViewDescriptor::default());
        // Sampled only: an sRGB view cannot be a storage one.
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("luxforge.gpu_rest.uniform"),
            size: UNIFORM_SIZE as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Drawn as a photograph tile is drawn: the same layout, uniform and linear sampler.
        let output = Output {
            tiles: vec![crate::OutputTile { texture, uniform }],
            width,
            height,
            capacity: (width, height),
            version: 0,
            region_key: None,
        };
        Ok((
            Reduce {
                view: reduction.view,
                across: reduction.across.clone(),
                down: reduction.down.clone(),
                starts,
                parts: RestParts {
                    sums,
                    tables,
                    params,
                    output,
                },
                storage,
            },
            bytes,
        ))
    }

    /// Count the frame `surface`'s gesture's plan, `plan`, just drew — the frame on screen in
    /// motion, the displayed-size proxy at Fit and below 100% or the visible region at 100% and
    /// above — once for each tick, and read the counts back, tagged with the tick's boundary and
    /// revision: when the slot evaluated the plan this frame, its output carries no clipping marks
    /// and the surface's last tick's counts are not still on their way.
    pub fn count_tick(
        &mut self,
        surface: &mut State,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: Option<crate::CountedFrame<'_>>,
    ) {
        let Some(crate::CountedFrame {
            plan,
            boundary,
            tag,
        }) = frame
        else {
            return;
        };
        let key = (boundary, tag);
        if surface.tick_counted == Some(key)
            || matches!(plan.steps.last(), Some(super::GpuStep::Clipping(_)))
            || surface
                .tick_counts
                .as_ref()
                .is_some_and(|tick| tick.counts.pending())
        {
            return;
        }
        let Some(output) = surface.gpu.as_ref().map(super::GpuSlot::output) else {
            return;
        };
        let [tile] = output.tiles.as_slice() else {
            return;
        };
        let (width, height) = plan.region.map_or((output.width, output.height), |region| {
            let [x0, y0, x1, y1] = region.rect;
            (x1 - x0, y1 - y0)
        });
        let texture = tile.texture.clone();
        surface.tick_counted = Some(key);
        let counted = |counts| TickCounted {
            boundary,
            revision: tag,
            size: (width, height),
            counts,
        };
        let histogram = match reduction(self, device, &mut surface.tick_histogram) {
            Ok(histogram) => histogram,
            Err(error) => {
                surface.tick_counts = Some(counted(RestCounts::Failed(error)));
                return;
            }
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("luxforge.gpu_preview.tick_counts"),
        });
        histogram.clear(&mut encoder);
        let counts = match histogram.reduce(
            &mut encoder,
            &texture,
            HistogramRect {
                x: 0,
                y: 0,
                width,
                height,
            },
        ) {
            Ok(()) => RestCounts::Reading(histogram.read_back(queue, encoder)),
            Err(error) => {
                queue.submit([encoder.finish()]);
                RestCounts::Failed(error)
            }
        };
        surface.tick_counts = Some(counted(counts));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage(first: Vec<u32>, counts: &[u32]) -> AxisCoverage {
        let mut offsets = vec![0];
        for count in counts {
            offsets.push(offsets.last().unwrap() + count);
        }
        let weights = counts
            .iter()
            .flat_map(|count| std::iter::repeat_n(1.0 / *count as f32, *count as usize))
            .collect();
        AxisCoverage {
            first,
            offsets,
            weights,
        }
    }

    /// How many tiles of `plan` one frame draws.
    fn drawn_in_a_frame(plan: &GpuPlan) -> usize {
        let mut work = 0;
        (0..REST_TILES_PER_FRAME)
            .take_while(|_| {
                let joins = joins(work, tile_work(plan));
                work += tile_work(plan);
                joins
            })
            .count()
    }

    /// A frame draws three 2048 px tiles of one colour operation, two of six, no more of small
    /// ones than the count allows, and a spatial operation's 2048 px tile alone, as it does any
    /// tile whose own work is past a frame's.
    #[test]
    fn a_frame_draws_the_tiles_its_work_holds() {
        let (large, small) = (2048u32, 256u32);
        let codes = Arc::new(vec![0; (large * large * 4) as usize]);
        let source = crate::GpuSource::codes(1, codes, large, large).expect("a source");
        let of = |side: u32, steps: Vec<GpuStep>| GpuPlan {
            boundary: crate::GpuBoundary::derived(
                &source,
                crate::Derivation::Cut { origin: (0, 0) },
                side,
                side,
                1,
            )
            .expect("a boundary"),
            texels: crate::TexelMap {
                origin: [0.0, 0.0],
                step: [1.0, 1.0],
            },
            steps,
            region: None,
            lights: Vec::new(),
            lean: false,
        };
        let colour = GpuStep::colour(crate::GpuProgram::new("lf_resttest", ""));
        let spatial = || {
            GpuStep::Spatial(Box::new(crate::GpuSpatial {
                program: crate::GpuProgram::new("lf_resttest", ""),
                planes: Vec::new(),
                passes: Vec::new(),
                applies: Vec::new(),
                clamps: false,
                mask: None,
                halos: Vec::new(),
                contained: false,
                resident: Vec::new(),
                resident_key: 0,
                reads: None,
            }))
        };
        assert_eq!(drawn_in_a_frame(&of(large, vec![colour.clone()])), 3);
        assert_eq!(drawn_in_a_frame(&of(large, vec![colour.clone(); 6])), 2);
        assert_eq!(drawn_in_a_frame(&of(large, vec![colour.clone(); 13])), 1);
        assert_eq!(
            drawn_in_a_frame(&of(small, vec![colour.clone()])),
            REST_TILES_PER_FRAME
        );
        assert_eq!(drawn_in_a_frame(&of(large, vec![spatial()])), 1);
        let chain = vec![spatial(), spatial(), spatial(), colour];
        assert_eq!(drawn_in_a_frame(&of(large, chain)), 1);
    }

    /// The view pixels a tile reaches are those whose coverage meets its output pixels: a halved
    /// axis of eight output pixels, two to a view pixel, and tiles of three.
    #[test]
    fn a_tile_reaches_the_view_pixels_its_coverage_meets() {
        let halved = coverage(vec![0, 2, 4, 6], &[2, 2, 2, 2]);
        assert_eq!(reach(&halved, 0, 3), (0, 2));
        assert_eq!(reach(&halved, 3, 6), (1, 3));
        assert_eq!(reach(&halved, 6, 8), (3, 4));
        assert_eq!(reach(&halved, 8, 9), (0, 0));
    }
}
