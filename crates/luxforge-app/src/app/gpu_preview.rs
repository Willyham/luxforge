//! A gesture drawn on the GPU (`docs/design/gpu-preview.md`, "The GPU source" and "A tick"): the
//! desktop's half, between the owner's plan and the photo surface's GPU stage.
//!
//! - **The plan rides the tick's own answer.** Each `draft.set` is answered with its preview job,
//!   synchronously on this thread ([`super::tasks::draft_set_now`]), and the catalog owner plans
//!   the draft's GPU preview with that job (its `gpu` field): the plan in `O(layers)`, or its
//!   reason, and the boundary it starts from. It is preview state in the desktop's typed owner
//!   reply, never an API result, and a tick adds no hop for it (performance rule 12). A set that
//!   reads a pixel, a colour-limited stroke's first, answers a hop later instead, with its plan
//!   ([`super::tasks::draft_set_task`]): this thread never waits on a pixel read.
//! - **The source and its boundaries.** Every plan starts from the source. The desktop hands the
//!   photo surface the prepared source of the photograph on screen once ([`GpuSource`]), from the
//!   pixels the preview jobs already share, and lets its pixels go once the surface holds them; the
//!   surface uploads it a frame's rows at a time and holds it for every surface. A plan's boundary
//!   is derived from it on the GPU the moment the plan names one ([`GpuBoundary::derived`]): the
//!   source reduced to the plan's proxy at Fit and below 100%, a window of it cut at full scale at
//!   100% and above. No preview job carries a boundary, and none is rendered on the CPU. A lens
//!   warp's coordinate grid is the one part computed on the CPU, once per key, on the runtime's
//!   blocking pool; until it arrives the tick names `boundary-pending`.
//! - **A tick on the GPU.** With the boundary held and the plan converted, the surface draws the
//!   plan in the frame after the update that handled the input. Once the surface reports that it
//!   evaluated this boundary's plan with no fallback — its pipeline is ready and its slot holds the
//!   boundary — a tick makes no preview job and no upload: the converted plan's words are all it
//!   changes. A tick the GPU does not draw holds its frame for a reason that passes within a tick
//!   or an upload, and otherwise has the reference renderer draw one whole frame of the drafted
//!   stack, the newest tick's next (`Editor::cpu_tick`), so a gesture never waits on the GPU.
//! - **Settlement.** The release commits, and the GPU draws the committed stack at rest from its
//!   job's plans, dissolving in from the drag's last GPU frame; where the GPU cannot plan the
//!   committed stack, the reference's frame of it dissolves in instead (`super::gpu_settle`).
//! - **Lifetime.** A drag's boundary is held while its draft is open and, once the draft ends —
//!   commit or cancel — and the frame that replaces the drafted one is drawn, kept as the resident
//!   boundary, with the stack's own plan drawn at rest, so the screen never falls back to an older
//!   drafted frame and the next gesture over the stack starts from it. A tick whose plan names
//!   another key releases it; so does another photograph.
//! - **The resident boundary.** A committed stack's preview job carries the stack's own plan and
//!   the boundary every gesture over it starts from (its `gpu_rest` field's view plan): at the
//!   job's bounds, at Fit and below 100%, and for a view at 100% or more over its region. The
//!   boundary is derived from the source as the job is planned and held as the resident one, the
//!   stack's plan drawn at rest, so a gesture's first tick draws on the GPU.
//! - **Incremental ticks.** Every plan handed to the surface carries a serial and what changed
//!   since a plan of the last 16 handed that the surface evaluated (`Stamps::hand`, from the core's
//!   `GpuPlan::changes_since`): a painted tick's rectangle, so the surface evaluates each link of
//!   the chain only where that change reaches.
//! - **Warming.** A committed stack's preview job carries the plans its gestures are likely to draw
//!   (its `gpu_warm` field), and the surface compiles their sequences before a drag begins.
//! - **Below 100%.** A percentage view below 100% draws the displayed-size proxy of the whole
//!   stage, as Fit draws the display-bounded one, so a tick asks for Fit's plan at the job's bounds
//!   ([`GpuAsk::Fit`]), which there are the stage's displayed size: the boundary, the resident
//!   boundary and the warm list are that size's, held, keyed and bounded as Fit's, and a pan, which
//!   leaves the whole frame as it is, keeps them. The surface draws the plan's whole frame in place
//!   of the reference's frame, through its placement, snapping and filter.
//! - **At 100% and above.** A tick asks for the plan over the visible region of the output stage
//!   at full scale ([`GpuAsk::Region`]), or over the region its drag already asked for while that
//!   still holds the view, so a pan inside it keeps the boundary. The boundary is that region's
//!   window, and the surface draws the plan's frame alone at the region's place in the
//!   photograph. While the frame holds the view it answers it, and nothing is rendered on the CPU.
//!   A pan past it plans the view again as the drag's next tick ([`Editor::drag_view_planned`]),
//!   the frame on screen held until the new region's boundary is. A region whose slot — everything
//!   the surface charges it but its links' words and blocks buffers ([`region_charge`]) — would
//!   pass the GPU-preview budget is drawn as the softer frame from the GPU's reduced stage, and
//!   held or drawn by the reference past that, naming the budget. The mask overlay's region
//!   coverage is laid over the GPU region frame.
use super::{Editor, gpu_plan};
use crate::state::status::CpuReason;
use luxforge_core::{
    BoundaryKey, CoordinateGrid, Draft, DraftId, GpuAnswer, GpuPreview, LinearImage, PreviewSource,
    ProxyCoverage, ProxyIdentity, Region, SourceBoundary,
};
use luxforge_gpu::{
    AxisCoverage, Derivation, DrawingPath, GpuBoundary, GpuSource, GpuStep, GpuWarm, Reduction,
};
use luxforge_ui::{photo_surface as surface, photo_surface::SurfaceDiagnostics};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// The core's plan, beside the surface's plain data of the same name.
type CorePlan = luxforge_core::GpuPlan;
/// The surface's fallback, beside the core's reason of the same name.
type SurfaceFallback = luxforge_gpu::GpuFallback;

/// What the surface reports of its last frame that decides a tick's path: the boundary of the
/// plan it last evaluated, drawn or held, and why it fell back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SurfaceReport {
    pub(crate) ready_boundary: Option<u64>,
    pub(crate) fallback: Option<SurfaceFallback>,
    /// The boundary and draft revision whose GPU output the last frame drew.
    pub(crate) drawn: Option<(u64, u64)>,
    /// The serial of the plan whose values the surface's slot holds ([`luxforge_gpu::GpuChange`]).
    pub(crate) evaluated: Option<u64>,
    /// The newest pass the GPU finished for it, and what it took on its own, in microseconds.
    pub(crate) pass: Option<(u64, u64)>,
}

impl SurfaceReport {
    fn of(diagnostics: &SurfaceDiagnostics) -> Self {
        Self {
            ready_boundary: diagnostics.gpu_ready_boundary,
            fallback: diagnostics.gpu_fallback,
            drawn: (diagnostics.drawn_path == Some(DrawingPath::Gpu))
                .then(|| {
                    diagnostics
                        .drawn_gpu_boundary
                        .zip(diagnostics.drawn_gpu_tag)
                })
                .flatten(),
            evaluated: diagnostics.gpu_evaluated_serial,
            pass: diagnostics.gpu_preview_pass,
        }
    }
}

/// A boundary held for the open draft or between drafts: its key, the boundary as the surface
/// derives it from the source it holds, and where it lies in the plan's boundary stage.
struct Held {
    key: BoundaryKey,
    boundary: GpuBoundary,
    origin: (u32, u32),
    /// A warp tail's coordinate grid, computed off the interface thread and converted to its
    /// tail's words once, as it is held, for every tick drawn from it to share; `None` for an
    /// affine tail, or a warp whose grid could not be built, which then keeps the CPU path.
    grid: Option<gpu_plan::WarpGrid>,
    /// What that grid is a function of.
    grid_key: Option<GridKey>,
}

impl Held {
    /// Whether a plan asking for `request` draws from this boundary: its key, and the grid of its
    /// lens warp, which a committed lens change over the same key makes another.
    fn serves(&self, request: &SourceBoundary) -> bool {
        self.key == request.key && self.grid_key == GridKey::of(request)
    }
}

/// The prepared source of the photograph on screen as the photo surface holds it on the GPU
/// (`docs/design/gpu-preview.md`, "The GPU source"), and what the desktop knows of it.
#[derive(Clone)]
struct HeldSource {
    identity: ProxyIdentity,
    /// The content stage it fills, which a cut addresses and a reduction covers.
    stage: (u32, u32),
    /// As the surfaces are handed it: with its pixels until the surface reports it holds them all,
    /// then without, so the desktop keeps no reference to them.
    gpu: GpuSource,
    /// The photograph it was held for: another lets it go.
    asset: Option<luxforge_core::AssetId>,
    /// Why the surface could not hold it, which every boundary of it names until a job hands its
    /// pixels again.
    refused: Option<&'static str>,
    /// A paged derived source's level 0, whose windows a region's boundaries are cut from
    /// ([`super::gpu_paged`]); the source held is then its resident level.
    paged: Option<luxforge_core::PagedPreview>,
}

/// What identifies the source the surface holds for `source`: its own identity, or a paged
/// source's resident level's, which it holds in its place.
pub(crate) fn held_identity(source: &PreviewSource) -> ProxyIdentity {
    source
        .paged()
        .and_then(luxforge_core::PagedPreview::level_identity)
        .unwrap_or_else(|| source.identity())
}

/// Conversion belongs to each resource's identity; ready data and a refusal cannot coexist.
enum Conversion<T> {
    Pending,
    Ready(T),
    Refused(&'static str),
}

impl<T> Conversion<T> {
    fn pending(&self) -> bool {
        matches!(self, Self::Pending)
    }
    fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            _ => None,
        }
    }
    fn refusal(&self) -> Option<&'static str> {
        match self {
            Self::Refused(reason) => Some(reason),
            _ => None,
        }
    }
}

/// A crop draft's input-stage tiles, their version and conversion readiness.
struct StageRest {
    tiles: Box<luxforge_core::RestTiles>,
    version: u64,
    conversion: Conversion<luxforge_gpu::GpuRest>,
}

/// Where a crop draft's input stage on the GPU has got to ([`Editor::gpu_stage_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StageState {
    /// No stage is drawn on the GPU.
    None,
    /// Its tiles are being converted or drawn.
    Pending,
    /// The surface drew its last tile: the stage under the frame is the GPU's.
    Drawn(u64),
    /// The GPU cannot draw it, for this reason: the reference renders the stage.
    Refused(&'static str),
}

struct RestVersions {
    picture: u64,
    counts: u64,
}

/// Converted together: the picture and its counts-only variant share tiles, source and stages.
struct RestVariants {
    picture: luxforge_gpu::GpuRest,
    counts: luxforge_gpu::GpuRest,
}

impl RestVariants {
    fn new(picture: luxforge_gpu::GpuRest, versions: &RestVersions) -> Self {
        let counts = match picture.reduction {
            Some(_) => luxforge_gpu::GpuRest {
                version: versions.counts,
                tiles: Arc::clone(&picture.tiles),
                stages: picture.stages.clone(),
                light_sweeps: Arc::clone(&picture.light_sweeps),
                reduction: None,
                overview: picture.overview.clone(),
            },
            None => picture.clone(),
        };
        Self { picture, counts }
    }
}

/// A settled stack's tiles and their picture/counts variants, converted together.
struct HeldRest {
    tiles: Box<luxforge_core::RestTiles>,
    versions: RestVersions,
    conversion: Conversion<RestVariants>,
    /// This content's counts are wanted, independently from whether its picture is handed.
    wanted: bool,
    /// The minimap overview version its tiles are swept with as well, if they carry one
    /// ([`super::overview`]).
    overview: Option<u64>,
    /// The content serial whose job handed the tiles, which the overview keys them by.
    content: Option<u64>,
    /// Drawn again under new versions once already, the surface having stopped it for a source it
    /// had let go ([`Editor::gpu_rest_again`]).
    again: bool,
}

/// One settled resource's handoff. Crop, retained Compare content and warming remain independent.
enum RestPresentation<'a> {
    Picture(&'a luxforge_gpu::GpuRest),
    /// Below 100%, through a gesture's frames: the picture at rest, drawn whole already, standing
    /// in for the photograph's frame, an earlier stack's, wherever no plan's output is drawn
    /// ([`Editor::gpu_rest_under`]).
    StandIn(&'a luxforge_gpu::GpuRest),
    Counts(&'a luxforge_gpu::GpuRest),
    /// At 100% and above: the tiles reduced, the backdrop the percentage view's region is drawn
    /// over where it does not cover the view, and counted as they are drawn.
    Backdrop(&'a luxforge_gpu::GpuRest),
}

/// Whether `held` draws the same tiles as `new`, whatever either is reduced to and the share it was
/// planned within: the same stack's picture at rest at another view. `O(tiles × steps)`, no
/// allocation.
fn same_tiles(held: &luxforge_core::RestTiles, new: &luxforge_core::RestTiles) -> bool {
    let luxforge_core::RestTiles {
        plan,
        tiles,
        share: _,
        staging,
        light_sweeps,
        output,
        reduction: _,
        overview: _,
        source,
        format,
    } = new;
    held.plan == *plan
        && held.tiles == *tiles
        && held.staging == *staging
        && held.light_sweeps == *light_sweeps
        && held.output == *output
        && held.source == *source
        && held.format == *format
}

/// `tiles` as the surfaces draw them under `version`: each tile's plan over its window cut from the
/// source the surface holds, with no clipping marks, through its part of a lens warp's grid of the
/// whole output stage ([`GridKey::stage`]). `Ok(None)` while that grid is computed; the reason when
/// the source is another or a tile's plan is one the surface cannot run. `O(tiles × steps)`, no
/// pixel.
fn rest_of(
    source: Option<&HeldSource>,
    versions: &mut u64,
    grids: &mut Grids,
    tiles: &luxforge_core::RestTiles,
    version: u64,
    overview: Option<u64>,
) -> Result<Option<luxforge_gpu::GpuRest>, &'static str> {
    let source = source
        .filter(|source| source.identity == tiles.source)
        .ok_or("source-missing")?;
    if let Some(reason) = source.refused {
        return Err(reason);
    }
    let stage = match tiles.warp() {
        None => None,
        Some(warp) => match grids.of(GridKey::stage(warp)) {
            Err(()) => return Ok(None),
            Ok(None) => return Err("warp-grid"),
            Ok(Some(grid)) => Some(grid),
        },
    };
    rest_over(
        &source.gpu,
        stage.as_deref(),
        tiles,
        versions,
        version,
        overview,
    )
    .map(Some)
}

/// `tiles` over the source `gpu` as the surfaces draw them under `version`, through `stage`, the
/// whole output stage's grid of their lens warp when they draw through one: each tile's plan over
/// its window cut from the source under a version of its own from `versions`, with no clipping
/// marks; and the minimap overview the tiles carry as `overview`'s version. The reason when a
/// tile's plan is one the surface cannot run. `O(tiles × steps)`, no pixel.
fn rest_over(
    gpu: &GpuSource,
    stage: Option<&CoordinateGrid>,
    tiles: &luxforge_core::RestTiles,
    versions: &mut u64,
    version: u64,
    overview: Option<u64>,
) -> Result<luxforge_gpu::GpuRest, &'static str> {
    let mut plans = Vec::with_capacity(tiles.tiles.len());
    for tile in &tiles.tiles {
        let window = tile.window;
        *versions += 1;
        let boundary = GpuBoundary::derived(
            gpu,
            Derivation::Cut {
                origin: (window.x0, window.y0),
            },
            window.width,
            window.height,
            *versions,
        )
        .ok_or("boundary-size")?;
        let grid = match stage {
            None => None,
            Some(stage) => Some(gpu_plan::WarpGrid::new(
                &stage.part(tile.rect).ok_or("warp-grid")?,
            )),
        };
        plans.push(
            gpu_plan::surface_plan_over(
                &tiles.plan,
                boundary,
                (window.x0, window.y0),
                grid.as_ref(),
                Some(tile.rect),
            )
            .map_err(|unrunnable| unrunnable.code())?,
        );
    }
    // The same picture in staged sweeps, where the core planned it so: the first sweep's
    // boundaries cut from the source, a later sweep's copied out of the stage the one before it
    // wrote, the last's drawn through its part of the lens warp's grid as a chained tile is.
    let stages = match &tiles.staging {
        luxforge_core::GpuStaging::Chained(_) => None,
        luxforge_core::GpuStaging::Staged(planned) => {
            let format = planned.format;
            let mut sweeps = Vec::with_capacity(planned.sweeps.len());
            for sweep in &planned.sweeps {
                let mut plans = Vec::with_capacity(sweep.tiles.len());
                for tile in &sweep.tiles {
                    let window = tile.window;
                    *versions += 1;
                    let boundary = match sweep.reads {
                        None => GpuBoundary::derived(
                            gpu,
                            Derivation::Cut {
                                origin: (window.x0, window.y0),
                            },
                            window.width,
                            window.height,
                            *versions,
                        ),
                        Some(_) => {
                            GpuBoundary::staged(window.width, window.height, *versions, format)
                        }
                    }
                    .ok_or("boundary-size")?;
                    let grid = match (stage, sweep.last) {
                        (Some(stage), true) => Some(gpu_plan::WarpGrid::new(
                            &stage.part(tile.rect).ok_or("warp-grid")?,
                        )),
                        _ => None,
                    };
                    plans.push(
                        gpu_plan::sweep_plan_over(
                            &tiles.plan,
                            sweep,
                            boundary,
                            (window.x0, window.y0),
                            grid.as_ref(),
                            tile.rect,
                        )
                        .map_err(|unrunnable| unrunnable.code())?,
                    );
                }
                sweeps.push(luxforge_gpu::RestSweep {
                    tiles: plans.into(),
                    reads: sweep.reads,
                    input: sweep.input.as_ref().map(|input| {
                        use std::hash::{Hash, Hasher};
                        let mut hasher = std::hash::DefaultHasher::new();
                        (gpu.version(), input).hash(&mut hasher);
                        hasher.finish()
                    }),
                    writes: sweep.writes,
                    carries: sweep
                        .carries
                        .map(|held| [held.x0, held.y0, held.x1(), held.y1()]),
                });
            }
            Some(luxforge_gpu::RestStages {
                stage: (planned.stage.width, planned.stage.height),
                format,
                textures: planned.textures,
                sweeps: sweeps.into(),
            })
        }
    };
    // Drawn chained with a light behind a spatial layer, the light sweeps that compute it first,
    // each tile cut from the source.
    let mut light_sweeps = Vec::with_capacity(tiles.light_sweeps.len());
    for planned in &tiles.light_sweeps {
        let sweep = gpu_plan::light_sweep_as_sweep(&tiles.plan, planned);
        let mut plans = Vec::with_capacity(planned.tiles.len());
        for tile in &planned.tiles {
            let window = tile.window;
            *versions += 1;
            let boundary = GpuBoundary::derived(
                gpu,
                Derivation::Cut {
                    origin: (window.x0, window.y0),
                },
                window.width,
                window.height,
                *versions,
            )
            .ok_or("boundary-size")?;
            plans.push(
                gpu_plan::sweep_plan_over(
                    &tiles.plan,
                    &sweep,
                    boundary,
                    (window.x0, window.y0),
                    None,
                    tile.rect,
                )
                .map_err(|unrunnable| unrunnable.code())?,
            );
        }
        light_sweeps.push(luxforge_gpu::RestLightSweep {
            light: gpu_plan::light_sweep_light(&tiles.plan, planned)
                .map_err(|unrunnable| unrunnable.code())?,
            side: planned.side,
            format: tiles.format,
            tiles: plans.into(),
        });
    }
    Ok(luxforge_gpu::GpuRest {
        version,
        tiles: plans.into(),
        light_sweeps: light_sweeps.into(),
        stages,
        reduction: tiles
            .reduction
            .as_ref()
            .map(|reduction| luxforge_gpu::RestReduction {
                view: reduction.view,
                across: axis(reduction.across.clone()),
                down: axis(reduction.down.clone()),
            }),
        overview: tiles
            .overview
            .as_ref()
            .zip(overview)
            .map(|(reduction, version)| luxforge_gpu::RestOverview {
                version,
                reduction: luxforge_gpu::RestReduction {
                    view: reduction.view,
                    across: axis(reduction.across.clone()),
                    down: axis(reduction.down.clone()),
                },
            }),
    })
}

/// For the release gate's harness: `tiles` over the source `gpu` as the surfaces draw them, the
/// whole output stage's grid of a lens warp computed here rather than off the interface thread.
#[cfg(test)]
pub(crate) fn rest_now(
    gpu: &GpuSource,
    tiles: &luxforge_core::RestTiles,
    version: u64,
) -> Result<luxforge_gpu::GpuRest, String> {
    let stage = tiles
        .warp()
        .map(|warp| grid_of(&GridKey::stage(warp)))
        .transpose()?;
    let mut versions = version;
    // An overview the tiles carry is swept under the rest's own version.
    let overview = tiles.overview.as_ref().map(|_| version);
    rest_over(
        gpu,
        stage.as_deref(),
        tiles,
        &mut versions,
        version,
        overview,
    )
    .map_err(str::to_owned)
}

/// A boundary derived for the release gate's harness, where its texels lie in the plan's boundary
/// stage, and its lens warp's grid.
#[cfg(test)]
pub(crate) type DerivedNow = (GpuBoundary, (u32, u32), Option<gpu_plan::WarpGrid>);

/// For the release gate's harness: the boundary `request` names derived from the source `gpu`, as
/// a drag or the stack at rest holds it, under `version`, with where its texels lie in the plan's
/// boundary stage and a lens warp's grid, computed here rather than off the interface thread; or
/// the budget it would pass, as the editor refuses it ([`over_budget`]), naming `budget-exceeded`.
#[cfg(test)]
pub(crate) fn derived_now(
    gpu: &GpuSource,
    plan: &CorePlan,
    request: &SourceBoundary,
    version: u64,
) -> Result<DerivedNow, String> {
    let budget = luxforge_gpu::GPU_PREVIEW_BUDGET;
    if let Some((requested, bound)) = over_budget(plan, request, budget, false) {
        return Err(format!(
            "budget-exceeded: {requested} B past the {bound} B the editor holds a boundary and its \
             slot to"
        ));
    }
    derived_past_budget(gpu, request, version)
}

/// [`derived_now`] held to no budget: a still picture's, whose slot may be lean.
#[cfg(test)]
pub(crate) fn derived_past_budget(
    gpu: &GpuSource,
    request: &SourceBoundary,
    version: u64,
) -> Result<DerivedNow, String> {
    let grid = GridKey::of(request)
        .map(|key| grid_of(&key))
        .transpose()?
        .map(|grid| gpu_plan::WarpGrid::new(&grid));
    let Derived {
        derivation,
        size,
        origin,
    } = derivation_of(request, gpu.stage())?;
    let boundary =
        GpuBoundary::derived(gpu, derivation, size.0, size.1, version).ok_or("boundary-size")?;
    Ok((boundary, origin, grid))
}

/// A RAW development's planes as the GPU source uploads them, borrowed through a clone of the image,
/// which shares its planes and keeps the source worker's memory gate counting them while it lives.
struct DevelopedPlanes(LinearImage);

impl AsRef<[f32]> for DevelopedPlanes {
    fn as_ref(&self) -> &[f32] {
        self.0.shared_planes().0
    }
}

/// `source` as the photo surface holds it on the GPU, under `version`: a JPEG's upright codes, a
/// RAW development's planes through its view, or a paged derived source's resident level, once
/// read, each shared with the preview job, never copied. A window of a paged source's level 0 is
/// held beside it ([`GpuPreview::window`]).
pub(crate) fn gpu_source_of(version: u64, source: &PreviewSource) -> Option<GpuSource> {
    match source {
        PreviewSource::Paged(paged) => {
            let level = paged.level()?;
            let (_, base, crop, orientation) = level.shared_planes();
            GpuSource::planes(
                version,
                Arc::new(DevelopedPlanes(level.clone())),
                base,
                crop,
                orientation,
            )
        }
        PreviewSource::Jpeg(image) => {
            GpuSource::codes(version, Arc::clone(&image.rgba), image.width, image.height)
        }
        PreviewSource::Raw { image, .. } => {
            let (_, base, crop, orientation) = image.shared_planes();
            GpuSource::planes(
                version,
                Arc::new(DevelopedPlanes(image.clone())),
                base,
                crop,
                orientation,
            )
        }
    }
}

/// The surface's coverage of one axis of a proxy's area average, from the core's, each weight
/// narrowed to `f32` once.
pub(crate) fn axis(coverage: ProxyCoverage) -> AxisCoverage {
    AxisCoverage {
        first: coverage.first,
        offsets: coverage.offsets,
        weights: coverage
            .weights
            .iter()
            .map(|weight| *weight as f32)
            .collect(),
    }
}

/// How a boundary is derived from the source, its size, and its origin in the plan's boundary
/// stage.
struct Derived {
    derivation: Derivation,
    size: (u32, u32),
    origin: (u32, u32),
}

/// How the boundary `request` names is derived from a source filling `stage`: the source reduced
/// to the key's proxy plan with the CPU proxy build's own coverage, the window of the proxy stage
/// the plan holds, at Fit and below 100%; a window of the source cut at full scale at the exact
/// stage, at Fit or over a region at 100% or more. `O(source + proxy)` for a reduction's coverage,
/// no pixel.
fn derivation_of(request: &SourceBoundary, stage: (u32, u32)) -> Result<Derived, String> {
    match request.key.plan() {
        Some(plan) => {
            let [across, down] = plan.coverage(stage).map_err(|error| error.detail)?;
            let [x, y, width, height] = plan.held();
            Ok(Derived {
                derivation: Derivation::Reduce(Arc::new(Reduction {
                    origin: (x, y),
                    across: axis(across),
                    down: axis(down),
                })),
                size: (width, height),
                origin: (x, y),
            })
        }
        None => {
            let window = request.window.unwrap_or(Region {
                x0: 0,
                y0: 0,
                width: stage.0,
                height: stage.1,
            });
            Ok(Derived {
                derivation: Derivation::Cut {
                    origin: (window.x0, window.y0),
                },
                size: (window.width, window.height),
                origin: (window.x0, window.y0),
            })
        }
    }
}

/// The boundary `request` names, derived on the GPU from the source the surface holds
/// ([`GpuBoundary::derived`]) under a new version, with where it lies in the plan's boundary stage
/// and a lens warp's grid. Refused with the tick's reason: `source-missing` when the desktop holds
/// no source of the request's, `boundary-pending` while a lens warp's grid is computed — asked for
/// here the first time its key is — and `boundary-size` for a derivation the source does not fit.
/// `O(source + proxy)` for a reduction's coverage; no pixel is read.
fn derive_held(
    source: Option<&HeldSource>,
    windows: &mut super::gpu_paged::PagedWindows,
    versions: &mut u64,
    grids: &mut Grids,
    request: &SourceBoundary,
) -> Result<Held, &'static str> {
    let source = source.ok_or("source-missing")?;
    // A region of a paged source's level 0: cut from the window of it held beside the resident
    // level, asked for here when none holds the region (`boundary-pending` until it is read).
    if let Some(paged) = source
        .paged
        .as_ref()
        .filter(|paged| paged.identity() == *request.key.source())
    {
        let (width, height) = paged.dimensions();
        let wanted = request.window.unwrap_or(Region {
            x0: 0,
            y0: 0,
            width,
            height,
        });
        let Some(window) = windows.covering(request.key.source(), wanted) else {
            windows.want(paged, wanted);
            return Err("boundary-pending");
        };
        let grid = match GridKey::of(request) {
            None => None,
            Some(key) => grids
                .of(key)
                .map_err(|()| "boundary-pending")?
                .map(|grid| gpu_plan::WarpGrid::new(&grid)),
        };
        let Derived {
            derivation,
            size,
            origin,
        } = derivation_of(request, window.stage).map_err(|_| "boundary-size")?;
        *versions += 1;
        let boundary = GpuBoundary::derived(&window.gpu, derivation, size.0, size.1, *versions)
            .ok_or("boundary-size")?;
        return Ok(Held {
            key: request.key.clone(),
            boundary,
            origin,
            grid,
            grid_key: GridKey::of(request),
        });
    }
    if source.identity != *request.key.source() {
        return Err("source-missing");
    }
    if let Some(reason) = source.refused {
        return Err(reason);
    }
    // A warp whose grid could not be built is held with none, and its conversion names
    // `warp-grid`, as before.
    let grid = match GridKey::of(request) {
        None => None,
        Some(key) => grids
            .of(key)
            .map_err(|()| "boundary-pending")?
            .map(|grid| gpu_plan::WarpGrid::new(&grid)),
    };
    let Derived {
        derivation,
        size,
        origin,
    } = derivation_of(request, source.stage).map_err(|_| "boundary-size")?;
    *versions += 1;
    let boundary = GpuBoundary::derived(&source.gpu, derivation, size.0, size.1, *versions)
        .ok_or("boundary-size")?;
    Ok(Held {
        key: request.key.clone(),
        boundary,
        origin,
        grid,
        grid_key: GridKey::of(request),
    })
}

/// How a boundary is derived, as evidence names it: `reduce` to a proxy, a `cut` of the source at
/// full scale, or `texels` handed whole.
fn derivation_name(boundary: &GpuBoundary) -> &'static str {
    match boundary.derivation() {
        Some((_, Derivation::Reduce(_))) => "reduce",
        Some((_, Derivation::Cut { .. })) => "cut",
        None => "texels",
    }
}

/// Each light `plan` reads, as evidence names it: its layer, and `source` for a light the slot
/// computes from the source through the prefix's colour, or `stand-in` for one behind a spatial
/// layer, which the slot computes with that layer left out.
fn light_evidence(plan: &CorePlan) -> Value {
    plan.lights
        .iter()
        .map(|light| {
            json!({"layer": light.layer,
                "computed": if light.over_source() { "source" } else { "stand-in" }})
        })
        .collect()
}

/// What one evaluation of a surface's slot did, as evidence records it: a tick's frame
/// (`surface_frame_drawn`, the state's `gpu_evaluation`) or a picture at rest's tiles summed.
pub(crate) fn evaluation_record(figures: &luxforge_gpu::EvaluationFigures) -> Value {
    json!({"refits": figures.refits, "rebinds": figures.rebinds,
        "links_run": figures.links_run, "spatial_passes": figures.spatial_passes,
        "lights_encoded": figures.lights_encoded, "lights_restored": figures.lights_restored,
        "window_texels": figures.window_texels, "link_texels": figures.link_texels,
        "incremental": figures.incremental, "whole": figures.whole,
        "reached_texels": figures.reached_texels, "refilled": figures.refilled,
        "spatial_texels": figures.spatial_texels})
}

/// What a picture at rest's tiles did, as evidence records it beside its timing: their
/// evaluations summed, whether it drew its last sweep alone from what the picture before left, the
/// frames a tile waited for a retirement, and each tile's GPU span from its preparation to when the interface learned the GPU had finished it, an upper bound reported
/// as the queue completes each tile.
pub(crate) fn rest_attribution(figures: &luxforge_gpu::RestFigures) -> Value {
    json!({"evaluation": evaluation_record(&figures.evaluation),
        "resumed": figures.resumed,
        "retirement_waits": figures.retirement_waits,
        "gpu_tiles_reported": figures.gpu_tiles,
        "gpu_span_ms": figures.gpu_us as f64 / 1000.0,
        "gpu_span_max_ms": figures.gpu_max_us as f64 / 1000.0})
}

/// The evidence of a boundary derived from the source, for a drag or, `resident`, a committed
/// stack's job.
fn derived_evidence(held: &Held, resident: bool) -> Value {
    json!({"held": true, "resident": resident, "version": held.boundary.version(),
        "width": held.boundary.size().0, "height": held.boundary.size().1,
        "origin": [held.origin.0, held.origin.1], "derived": derivation_name(&held.boundary),
        "source": held.boundary.derivation().map(|(source, _)| *source)})
}

/// A lens warp's grid for `key`, or why it could not be built: the part over its region of the whole
/// output stage's grid at its magnification ([`luxforge_core::GpuGeometry::grid`]). Frame work: run
/// off the interface thread.
fn grid_of(key: &GridKey) -> Result<Arc<CoordinateGrid>, String> {
    key.warp
        .grid(key.region, f64::from_bits(key.magnification))
        .map_err(|error| error.to_string())?
        .map(Arc::new)
        .ok_or_else(|| "a warp tail with no grid".into())
}

/// What a lens warp's coordinate grid is a function of: the warp's geometry tail, the
/// magnification the grid is made dense enough for, and the region of the output stage it covers.
/// A boundary key does not name the geometry after the source, so a committed lens change over the
/// same source and view is another grid of the same key.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GridKey {
    warp: luxforge_core::GpuGeometry,
    magnification: u64,
    region: Region,
}

impl GridKey {
    /// The grid `request`'s plan draws through; `None` for a plan with no lens warp.
    pub(crate) fn of(request: &SourceBoundary) -> Option<Self> {
        let (warp, magnification) = request.warp()?;
        Some(Self {
            warp: warp.clone(),
            magnification: magnification.to_bits(),
            region: request.grid_region()?,
        })
    }

    /// The whole output stage's grid of `warp` at one display pixel an output pixel, which every
    /// tile of a picture at rest takes its part of.
    fn stage(warp: &luxforge_core::GpuGeometry) -> Self {
        let output = warp.output();
        Self {
            warp: warp.clone(),
            magnification: 1.0f64.to_bits(),
            region: Region {
                x0: 0,
                y0: 0,
                width: output.width,
                height: output.height,
            },
        }
    }
}

/// A lens warp's coordinate grid for one grid key, computed off the interface thread.
enum GridState {
    /// Asked for; the task that computes it starts after the message that asked.
    Wanted,
    Computing,
    Ready(Arc<CoordinateGrid>),
    /// The warp needs more nodes than a grid holds, or a degenerate map: the drag keeps the CPU
    /// path, naming `warp-grid`.
    Failed,
}

/// The coordinate grids of the last few grid keys a lens warp's plan named.
#[derive(Default)]
struct Grids {
    states: std::collections::VecDeque<(GridKey, GridState)>,
}

/// How many keys' grids are kept: a drag at one view, the resident boundary, the picture at rest's
/// stage and a view or two beside them.
const GRID_KEYS: usize = 6;

impl Grids {
    /// The grid of `key`: `Ok(Some)` once computed, `Ok(None)` when it could not be built, and
    /// `Err` while it is still to come, asked for here the first time.
    fn of(&mut self, key: GridKey) -> Result<Option<Arc<CoordinateGrid>>, ()> {
        match self.states.iter().find(|(held, _)| *held == key) {
            Some((_, GridState::Ready(grid))) => Ok(Some(Arc::clone(grid))),
            Some((_, GridState::Failed)) => Ok(None),
            Some(_) => Err(()),
            None => {
                if self.states.len() == GRID_KEYS {
                    self.states.pop_front();
                }
                self.states.push_back((key, GridState::Wanted));
                Err(())
            }
        }
    }

    /// The keys whose grids are wanted, now computing.
    fn start(&mut self) -> Vec<GridKey> {
        let mut started = Vec::new();
        for (key, state) in &mut self.states {
            if matches!(state, GridState::Wanted) {
                *state = GridState::Computing;
                started.push(key.clone());
            }
        }
        started
    }

    /// The grid of `key` computed, or why it could not be.
    fn finish(&mut self, key: &GridKey, grid: Result<Arc<CoordinateGrid>, String>) {
        if let Some((_, state)) = self.states.iter_mut().find(|(held, _)| held == key) {
            *state = match grid {
                Ok(grid) => GridState::Ready(grid),
                Err(_) => GridState::Failed,
            };
        }
    }
}

/// A lens warp's coordinate grid computed for a grid key off the interface thread, or why it could
/// not be.
#[derive(Clone, Debug)]
pub(crate) struct GridAnswer {
    pub(crate) key: GridKey,
    pub(crate) grid: Result<Arc<CoordinateGrid>, String>,
}

/// A plan handed to the surface: converted, the draft revision it is tagged with, and its serial
/// with where it changes since the plan the surface held when it was converted.
#[derive(Clone)]
struct Handed {
    plan: luxforge_gpu::GpuPlan,
    revision: u64,
    change: luxforge_gpu::GpuChange,
}

/// How many handed plans' core plans are kept to measure a later plan's change from.
const STAMP_HISTORY: usize = 16;

/// What a handed plan draws besides its core plan's operations: the boundary, where its texels
/// lie, the region and the clipping marks. A plan whose context is not an earlier one's changes
/// anywhere, whatever its core plan's change: another boundary is other texels everywhere, and the
/// marks are drawn over the whole frame.
#[derive(Clone, PartialEq)]
struct Context {
    boundary: u64,
    texels: luxforge_gpu::TexelMap,
    region: Option<luxforge_gpu::GpuRegion>,
    marks: Option<luxforge_gpu::ClipMarks>,
}

impl Context {
    fn of(plan: &luxforge_gpu::GpuPlan) -> Self {
        Self {
            boundary: plan.boundary.version(),
            texels: plan.texels,
            region: plan.region,
            marks: plan.steps.iter().find_map(|step| match step {
                GpuStep::Clipping(marks) => Some(*marks),
                _ => None,
            }),
        }
    }
}

/// The serials of the plans handed to the surface, with the core plans they were converted from
/// and their contexts: what a later plan's change is measured from, so the surface evaluates only
/// where it changes ([`luxforge_gpu::GpuChange`]).
#[derive(Default)]
struct Stamps {
    serials: u64,
    history: std::collections::VecDeque<(u64, Arc<CorePlan>, Context)>,
}

impl Stamps {
    /// `plan`, converted from `core`, as handed to a surface whose slot holds the values of the plan
    /// of serial `evaluated`: a new serial, and where it changes since that plan when it is one of
    /// the last few handed and drawn in the same context ([`CorePlan::changes_since`]).
    fn hand(
        &mut self,
        plan: luxforge_gpu::GpuPlan,
        revision: u64,
        core: &CorePlan,
        evaluated: Option<u64>,
    ) -> Handed {
        self.serials += 1;
        let serial = self.serials;
        let context = Context::of(&plan);
        let since = evaluated.and_then(|evaluated| {
            let (_, previous, _) = self
                .history
                .iter()
                .find(|(serial, _, earlier)| *serial == evaluated && *earlier == context)?;
            match core.changes_since(previous) {
                luxforge_core::GpuChange::Nothing => Some((evaluated, [0; 4])),
                luxforge_core::GpuChange::Inside(rect) => Some((
                    evaluated,
                    [
                        rect.x0,
                        rect.y0,
                        rect.x0 + rect.width,
                        rect.y0 + rect.height,
                    ],
                )),
                luxforge_core::GpuChange::Anywhere => None,
            }
        });
        if self.history.len() == STAMP_HISTORY {
            self.history.pop_front();
        }
        self.history
            .push_back((serial, Arc::new(core.clone()), context));
        Handed {
            plan,
            revision,
            change: luxforge_gpu::GpuChange { serial, since },
        }
    }
}

/// A run of ticks that each named `compiling`: when the first did, and how long that had lasted at
/// the latest. The status bar's notice reads the latter, so a tick decides it and the clock never
/// does: a drag that holds still keeps what it last said, and nothing wakes to change it.
#[derive(Clone, Copy, Debug)]
struct Compiling {
    since: Instant,
    lasted: Duration,
}

/// How many times shorter a side a drag that cannot keep up is drawn at, at Fit and below 100%
/// ([`Pace`]). 1 draws every drag at the view's own size, whatever it takes.
const COARSER: u32 = 2;

/// What one pass of a drag takes before it falls behind: two of these running, or one of
/// [`FAR_BEHIND`], draw the rest of the drag coarser. A drag at 25 frames a second or better stays
/// at the view's size.
const BEHIND: Duration = Duration::from_millis(40);
const FAR_BEHIND: Duration = Duration::from_millis(120);

/// Whether the open drag keeps up, from what each pass the GPU finished for it took on its own.
/// Once it does not, the drag's later ticks are planned at the view's bounds [`COARSER`] times
/// shorter a side, scaled to the view, until it ends: it never goes back, so a drag changes
/// sharpness at most once, and the release draws the picture at rest at full size as always.
#[derive(Clone, Copy, Debug, Default)]
struct Pace {
    /// The newest pass looked at.
    seen: Option<u64>,
    /// The drag's first pass has been seen. It draws the whole stack whatever the drag changes, so
    /// it says nothing of the ticks after it.
    begun: bool,
    /// Passes running that took [`BEHIND`] or longer.
    slow: u32,
    behind: bool,
}

impl Pace {
    /// A drag that starts where the surface last reported `pass`, another picture's.
    fn after(pass: Option<(u64, u64)>) -> Self {
        Self {
            seen: pass.map(|(pass, _)| pass),
            ..Self::default()
        }
    }

    /// Take up what the surface reports of the newest pass, if it is new.
    fn look(&mut self, pass: Option<(u64, u64)>) {
        let Some((pass, took)) = pass.filter(|(pass, _)| self.seen != Some(*pass)) else {
            return;
        };
        self.seen = Some(pass);
        if !std::mem::replace(&mut self.begun, true) {
            return;
        }
        let took = Duration::from_micros(took);
        self.slow = if took >= BEHIND { self.slow + 1 } else { 0 };
        self.behind |= self.slow >= 2 || took >= FAR_BEHIND;
    }
}

/// The open draft's GPU preview.
struct Drag {
    draft: DraftId,
    /// The latest tick's plan and the draft revision it was planned at.
    plan: Option<(Box<CorePlan>, u64)>,
    /// The revision of the entry that plan's draft was planned over.
    base: Option<u64>,
    /// The boundary that plan starts from.
    wanted: Option<SourceBoundary>,
    held: Option<Held>,
    /// The plan the surface draws.
    surface: Option<Handed>,
    /// The resident boundary's last plan, which the surface holds behind the CPU frame while this
    /// draft has no plan of its own to draw, so its slot keeps the boundary.
    standby: Option<Handed>,
    /// Why the latest tick took the CPU path.
    reason: Option<String>,
    /// The label the recipe list gives the layer that reason names, when it names one.
    layer: Option<String>,
    /// The run of ticks that have named `compiling`, while the latest does.
    compiling: Option<Compiling>,
    /// The percentage zoom the latest tick was planned at, over its region at 100% or more and at
    /// the displayed-size proxy below; `None` at Fit.
    zoom: Option<f32>,
    /// What a region's boundary or slot would take, and the bound on a boundary or the budget it
    /// passes, when the latest tick derived no boundary because of them ([`region_charge`]).
    over_budget: Option<(u64, u64)>,
    /// The percentage zoom at which this drag's region went past the budget, from when it is drawn
    /// at the reduced stage of the view's area while it stays at that zoom ([`SOFTER`]).
    softer: Option<f32>,
    /// Whether the drag keeps up at the view's size.
    pace: Pace,
    /// The latest tick was planned at the coarser bounds a drag that falls behind takes.
    coarser: bool,
    /// At a percentage zoom, the shape the latest tick's restoration or spatial layer is planned
    /// in when its owner planned both: `gpu`, every unit, or `cpu`, the units its values need,
    /// when only that one fits the budget. `None` when there was no choice.
    shape: Option<&'static str>,
    /// The presented generation when the draft ended; the drag is released once a newer frame is
    /// presented, or nothing more is coming.
    ended: Option<u64>,
    gpu_ticks: u64,
    cpu_ticks: u64,
    /// Boundaries derived from the source for this drag's plans: one for each key it asked for
    /// that no held boundary had.
    derived: u64,
}

impl Drag {
    fn new(draft: DraftId) -> Self {
        Self {
            draft,
            plan: None,
            base: None,
            wanted: None,
            held: None,
            surface: None,
            standby: None,
            reason: None,
            layer: None,
            compiling: None,
            zoom: None,
            over_budget: None,
            softer: None,
            pace: Pace::default(),
            coarser: false,
            shape: None,
            ended: None,
            gpu_ticks: 0,
            cpu_ticks: 0,
            derived: 0,
        }
    }

    /// The tick at `now` took the CPU path for `reason`, which names the layer the recipe list
    /// labels `layer`, if any. A run of `compiling` keeps when it began; any other reason ends it.
    fn stopped(&mut self, reason: &str, layer: Option<String>, now: Instant) {
        self.compiling = (reason == SurfaceFallback::Compiling.as_str()).then(|| {
            let since = self.compiling.map_or(now, |run| run.since);
            Compiling {
                since,
                lasted: now.saturating_duration_since(since),
            }
        });
        self.reason = Some(reason.into());
        self.layer = layer;
    }

    /// The tick is drawn on the GPU.
    fn drew(&mut self) {
        self.reason = None;
        self.layer = None;
        self.compiling = None;
    }
}

/// A boundary held between drafts: every gesture over one source and view is planned from the
/// same boundary (the source itself), so the next draft finds it, with the surface's slot, its
/// links' intermediates and their planes, still on the GPU and draws its first tick there. The
/// last plan drawn over it is handed to the surface behind the frame on screen, which keeps the
/// slot; the asset it was held for lets a different photograph let it go.
struct Resident {
    held: Held,
    plan: Option<Handed>,
    asset: Option<luxforge_core::AssetId>,
}

/// The committed stack's own view plan over the boundary it is drawn from, which the surface draws
/// in place of the photograph's frame while the stack is at rest ([`Editor::gpu_rest_plan`]): the
/// picture at rest at 100% and above and wherever the view draws the stack at its own size, and
/// elsewhere until its tiles are in. Every committed job sets it or lets it go, so it is never an
/// earlier stack's.
struct AtRest {
    /// The plan as the core planned it, converted again when the clipping overlay changes.
    core: Box<CorePlan>,
    boundary: GpuBoundary,
    origin: (u32, u32),
    grid: Option<gpu_plan::WarpGrid>,
    region: Option<luxforge_core::Region>,
    /// Its slot holding every link would crowd the tiles out of the budget, so it is drawn lean
    /// ([`luxforge_gpu::GpuPlan::lean`]).
    lean: bool,
    /// The clipping overlay's classes its marks show.
    clip: Option<[bool; 2]>,
    handed: Handed,
}

/// The GPU picture of the stack on screen when Compare began, retained while Compare is shown:
/// drawn as its After side, and handed back to the photograph when Compare ends, so that stack is
/// drawn again at once, before its own job plans it.
struct Retained {
    source: Option<HeldSource>,
    at_rest: Option<AtRest>,
    rest: Option<HeldRest>,
}

/// The desktop's GPU previews: the source the surface holds, the open draft's, the boundary held
/// between drafts and the warm list of the committed stack.
#[derive(Default)]
pub(crate) struct GpuPreviews {
    drag: Option<Drag>,
    resident: Option<Resident>,
    /// The committed stack's view plan, drawn at rest.
    at_rest: Option<AtRest>,
    /// The stack on screen when Compare began, its GPU picture retained while Compare is shown.
    compare: Option<Retained>,
    /// The prepared source of the photograph on screen, which every boundary is derived from.
    source: Option<HeldSource>,
    /// The displayed stack's picture at rest, drawn in tiles at Fit and below 100%.
    rest: Option<HeldRest>,
    /// The last picture at rest's version handed out.
    rests: u64,
    /// A crop draft's input stage drawn on the GPU: the layer prefix's picture at rest in tiles,
    /// reduced to the stage's display bounds ([`Editor::gpu_stage_from`]).
    stage: Option<StageRest>,
    /// The last picture at rest the surface was found drawing, as evidence records it.
    rest_drawn: Option<u64>,
    /// The last source version handed out: each source is uploaded once.
    sources: u64,
    /// A lens warp's coordinate grids, by boundary key.
    grids: Grids,
    /// A window of a paged source's level 0 held beside its resident level at 100% and above, and
    /// the committed stack's region view plan waiting for it to be read.
    windows: super::gpu_paged::PagedWindows,
    window_rest: Option<Box<(CorePlan, SourceBoundary)>>,
    stamps: Stamps,
    /// The last boundary version handed out: each held boundary is derived once.
    versions: u64,
    warm: Option<GpuWarm>,
    /// The content the GPU presents with no CPU render, whose report its tiles' counts are
    /// ([`super::gpu_counts`]), until they are taken up.
    pub(crate) counts: Option<super::gpu_counts::CountsTarget>,
    /// The content the surface could not draw or count after the GPU presented it: the reference
    /// renders it instead, and the GPU presents it no more.
    pub(crate) refused_content: Option<u64>,
    /// The last tick whose counts are shown in motion, by boundary and revision.
    pub(crate) motion_tick: Option<(u64, u64)>,
    /// Compare waits for the reference's frame of a content the GPU presented without one, its
    /// After side.
    pub(crate) compare_waits: bool,
    /// The Fit bounds the displayed stack's picture at rest was planned at by its job's owner
    /// task: a refit plans it again once they are not the view's ([`Editor::refit_view`]).
    pub(crate) rest_planned_at: Option<luxforge_core::ProxyBounds>,
    /// The content the GPU presented whose picture at rest found its programs compiling, and when
    /// it first did: the reference renders it once that has lasted the `compiling` threshold.
    pub(crate) rest_compiling_since: Option<(u64, std::time::Instant)>,
    /// The compile thread's warm-up as the desktop follows it ([`super::gpu_warm`]).
    pub(crate) warm_up: super::gpu_warm::WarmUpFollow,
    /// The probes of external GPU programs the view asked for ([`super::gpu_probe`]).
    pub(crate) probes: super::gpu_probe::ViewProbes,
    /// What a test reports for the surface, which no test draws.
    #[cfg(test)]
    pub(crate) surface: Option<SurfaceReport>,
    /// The counts a test reports the surface took, which no test draws.
    #[cfg(test)]
    pub(crate) counts_report: Option<surface::SurfaceCounts>,
    /// The budget a test holds a region's boundary to, in place of the surface's.
    #[cfg(test)]
    pub(crate) budget: Option<u64>,
    /// What a test reports of the surface's minimap overviews, which no test draws.
    #[cfg(test)]
    pub(crate) overview_report: Option<luxforge_ui::OverviewFigures>,
    /// The figure a test asks the owner to plan a region's reduced stage beside it past, in place
    /// of the core's ([`luxforge_core::REDUCED_AFTER_BYTES`]).
    #[cfg(test)]
    pub(crate) reduce_after: Option<u64>,
    /// What a test reports of the source the surface holds, which no test uploads.
    #[cfg(test)]
    pub(crate) source_figures: Option<luxforge_gpu::SourceFigures>,
    /// A test's committed stacks the GPU draws nothing of at rest, as one it could not plan: the
    /// CPU's frame is then the photograph, and a gesture's frame settles into it.
    #[cfg(test)]
    pub(crate) rest_off: bool,
    /// What a test reports of whether the held picture at rest's programs are compiled, which no
    /// test compiles.
    #[cfg(test)]
    pub(crate) programs_warm: Option<bool>,
    /// The picture at rest a test reports the surface has drawn whole, which no test draws.
    #[cfg(test)]
    pub(crate) rest_done: Option<u64>,
    /// What a test reports of the surface's picture at rest, which no test draws.
    #[cfg(test)]
    pub(crate) rest_figures: Option<luxforge_gpu::RestFigures>,
}

/// What a tick, or a displayed entry's job, asks the owner to plan its GPU picture for, with its
/// preview job.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum GpuAsk {
    /// Nothing planned: a view job that does not settle, or a view at 100% or more whose visible
    /// region is not known yet, as before the photograph's stage is.
    #[default]
    Off,
    /// A whole frame at the job's display bounds: at Fit, and at a percentage zoom below 100%,
    /// whose bounds are the displayed size of the whole stage, the proxy the CPU path draws there.
    Fit,
    /// A drag's whole frame at these bounds, coarser than the job's: one that has fallen behind.
    Coarser(luxforge_core::ProxyBounds),
    /// At a percentage zoom of 100% or more: this region of the output stage at full scale, drawn
    /// at this many physical pixels an output pixel, with its draft planned at the reduced stage
    /// of the view's area too where the region's own figures pass these bytes
    /// ([`luxforge_core::PreviewRequest::gpu_region_reducing`]).
    Region(Region, f64, u64),
}

/// Before a region's boundary is rendered, what the boundary alone takes and what the slot drawing
/// it takes on the GPU, as the surface charges them: the boundary over the window its request
/// names, at its format's bytes a texel; a geometry tail's intermediate of the same size; the frame
/// in its size bucket, a region's or a whole frame's, with its placement uniform
/// ([`luxforge_gpu::texture_charge`]); and the chain's charge over the window
/// ([`chain_charge`]): each link's intermediate before the last, every link's kept planes and
/// parameters, and the pool of scratch planes the links take in turn, once; and each light link
/// the slot runs before its chain ([`light_charge`]). The surface adds only every link's words and
/// blocks buffers once it is held. At Fit at the exact stage the frame is the whole output stage
/// and the boundary the window it reads, or the whole boundary stage. `None` at a Fit proxy, which
/// the display bounds bound. A `lean` slot ([`luxforge_gpu::GpuPlan::lean`]) takes its lean chain.
pub(crate) fn region_charge(
    plan: &CorePlan,
    request: &SourceBoundary,
    lean: bool,
) -> Option<(u64, u64)> {
    let whole = |width, height| Region {
        x0: 0,
        y0: 0,
        width,
        height,
    };
    let (rect, window, region) = match (request.key.region(), request.key.plan()) {
        (Some(rect), _) => (rect, request.window?, true),
        (None, None) => {
            let (output, stage) = (plan.geometry.output(), plan.boundary.stage);
            let window = request.window.unwrap_or(whole(stage.width, stage.height));
            (whole(output.width, output.height), window, false)
        }
        (None, Some(_)) => return None,
    };
    let boundary = boundary_bytes(window, request.format);
    // A tail quantizes where the CPU clamps before its resample, and keeps `f32` values on the
    // RAW linear path, as `gpu_plan` builds it.
    let textures = luxforge_gpu::texture_charge(
        (window.width, window.height),
        request.format,
        (rect.width, rect.height),
        gpu_plan::has_tail(plan).then_some((plan.geometry.clamps, plan.linear)),
        region,
        super::compare_after::DEVICE_TEXTURE_LIMIT,
    );
    Some((
        boundary,
        textures
            + chain_charge_of(plan, window, request.format, lean)
            + light_charge(plan, request.format),
    ))
}

/// What the light links of `plan` take of the GPU-preview budget, as the surface charges them
/// ([`luxforge_gpu::light::lights_charge`]): each link's block plane of the whole stage and
/// its buffers, and the one tile texture of the source they cut into in turn, whatever window the
/// plan draws over. Lights the surface cannot run are charged nothing; the tick that converts the
/// plan refuses them.
pub(crate) fn light_charge(plan: &CorePlan, format: luxforge_core::BoundaryFormat) -> u64 {
    gpu_plan::surface_lights(plan).map_or(0, |lights| {
        let runnable: Vec<_> = lights
            .into_iter()
            .filter(|light| light.index().is_some())
            .collect();
        luxforge_gpu::light::lights_charge(
            &runnable,
            format,
            super::compare_after::DEVICE_TEXTURE_LIMIT,
            super::compare_after::DEVICE_STORAGE_BINDING,
        )
        .unwrap_or(0)
    })
}

/// A region's boundary, or one at the exact stage at Fit, that would pass the bound on a
/// boundary, or whose slot `budget`, is never derived: the figure, and the bound or budget it
/// passes. `None` within both, and at a Fit proxy, which the display bounds bound. The slot is
/// `lean` or not ([`luxforge_gpu::GpuPlan::lean`]).
fn over_budget(
    plan: &CorePlan,
    request: &SourceBoundary,
    budget: u64,
    lean: bool,
) -> Option<(u64, u64)> {
    let (boundary, slot) = region_charge(plan, request, lean)?;
    if boundary > luxforge_core::BOUNDARY_MAX_BYTES {
        Some((boundary, luxforge_core::BOUNDARY_MAX_BYTES))
    } else {
        (slot > budget).then_some((slot, budget))
    }
}

/// What a drag's plan at the reduced stage takes when it is drawn at 100% or more in a region's
/// place, the softer frame ([`SOFTER`]): [`region_charge`]'s figures over the window of the reduced
/// stage its boundary holds, its frame the whole reduced output in a region's size bucket.
pub(crate) fn reduced_charge(plan: &CorePlan, request: &SourceBoundary) -> u64 {
    let Some(proxy) = request.key.plan() else {
        return u64::MAX;
    };
    let [x0, y0, width, height] = proxy.held();
    let window = Region {
        x0,
        y0,
        width,
        height,
    };
    let output = plan.geometry.output();
    luxforge_gpu::texture_charge(
        (window.width, window.height),
        request.format,
        (output.width, output.height),
        gpu_plan::has_tail(plan).then_some((plan.geometry.clamps, plan.linear)),
        true,
        super::compare_after::DEVICE_TEXTURE_LIMIT,
    ) + chain_charge(plan, window, request.format)
        + light_charge(plan, request.format)
}

/// What a drag's frame drawn at the reduced stage of the view's area at 100% or more is called,
/// where its region's slot would pass the budget: the drag's reason while it is drawn so, which the
/// status bar's notice says, though the GPU draws every tick.
pub(crate) const SOFTER: &str = "budget-reduced";

/// What a drag's frame drawn coarser than the view is called, once the drag falls behind
/// ([`Pace`]): as [`SOFTER`], the drag's reason while the GPU draws every tick.
pub(crate) const BEHIND_REASON: &str = "pace-reduced";

/// The bytes a boundary over `window` in `format` takes, and so does each of a chain's
/// intermediates over it, which take the boundary's size and format.
fn boundary_bytes(window: Region, format: luxforge_core::BoundaryFormat) -> u64 {
    u64::from(window.width) * u64::from(window.height) * format.texel_bytes() as u64
}

/// What the chain of `plan` takes over a boundary of `window` in `format`, as the surface's slot
/// charges it ([`luxforge_gpu::chain_charge`]): the plan's steps converted with no boundary
/// ([`gpu_plan::plan_steps`]), split into links as the surface splits them, each link's
/// intermediate before the last, every link's kept planes and its passes' parameters, and the pool
/// of scratch planes every link takes in turn, once. A plan whose steps cannot be converted is
/// charged [`unconverted_chain_charge`].
pub(super) fn chain_charge(
    plan: &CorePlan,
    window: Region,
    format: luxforge_core::BoundaryFormat,
) -> u64 {
    chain_charge_of(plan, window, format, false)
}

/// [`chain_charge`] of a slot that is, or is not, lean ([`luxforge_gpu::GpuPlan::lean`]).
fn chain_charge_of(
    plan: &CorePlan,
    window: Region,
    format: luxforge_core::BoundaryFormat,
    lean: bool,
) -> u64 {
    match gpu_plan::plan_steps(plan) {
        Ok(steps) => luxforge_gpu::chain_charge_of(
            &steps,
            (window.width, window.height),
            (window.x0, window.y0),
            format,
            lean,
        )
        .total(),
        Err(_) => unconverted_chain_charge(plan, window, format),
    }
}

/// The chain charge of a plan whose steps cannot be converted: every plane of every spatial
/// operation in a texture of its own (the core's [`GpuSpatial::plane_bytes`]), and an intermediate
/// for each spatial operation. Naming a warp's steps needs no grid, so only a position map past
/// what an `f32` holds exactly (`position-range`) comes here, and the tick that converts the plan
/// over its boundary refuses it for the same reason.
///
/// It is not an upper bound on the converted figure. It counts every link's scratch planes, where
/// the pool holds for each class only the most any one link holds, and an intermediate for every
/// spatial operation, where the first adds none when no step comes before it. But it leaves out
/// every pass's parameter slice, 256 bytes a pass. So it is above the converted figure wherever
/// the scratch the pool shares outweighs those slices, as it does by far for masked Presence
/// layers, and for a plan of one spatial operation after colour steps, which shares nothing, below
/// it by the slices alone.
///
/// [`GpuSpatial::plane_bytes`]: luxforge_core::GpuSpatial::plane_bytes
pub(super) fn unconverted_chain_charge(
    plan: &CorePlan,
    window: Region,
    format: luxforge_core::BoundaryFormat,
) -> u64 {
    let (origin, size) = ((window.x0, window.y0), (window.width, window.height));
    plan.spatial
        .iter()
        .map(|spatial| spatial.plane_bytes(origin, size) + boundary_bytes(window, format))
        .sum()
}

/// The proxy a boundary is held for, as evidence names it: the whole proxy stage and the display
/// bounds it was fitted to, which at a percentage zoom below 100% are the stage's displayed size;
/// `null` for a boundary of the exact stage, at Fit or over a region.
fn proxy_evidence(key: &BoundaryKey) -> Value {
    key.plan().map_or(Value::Null, |plan| {
        json!({"width": plan.width, "height": plan.height,
            "bounds": [plan.bounds.width, plan.bounds.height]})
    })
}

/// Whether a plan's region frame holds `wanted` of the photograph's full output stage: a region at
/// full scale whose rectangle holds it, or a reduced whole frame placed over the full stage, the
/// softer drag frame, which holds every part of it.
fn holds_view(region: luxforge_gpu::GpuRegion, wanted: Region) -> bool {
    if region.stage != region.full_stage {
        return region.rect == [0, 0, region.stage.0, region.stage.1];
    }
    super::preview::contains_region(rect_of(region), wanted)
}

/// A surface region's rectangle of its stage, as the core's.
fn rect_of(region: luxforge_gpu::GpuRegion) -> Region {
    let [x0, y0, x1, y1] = region.rect;
    Region {
        x0,
        y0,
        width: x1.saturating_sub(x0),
        height: y1.saturating_sub(y0),
    }
}

/// One tick's path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tick {
    /// The surface draws the plan: no preview job and no upload.
    Gpu,
    /// The tick's preview job goes to the worker as today.
    Cpu,
}

impl GpuPreviews {
    /// The plan the surface is handed this frame, whether it holds it behind the CPU frame, and
    /// the draft revision it is tagged with: the open drag's, or between drafts the resident
    /// boundary's last plan, which the surface holds behind the CPU frame.
    pub(crate) fn surface_plan(&self) -> Option<(&luxforge_gpu::GpuPlan, u64)> {
        self.handed().map(|handed| (&handed.plan, handed.revision))
    }

    /// The plan handed to the surface, from the open drag or the resident boundary.
    fn handed(&self) -> Option<&Handed> {
        match &self.drag {
            Some(drag) => drag.surface.as_ref().or(drag.standby.as_ref()),
            None => self
                .resident
                .as_ref()
                .and_then(|resident| resident.plan.as_ref()),
        }
    }

    /// The serial of the plan handed to the surface, and where it changes since the plan the
    /// surface held when it was converted.
    pub(crate) fn surface_change(&self) -> Option<luxforge_gpu::GpuChange> {
        self.handed().map(|handed| handed.change)
    }

    /// Whether the plan handed to the surface is the resident boundary's, held between drafts or
    /// while a draft has no plan of its own to draw.
    pub(crate) fn resident_plan(&self) -> bool {
        match &self.drag {
            Some(drag) => drag.surface.is_none() && drag.standby.is_some(),
            None => self
                .resident
                .as_ref()
                .is_some_and(|resident| resident.plan.is_some()),
        }
    }

    pub(crate) fn warm(&self) -> Option<&GpuWarm> {
        self.warm.as_ref()
    }

    /// The plan the drag keeps the surface's slot with while its newest tick has no plan of its
    /// own: the resident boundary's last plan, or the drag's own last one.
    fn standby(&self) -> Option<&Handed> {
        self.drag
            .as_ref()
            .filter(|drag| drag.surface.is_none())
            .and_then(|drag| drag.standby.as_ref())
    }

    /// The draft whose plan the surface is handed, open or ended and not yet released.
    pub(crate) fn draft(&self) -> Option<&DraftId> {
        self.drag.as_ref().map(|drag| &drag.draft)
    }

    /// The boundary version a held boundary is drawn under, for the capture's readiness.
    pub(crate) fn held_version(&self) -> Option<u64> {
        self.drag
            .as_ref()
            .and_then(|drag| drag.held.as_ref())
            .or(self.resident.as_ref().map(|resident| &resident.held))
            .map(|held| held.boundary.version())
    }

    /// Whether the committed stack's view plan is held to be drawn at rest.
    pub(crate) fn at_rest_drawable(&self) -> bool {
        self.at_rest.is_some()
    }

    /// Whether the programs of the held picture at rest — its view plan, and its tiles where they
    /// are held — are compiled and ready in the surface's cache, so its frames draw with no compile
    /// to wait for: what makes an open's first picture the GPU's (`docs/design/gpu-preview.md`,
    /// "Warming at launch and open"). Asks for no compile.
    pub(crate) fn rest_programs_ready(&self) -> bool {
        #[cfg(test)]
        if let Some(warm) = self.programs_warm {
            return warm;
        }
        let Some(at_rest) = self.at_rest.as_ref() else {
            return false;
        };
        let tile = self
            .rest
            .as_ref()
            .and_then(|held| held.conversion.ready().map(|ready| &ready.picture))
            .and_then(|rest| rest.tiles.first());
        surface::gpu_programs_ready(std::iter::once(&at_rest.handed.plan).chain(tile))
    }

    /// The versions the held picture at rest is handed under — the picture's and its counts'
    /// variant's — when its tiles are cut from `source` and the surface can run them.
    pub(crate) fn rest_versions(&self, source: &ProxyIdentity) -> Option<[u64; 2]> {
        self.rest
            .as_ref()
            .filter(|held| held.tiles.source == *source && held.conversion.refusal().is_none())
            .map(|held| [held.versions.picture, held.versions.counts])
    }

    /// Mark the held picture at rest's counts as wanted, or no longer: the surfaces are handed its
    /// tiles for their counts alone while they are wanted and the picture is not handed.
    pub(crate) fn want_rest_counts(&mut self, wanted: bool) {
        if let Some(held) = self.rest.as_mut() {
            held.wanted = wanted;
        }
    }

    /// The open drag's figures, as evidence and the tests read them, with the source the surface
    /// holds.
    pub(crate) fn summary(&self) -> Value {
        let resident = self.resident.as_ref().map(|resident| {
            json!({"version": resident.held.boundary.version(), "layer": resident.held.key.layer(),
                "proxy": proxy_evidence(&resident.held.key)})
        });
        let source = self.source.as_ref().map(|source| {
            json!({"version": source.gpu.version(), "width": source.stage.0,
                "height": source.stage.1, "bytes": source.gpu.bytes(),
                // Whether the desktop still holds the pixels, which it lets go once the surface
                // holds them.
                "pixels_held": source.gpu.holds_pixels()})
        });
        // The picture at rest in tiles: what the surfaces are handed, or why not yet.
        let rest = self.rest.as_ref().map(|held| {
            json!({"version": held.versions.picture, "counts_version": held.versions.counts,
                "tiles": held.tiles.tiles.len(),
                "view": held.tiles.reduction.as_ref().map(|reduction| [reduction.view.0,
                    reduction.view.1]),
                "output": [held.tiles.output.width, held.tiles.output.height],
                "handed": held.conversion.ready().is_some(), "refused": held.conversion.refusal(),
                "counts_wanted": held.wanted})
        });
        let Some(drag) = &self.drag else {
            return json!({"drag": null, "resident": resident, "source": source, "rest": rest,
                "warm": self.warm.as_ref().map(GpuWarm::version)});
        };
        json!({
            "drag": {
                "draft_id": drag.draft.as_str(),
                "plan_revision": drag.plan.as_ref().map(|(_, revision)| *revision),
                // Each light the plan reads: its layer, and whether the slot computes it from the
                // source through the prefix's colour, or by its stand-in with the spatial layers
                // before it left out.
                "lights": drag.plan.as_ref().map(|(plan, _)| light_evidence(plan)),
                "surface_revision": drag.surface.as_ref().map(|handed| handed.revision),
                "boundary": drag.held.as_ref().map(|held| json!({
                    "version": held.boundary.version(),
                    "width": held.boundary.size().0,
                    "height": held.boundary.size().1,
                    "origin": [held.origin.0, held.origin.1],
                    "layer": held.key.layer(),
                    // How the surface derives it from the source: reduced to a proxy, or cut.
                    "derived": derivation_name(&held.boundary),
                    "region": held.key.region().map(|rect| {
                        [rect.x0, rect.y0, rect.width, rect.height]
                    }),
                    "proxy": proxy_evidence(&held.key),
                })),
                "zoom": drag.zoom,
                "over_budget": drag.over_budget.map(|(requested, budget)| {
                    json!({"requested": requested, "budget": budget})
                }),
                "shape": drag.shape,
                // At 100% and above, the zoom at which the drag went to its reduced stage, the
                // softer frame, past the budget.
                "softer": drag.softer,
                // Whether the latest tick was planned coarser than the view, the drag having
                // fallen behind.
                "coarser": drag.coarser,
                "boundaries_derived": drag.derived,
                "reason": drag.reason,
                "ended": drag.ended.is_some(),
                "gpu_ticks": drag.gpu_ticks,
                "cpu_ticks": drag.cpu_ticks,
            },
            "resident": resident,
            "source": source,
            "rest": rest,
            "warm": self.warm.as_ref().map(GpuWarm::version),
            "window": self.windows.summary(),
        })
    }

    #[cfg(test)]
    pub(crate) fn ticks(&self) -> (u64, u64, u64) {
        self.drag.as_ref().map_or((0, 0, 0), |drag| {
            (drag.gpu_ticks, drag.cpu_ticks, drag.derived)
        })
    }

    /// The prepared source the surfaces are handed, with its pixels until the surface holds them.
    pub(crate) fn source(&self) -> Option<&GpuSource> {
        self.source.as_ref().map(|source| &source.gpu)
    }

    /// Make the open drag's run of `compiling` ticks have begun `by` earlier, so a test need not
    /// wait out [`crate::state::status::COMPILING_AFTER`].
    #[cfg(test)]
    pub(crate) fn backdate_compiling(&mut self, by: Duration) {
        if let Some(run) = self.drag.as_mut().and_then(|drag| drag.compiling.as_mut()) {
            run.since -= by;
        }
    }

    #[cfg(test)]
    pub(crate) fn holds_boundary(&self) -> bool {
        self.held_version().is_some()
    }

    #[cfg(test)]
    pub(crate) fn has_drag(&self) -> bool {
        self.drag.is_some()
    }

    /// What the latest tick's plan takes over its region ([`region_charge`]).
    #[cfg(test)]
    pub(crate) fn region_charge(&self) -> Option<(u64, u64)> {
        let (plan, request) = self.planned()?;
        region_charge(plan, request, false)
    }

    /// The latest tick's plan, in the shape it is drawn in, and the boundary it asks for.
    #[cfg(test)]
    pub(crate) fn planned(&self) -> Option<(&CorePlan, &SourceBoundary)> {
        let drag = self.drag.as_ref()?;
        Some((&drag.plan.as_ref()?.0, drag.wanted.as_ref()?))
    }
}

impl Editor {
    /// The GPU-preview budget a region's boundary and frame are held to before it is rendered: the
    /// surface's own.
    fn gpu_budget(&self) -> u64 {
        #[cfg(test)]
        if let Some(budget) = self.gpu.budget {
            return budget;
        }
        luxforge_gpu::GPU_PREVIEW_BUDGET
    }

    /// What the surface reports of its last frame.
    pub(crate) fn surface_report(&self) -> SurfaceReport {
        #[cfg(test)]
        if let Some(report) = self.gpu.surface {
            return report;
        }
        SurfaceReport::of(&luxforge_ui::surface_diagnostics(
            crate::view::canvas::DEVELOP_SURFACE,
        ))
    }

    /// One tick of the open draft's gesture, answered with the GPU `preview` its job carries:
    /// whether the surface draws it from the plan, with no preview job and no upload, or the job
    /// goes to the worker as today. A plan whose boundary no held one has is derived from the source
    /// the surface holds at once ([`derive_held`]), so the next frame evaluates it.
    pub(crate) fn gpu_tick(&mut self, set: &Draft, preview: Option<Box<GpuPreview>>) -> Tick {
        let now = Instant::now();
        // With the gate refusing — a GPU stage that cannot draw at all — the plan is never handed
        // over, so nothing is asked for it.
        let allowed = self.gpu_preview_allowed();
        // The clipping overlay is derived from the CPU's frames, so over a GPU frame the plan marks
        // its own clipped pixels instead.
        let clip = super::gpu_settle::clip_flags(&self.session.workspace);
        // At a percentage zoom the mask overlay's region coverage, which the coverage worker
        // computes for each tick over the view's region, is laid over the GPU region frame.
        let zoom = match self.session.preview.view.zoom {
            luxforge_core::Zoom::Percent { value } => Some(value),
            luxforge_core::Zoom::Fit => None,
        };
        // The budget a slot is held to: the GPU-preview budget less the source the surface holds,
        // which is charged to the same budget.
        let budget = self.gpu_budget().saturating_sub(
            self.gpu
                .source
                .as_ref()
                .map_or(0, |source| source.gpu.bytes()),
        );
        let over_budget =
            |plan: &CorePlan, request: &SourceBoundary| over_budget(plan, request, budget, false);
        let report = self.surface_report();
        let mut released = None;
        let mut derived_now = None;
        let resident = &mut self.gpu.resident;
        let stamps = &mut self.gpu.stamps;
        let source = self.gpu.source.as_ref();
        let windows = &mut self.gpu.windows;
        let versions = &mut self.gpu.versions;
        let grids = &mut self.gpu.grids;
        let drag = match &mut self.gpu.drag {
            Some(drag) if drag.draft == set.draft_id && drag.ended.is_none() => drag,
            slot => {
                // A new draft starts from the boundary held between drafts, which the surface's
                // slot still holds: its first tick is drawn on the GPU when its key is the same.
                let mut drag = Drag::new(set.draft_id.clone());
                drag.pace = Pace::after(report.pass);
                if let Some(resident) = resident.take() {
                    drag.held = Some(resident.held);
                    drag.standby = resident.plan;
                }
                slot.insert(drag)
            }
        };
        if drag.surface.is_some() {
            drag.pace.look(report.pass);
        }
        // A tick with no plan draws nothing of its own; the boundary stays held, behind the CPU
        // frame, for the next tick or draft that plans from it. Only the gate's refusal lets it go:
        // a GPU stage that cannot draw at all — a lost device, an
        // adapter that cannot run it, a launch that refused it — hands the surface no plan, so
        // nothing would ever draw from it.
        let unplanned =
            |drag: &mut Drag, reason: &str, layer: Option<String>, released: &mut Option<u64>| {
                if let Some(handed) = drag.surface.take() {
                    drag.standby = Some(handed);
                }
                drag.plan = None;
                drag.wanted = None;
                if allowed.is_err()
                    && let Some(held) = drag.held.take()
                {
                    *released = Some(held.boundary.version());
                    drag.standby = None;
                }
                drag.stopped(reason, layer, now);
                Tick::Cpu
            };
        let tick = match preview.map(|preview| *preview) {
            _ if allowed.is_err() => unplanned(
                drag,
                allowed.err().unwrap_or("no-adapter"),
                None,
                &mut released,
            ),
            // The job was planned at no view: its bounds, or its region at 100% or more, were not
            // known yet, so nothing could be planned for it.
            None => unplanned(drag, "unplannable", None, &mut released),
            Some(luxforge_core::GpuPreview {
                answer: GpuAnswer::Fallback(reason),
                layer,
                ..
            }) => unplanned(drag, reason.code(), layer, &mut released),
            Some(luxforge_core::GpuPreview {
                answer: GpuAnswer::Plan(plan),
                boundary,
                cpu_shape,
                reduced,
                ..
            }) => {
                let Some(request) = boundary else {
                    drag.stopped("unplannable", None, now);
                    drag.cpu_ticks += 1;
                    return Tick::Cpu;
                };
                let revision = set.draft_revision;
                // At a percentage zoom a spatial layer is drawn in its GPU shape when that fits,
                // else in the CPU's shape when that does, with a compile where a value crosses
                // zero; when neither fits, the CPU's shape names the least the drag would take.
                let (plan, over_budget, shape) = match (over_budget(&plan, &request), cpu_shape) {
                    (Some(_), Some(smaller)) => {
                        let over = over_budget(&smaller, &request);
                        (smaller, over, Some("cpu"))
                    }
                    (over, Some(_)) => (plan, over, Some("gpu")),
                    (over, None) => (plan, over, None),
                };
                // A region whose slot would pass the budget, now or earlier in this drag at this
                // zoom, is drawn from the draft's plan at the reduced stage of the view's area,
                // scaled to the view: the softer drag frame, when that fits.
                let full = plan.geometry.output();
                let softer = reduced
                    .filter(|_| {
                        over_budget.is_some() || (drag.softer.is_some() && drag.softer == zoom)
                    })
                    .and_then(|reduced| match *reduced {
                        luxforge_core::GpuPreview {
                            answer: GpuAnswer::Plan(plan),
                            boundary: Some(request),
                            ..
                        } => Some((plan, request)),
                        _ => None,
                    })
                    .filter(|(plan, request)| reduced_charge(plan, request) <= budget);
                let (plan, request, over_budget, shape, placed) = match softer {
                    Some((plan, request)) => {
                        drag.softer = zoom;
                        (plan, request, None, None, Some((full.width, full.height)))
                    }
                    None => (plan, request, over_budget, shape, None),
                };
                if let Some(held) = drag.held.take_if(|held| !held.serves(&request)) {
                    // The plan needs another boundary: the window moved, the bounds changed, the
                    // drag went to its reduced stage, or the source changed.
                    drag.surface = None;
                    released = Some(held.boundary.version());
                }
                drag.shape = shape;
                drag.wanted = Some(request.clone());
                drag.plan = Some((plan, revision));
                drag.base = Some(set.base_revision);
                drag.zoom = zoom;
                drag.over_budget = over_budget;
                // A plan whose boundary no held one has is derived from the source the surface
                // holds, unless it would pass the budget; a lens warp waits for its grid.
                let refused = if drag.held.is_some() {
                    None
                } else if over_budget.is_some() {
                    // The surface's own name for a plan over the budget.
                    Some("budget-exceeded")
                } else {
                    match derive_held(source, windows, versions, grids, &request) {
                        Ok(held) => {
                            derived_now = Some(derived_evidence(&held, false));
                            drag.held = Some(held);
                            drag.derived += 1;
                            None
                        }
                        Err(reason) => Some(reason),
                    }
                };
                match drag.held.as_ref().filter(|_| refused.is_none()) {
                    None => {
                        drag.surface = None;
                        drag.stopped(refused.unwrap_or("boundary-pending"), None, now);
                        Tick::Cpu
                    }
                    Some(held) => {
                        let (plan, _) = drag.plan.as_ref().expect("the plan just kept");
                        match gpu_plan::surface_plan_over(
                            plan,
                            held.boundary.clone(),
                            held.origin,
                            held.grid.as_ref(),
                            held.key.region(),
                        )
                        .map(|converted| super::gpu_settle::marked(converted, plan, clip))
                        .map(|converted| match placed {
                            Some(full) => gpu_plan::placed_over(converted, full),
                            None => converted,
                        }) {
                            Err(unrunnable) => {
                                drag.surface = None;
                                drag.stopped(unrunnable.code(), None, now);
                                Tick::Cpu
                            }
                            Ok(converted) => {
                                let version = held.boundary.version();
                                drag.surface =
                                    Some(stamps.hand(converted, revision, plan, report.evaluated));
                                if report.ready_boundary == Some(version)
                                    && report.fallback.is_none()
                                {
                                    drag.drew();
                                    if drag.coarser {
                                        drag.reason = Some(BEHIND_REASON.into());
                                    }
                                    if placed.is_some() {
                                        // Drawn on the GPU at the reduced stage: the notice says
                                        // the frame is softer than the picture at rest.
                                        drag.reason = Some(SOFTER.into());
                                    }
                                    Tick::Gpu
                                } else {
                                    // A region slot the surface found over the budget, beside
                                    // what else it holds: the next tick draws the reduced stage.
                                    if matches!(
                                        report.fallback,
                                        Some(SurfaceFallback::BudgetExceeded { .. })
                                    ) && held.key.region().is_some()
                                    {
                                        drag.softer = zoom;
                                    }
                                    drag.stopped(
                                        report
                                            .fallback
                                            .map_or("surface-pending", SurfaceFallback::as_str),
                                        None,
                                        now,
                                    );
                                    Tick::Cpu
                                }
                            }
                        }
                    }
                }
            }
        };
        match tick {
            Tick::Gpu => drag.gpu_ticks += 1,
            Tick::Cpu => drag.cpu_ticks += 1,
        }
        if let Some(version) = released {
            // The gate's refusal names itself; any other release is a plan that needs another
            // boundary.
            self.log_release(version, allowed.err().unwrap_or("key-changed"));
        }
        if let Some(detail) = derived_now {
            self.event("gpu_boundary", || detail);
        }
        tick
    }

    /// One tick drawn on the GPU: the evidence that ties it to the frame the surface draws.
    pub(crate) fn gpu_ticked(&mut self, set: &Draft) {
        let version = self.gpu.held_version();
        self.event("gpu_preview_tick", || {
            json!({
                "draft_id": set.draft_id.as_str(),
                "draft_revision": set.draft_revision,
                "path": "gpu",
                "boundary": version,
            })
        });
    }

    /// The surface is handed the plan of the open draft's newest revision, to draw on the GPU.
    pub(crate) fn gpu_draws_newest_tick(&self) -> bool {
        let surfaces = self.surfaces();
        surfaces.gpu.is_some()
            && !surfaces.gpu_hold
            && surfaces.gpu_tag.is_some()
            && surfaces.gpu_tag
                == self
                    .session
                    .draft
                    .as_ref()
                    .map(|draft| draft.draft_revision)
    }

    /// Whether the photograph on screen is the GPU's frame of the open draft's newest revision,
    /// `revision`: the surface is handed that tick's plan, not held behind a CPU frame, and its
    /// last frame drew it.
    pub(crate) fn gpu_shows_revision(&self, revision: u64) -> bool {
        self.gpu_draws_newest_tick()
            && self
                .surface_report()
                .drawn
                .is_some_and(|(_, drawn)| drawn == revision)
    }

    /// A tick drawn on the GPU puts the gesture's frame on screen as a CPU frame of it would, for
    /// whoever waits on one: its newest once nothing the gesture asked for is still to bring a
    /// frame of its own. The surface draws it at the next render.
    pub(crate) fn gpu_tick_presented(&mut self) {
        let Some(gesture) = self.core_gesture() else {
            return;
        };
        let presented = super::outcome::Presented::Draft {
            slider: gesture.slider().is_some(),
            newest: !gesture.draft.frame_pending(),
        };
        self.outcome(super::outcome::Outcome::Presented(presented));
    }

    /// A tick of the open draft that took the CPU path, and why.
    pub(crate) fn gpu_cpu_tick(&self, set: &Draft, generation: u64) {
        let Some(drag) = &self.gpu.drag else {
            return;
        };
        self.event("gpu_preview_tick", || {
            json!({
                "draft_id": set.draft_id.as_str(),
                "draft_revision": set.draft_revision,
                "path": "cpu",
                "reason": drag.reason,
                "generation": generation,
            })
        });
    }

    /// Hold `source`, the prepared source of a preview job about to be queued or of a tick's
    /// answer, as the one every boundary is derived from: a new version whenever its identity
    /// changes — another photograph, a new development, another crop or orientation of a RAW's
    /// view — handed to the surfaces with its pixels, which are the job's own, shared. Once the
    /// surface holds the source the desktop lets them go ([`after_message`]); should the surface
    /// report it no longer holds it, or could not hold it, the pixels are taken again from this
    /// job. `O(1)`: the identity is read and nothing is copied.
    pub(crate) fn gpu_hold_source(&mut self, source: &PreviewSource) {
        if self.gpu_preview_allowed().is_err() {
            return;
        }
        let identity = held_identity(source);
        let (surface, _) = self.surface_source();
        let asset = self
            .document
            .state
            .as_ref()
            .map(|state| state.asset.id.clone());
        match &mut self.gpu.source {
            Some(held) if held.identity == identity => {
                held.asset = asset;
                // The pipeline let the version go — a frame no surface handed it, as a gallery
                // page draws — or could not hold it, while the desktop held no pixels for it: hand
                // them again under the same version, which no boundary derived from it changes.
                if !held.gpu.holds_pixels()
                    && surface.is_none_or(|figures| figures.version != held.gpu.version())
                    && let Some(again) = gpu_source_of(held.gpu.version(), source)
                {
                    held.gpu = again;
                    held.refused = None;
                    let version = held.gpu.version();
                    self.event(
                        "gpu_source",
                        || json!({"version": version, "why": "surface-let-go"}),
                    );
                }
            }
            slot => {
                // Another photograph or development: a window of the last one goes with it.
                self.gpu.windows.clear();
                self.gpu.sources += 1;
                let version = self.gpu.sources;
                let Some(gpu) = gpu_source_of(version, source) else {
                    *slot = None;
                    self.event(
                        "gpu_source",
                        || json!({"version": null, "why": "source-unfit"}),
                    );
                    return;
                };
                let stage = gpu.stage();
                let bytes = gpu.bytes();
                *slot = Some(HeldSource {
                    identity,
                    stage,
                    gpu,
                    asset,
                    refused: None,
                    paged: source.paged().cloned(),
                });
                self.event("gpu_source", || {
                    json!({"version": version, "width": stage.0, "height": stage.1,
                        "bytes": bytes, "why": "source-changed"})
                });
                // A new development or preparation was just made: heavy work.
                self.residency_heavy();
            }
        }
        // A picture at rest waiting for this source is drawn from it now.
        self.gpu_convert_rest();
        self.gpu_convert_stage();
    }

    /// The prepared source the surfaces are handed, which every GPU boundary is derived from: none
    /// while the gate refuses the GPU stage.
    pub(crate) fn gpu_source_handed(&self) -> Option<&GpuSource> {
        self.gpu_preview_allowed().ok()?;
        self.gpu.source()
    }

    /// What the surface reports of the source the pipeline holds, live, and of a source it could
    /// not hold.
    fn surface_source(
        &self,
    ) -> (
        Option<luxforge_gpu::SourceFigures>,
        Option<(u64, SurfaceFallback)>,
    ) {
        #[cfg(test)]
        if let Some(figures) = self.gpu.source_figures {
            return (Some(figures), None);
        }
        let diagnostics = luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE);
        (diagnostics.gpu_source, diagnostics.gpu_source_refused)
    }

    /// Once the surface holds every row of the source the desktop hands it, let its pixels go: the
    /// surfaces are handed the source without them from then on ([`GpuSource::resident`]), so the
    /// desktop keeps no reference to them and a RAW's development can be let go by its worker. A
    /// source the surface could not hold — past the budget, or on a device with no derivation
    /// passes — has its pixels let go too, and every boundary of it names why until a job hands
    /// them again. Run after every message.
    fn gpu_release_source_pixels(&mut self) {
        let (figures, refused) = self.surface_source();
        let Some(held) = self
            .gpu
            .source
            .as_mut()
            .filter(|held| held.gpu.holds_pixels())
        else {
            return;
        };
        let version = held.gpu.version();
        let why = if figures.is_some_and(|figures| figures.version == version && figures.ready) {
            "pixels-let-go"
        } else if let Some((_, fallback)) = refused.filter(|(refused, _)| *refused == version) {
            held.refused = Some(fallback.as_str());
            fallback.as_str()
        } else {
            return;
        };
        held.gpu = held.gpu.resident();
        self.event(
            "gpu_source_resident",
            || json!({"version": version, "why": why}),
        );
    }

    /// The coordinate grids asked for since the last message, each computed off the interface
    /// thread on the runtime's blocking pool and answered as a [`GridAnswer`].
    fn gpu_compute_grids(&mut self) -> iced::Task<super::Message> {
        let window = self.gpu_read_window();
        let started = self.gpu.grids.start();
        if started.is_empty() {
            return window;
        }
        let count = started.len();
        self.event("gpu_grid_requested", || json!({"grids": count}));
        let grids = started.into_iter().map(|key| {
            super::tasks::owner_task(
                {
                    let key = key.clone();
                    move || grid_of(&key)
                },
                move |grid| {
                    super::Message::Preview(super::message::preview::PreviewMessage::GridReady(
                        Box::new(GridAnswer { key, grid }),
                    ))
                },
            )
        });
        iced::Task::batch(grids.chain([window]))
    }

    /// The window of a paged source's level 0 asked for since the last message, read off the
    /// interface thread on the runtime's blocking pool and answered as a
    /// [`super::gpu_paged::WindowAnswer`]; the read in flight for another is cancelled.
    fn gpu_read_window(&mut self) -> iced::Task<super::Message> {
        let Some((paged, rect, cancel)) = self.gpu.windows.start() else {
            return iced::Task::none();
        };
        self.event(
            "gpu_window_requested",
            || json!({"rect": [rect.x0, rect.y0, rect.width, rect.height]}),
        );
        let identity = paged.identity();
        super::tasks::owner_task(
            move || super::gpu_paged::read_window(&paged, rect, &cancel),
            move |read| {
                super::Message::Preview(super::message::preview::PreviewMessage::WindowRead(
                    Box::new(super::gpu_paged::WindowAnswer {
                        identity,
                        rect,
                        read,
                    }),
                ))
            },
        )
    }

    /// A window of a paged source's level 0 read: held beside its resident level under a new
    /// version when it is still the one wanted, and the picture at rest and the crop stage that
    /// waited for it derived from it.
    pub(crate) fn gpu_window_read(&mut self, answer: super::gpu_paged::WindowAnswer) {
        self.gpu.sources += 1;
        let version = self.gpu.sources;
        let rect = [
            answer.rect.x0,
            answer.rect.y0,
            answer.rect.width,
            answer.rect.height,
        ];
        let held = self.gpu.windows.finish(answer, version);
        self.event("gpu_window", || match &held {
            Ok(held) => json!({"version": version, "rect": rect, "held": held}),
            Err(why) => json!({"rect": rect, "held": false, "why": why}),
        });
        if held == Ok(true) {
            if let Some(waiting) = self.gpu.window_rest.take() {
                let (plan, request) = *waiting;
                self.gpu_rest_view(plan, request);
            }
            self.gpu_convert_rest();
            self.gpu_convert_stage();
        }
    }

    /// The window of a paged source's level 0 the surfaces are handed beside the source, while the
    /// gate allows the GPU stage.
    pub(crate) fn gpu_window_handed(&self) -> Option<&GpuSource> {
        self.gpu_preview_allowed().ok()?;
        self.gpu.windows.handed()
    }

    /// A lens warp's grid computed for a boundary key: held for every boundary of that key derived
    /// from then on. The tick after it derives the boundary and draws.
    pub(crate) fn gpu_grid_ready(&mut self, answer: GridAnswer) {
        let detail = match &answer.grid {
            Ok(grid) => json!({"held": true, "columns": grid.columns, "rows": grid.rows}),
            Err(why) => json!({"held": false, "why": why}),
        };
        self.event("gpu_grid", || detail);
        self.gpu.grids.finish(&answer.key, answer.grid);
        // A picture at rest through a lens warp waits for its stage's grid.
        self.gpu_convert_rest();
        self.gpu_convert_stage();
    }

    /// A committed stack's job, about to be queued: the plan of the stack itself it carries
    /// (`rest`'s view plan) is the stack's picture at rest's view plan ([`AtRest`]), and is held
    /// behind the CPU frame over the resident boundary, derived from the source the surface holds
    /// when no boundary held has its key, so the surface keeps the stack's outputs and the next
    /// gesture's first tick draws on the GPU. `region` is whether the job's view is a percentage
    /// zoom's region, and `committed` whether the job draws the whole committed stack. Nothing
    /// while the GPU stage is refused; a drag winding down keeps its boundary, which the stack's view
    /// plan is then drawn from at rest.
    pub(crate) fn gpu_resident_from(
        &mut self,
        rest: Option<Box<luxforge_core::GpuRest>>,
        region: bool,
        committed: bool,
    ) {
        if !committed {
            return;
        }
        // Every committed job sets the picture at rest's view plan or lets the last one go: a plan
        // of an earlier stack is never drawn at rest.
        self.gpu.at_rest = None;
        self.gpu.window_rest = None;
        // Below 100% no window of a paged source's level 0 is drawn from.
        if !region {
            self.gpu.windows.clear();
        }
        if self.gpu_preview_allowed().is_err() {
            return;
        }
        let view = rest.map(|rest| rest.view);
        // The view's first use of an external program waiting for its probe asks for it.
        if let Some(view) = &view {
            self.gpu_view_fell_back(&view.answer);
        }
        let Some(GpuPreview {
            answer: GpuAnswer::Plan(plan),
            boundary: Some(request),
            ..
        }) = view
        else {
            return;
        };
        // A region's plan is held only for a job of a region, and Fit's only for Fit's.
        if region != request.key.region().is_some() {
            return;
        }
        // A committed stack's job may be queued while the gesture that committed it is still
        // winding down; that drag keeps its boundary and leaves it resident once released, and the
        // stack's view plan is drawn from it at rest.
        if let Some(held) = self
            .gpu
            .drag
            .as_ref()
            .and_then(|drag| drag.held.as_ref())
            .filter(|held| held.serves(&request))
        {
            let (boundary, origin, grid) = (held.boundary.clone(), held.origin, held.grid.clone());
            let region = held.key.region();
            let lean = self.gpu_lean(&plan, &request);
            self.gpu_at_rest_over(&plan, boundary, origin, grid, region, lean);
            return;
        }
        self.gpu_rest_view(*plan, request);
    }

    /// Whether the committed stack's plan over the region `request` names is drawn lean at rest
    /// ([`luxforge_gpu::GpuPlan::lean`]): its slot, holding every link for a later tick to draw
    /// around, would take the room the budget leaves the picture at rest's tiles beside the source
    /// ([`luxforge_core::full_region_room`]).
    fn gpu_lean(&self, plan: &CorePlan, request: &SourceBoundary) -> bool {
        request.key.region().is_some()
            && over_budget(
                plan,
                request,
                luxforge_core::full_region_room(self.gpu_room()),
                false,
            )
            .is_some()
    }

    /// What the budget leaves a slot beside the source the surface holds.
    fn gpu_room(&self) -> u64 {
        let source = self.gpu.source.as_ref();
        self.gpu_budget()
            .saturating_sub(source.map_or(0, |source| source.gpu.bytes()))
    }

    /// The committed stack's view plan `plan` held at rest over the boundary `request` names: the
    /// resident boundary, or one derived from the source the surface holds. A region of a paged
    /// source whose window of level 0 is still being read is kept, and derived once it is
    /// ([`Self::gpu_window_read`]).
    fn gpu_rest_view(&mut self, plan: CorePlan, request: SourceBoundary) {
        self.gpu.window_rest = None;
        let lean = self.gpu_lean(&plan, &request);
        let held = match self
            .gpu
            .resident
            .take_if(|resident| resident.held.serves(&request))
        {
            Some(resident) => resident.held,
            None => {
                // Held once and never drawn around a change, the resting stack's slot may be lean
                // where a drag's cannot: only one that is over the budget even so is refused.
                if let Some((requested, bound)) =
                    over_budget(&plan, &request, self.gpu_room(), lean)
                {
                    self.event("gpu_boundary", || {
                        json!({"held": false, "resident": true, "why": "budget-exceeded",
                            "requested": requested, "budget": bound})
                    });
                    return;
                }
                let derived = derive_held(
                    self.gpu.source.as_ref(),
                    &mut self.gpu.windows,
                    &mut self.gpu.versions,
                    &mut self.gpu.grids,
                    &request,
                );
                let held = match derived {
                    Ok(held) => held,
                    Err(why) => {
                        self.event(
                            "gpu_boundary",
                            || json!({"held": false, "resident": true, "why": why}),
                        );
                        if why == "boundary-pending" && self.gpu.windows.wanting() {
                            self.gpu.window_rest = Some(Box::new((plan, request)));
                        }
                        return;
                    }
                };
                let detail = derived_evidence(&held, true);
                self.event("gpu_boundary", || detail);
                held
            }
        };
        let clip = super::gpu_settle::clip_flags(&self.session.workspace);
        let evaluated = self.surface_report().evaluated;
        let standby = gpu_plan::surface_plan_over(
            &plan,
            held.boundary.clone(),
            held.origin,
            held.grid.as_ref(),
            held.key.region(),
        )
        .ok()
        .map(|mut converted| {
            converted.lean = lean;
            self.gpu.stamps.hand(
                super::gpu_settle::marked(converted, &plan, clip),
                0,
                &plan,
                evaluated,
            )
        });
        let (boundary, origin, grid) = (held.boundary.clone(), held.origin, held.grid.clone());
        let region = held.key.region();
        self.gpu_at_rest_over(&plan, boundary, origin, grid, region, lean);
        let asset = self
            .document
            .state
            .as_ref()
            .map(|state| state.asset.id.clone());
        self.gpu.resident = Some(Resident {
            held,
            plan: standby,
            asset,
        });
    }

    /// The committed stack's view plan `plan` over `boundary`, at `origin` of its stage, through
    /// `grid` of a lens warp, of `region` at a percentage zoom: converted with the clipping
    /// overlay's marks shown now and held as the picture at rest's view plan ([`AtRest`]), or
    /// nothing held where the surface could not run it.
    fn gpu_at_rest_over(
        &mut self,
        plan: &CorePlan,
        boundary: GpuBoundary,
        origin: (u32, u32),
        grid: Option<gpu_plan::WarpGrid>,
        region: Option<luxforge_core::Region>,
        lean: bool,
    ) {
        let clip = super::gpu_settle::clip_flags(&self.session.workspace);
        let evaluated = self.surface_report().evaluated;
        let Ok(mut converted) =
            gpu_plan::surface_plan_over(plan, boundary.clone(), origin, grid.as_ref(), region)
        else {
            return;
        };
        converted.lean = lean;
        let handed = self.gpu.stamps.hand(
            super::gpu_settle::marked(converted, plan, clip),
            0,
            plan,
            evaluated,
        );
        let version = boundary.version();
        self.gpu.at_rest = Some(AtRest {
            core: Box::new(plan.clone()),
            boundary,
            origin,
            grid,
            region,
            lean,
            clip,
            handed,
        });
        self.event("gpu_at_rest", || {
            json!({"boundary": version, "lean": lean, "region": region.map(|rect| [rect.x0, rect.y0,
                rect.x0 + rect.width, rect.y0 + rect.height])})
        });
    }

    /// After every message: the picture at rest's view plan carries the clipping overlay's marks
    /// shown now, converted again when they change, as a gesture's plans are planned with them.
    pub(crate) fn gpu_mark_at_rest(&mut self) {
        let clip = super::gpu_settle::clip_flags(&self.session.workspace);
        let Some(at_rest) = self.gpu.at_rest.take() else {
            return;
        };
        if at_rest.clip == clip {
            self.gpu.at_rest = Some(at_rest);
            return;
        }
        let AtRest {
            core,
            boundary,
            origin,
            grid,
            region,
            lean,
            ..
        } = at_rest;
        self.gpu_at_rest_over(&core, boundary, origin, grid, region, lean);
    }

    /// Whether the photograph is the committed stack at rest, which the GPU draws in place of its
    /// frame — Compare's Before side among them: the gate lets the GPU stage draw, no gesture's
    /// draft is open or its plan still drawn, no crop draft is shown, and no evidence hook hands a
    /// plan of its own.
    pub(crate) fn gpu_at_rest(&self) -> bool {
        self.gpu_rest_drawable() && self.core_gesture().is_none() && self.gpu.drag.is_none()
    }

    /// Whether the committed stack's picture at rest — its view plan and its tiles, handed as at
    /// rest — is the photograph on screen: at rest, or through a gesture's tick whose frame is the
    /// committed stack's ([`Self::gpu_rest_holds_tick`]).
    fn gpu_rest_shown(&self) -> bool {
        self.gpu_rest_drawable()
            && ((self.core_gesture().is_none() && self.gpu.drag.is_none())
                || self.gpu_rest_holds_tick())
    }

    /// Whether a gesture's tick holds the committed stack's picture at rest on screen, as at rest:
    /// the gesture has no plan of its own for the surface to draw — before its first tick, or its
    /// newest tick held or rendered with none (`unchanged`, `boundary-pending`, a layer the GPU
    /// has no program for, …) — its own last plan is not the GPU frame on screen, no frame of its
    /// draft is presented, and the picture at rest is drawn over the boundary the drag holds, if it
    /// holds one, so the slot keeps it. Such a tick's frame on screen is the committed stack's: the
    /// GPU's picture of it stays, never the CPU frame behind it, which for a stack the GPU
    /// presented is an earlier stack's, an open's empty frame or its instant preview.
    fn gpu_rest_holds_tick(&self) -> bool {
        let Some(drag) = &self.gpu.drag else {
            return self.core_gesture().is_some();
        };
        drag.surface.is_none()
            && self.presentation.displayed_draft_id.as_ref() != Some(&drag.draft)
            && !self.gpu_standby_shown()
            && match (&drag.held, &self.gpu.at_rest) {
                (Some(held), Some(at_rest)) => {
                    held.boundary.version() == at_rest.boundary.version()
                }
                _ => true,
            }
    }

    /// Whether the GPU frame on screen is the drag's standby plan's: its own last plan, which the
    /// surface drew before the newest tick, which has none of its own. That frame stays drawn,
    /// unheld, until a frame of the draft as new replaces it ([`Self::gpu_held`]).
    fn gpu_standby_shown(&self) -> bool {
        let Some(standby) = self.gpu.standby() else {
            return false;
        };
        let report = self.surface_report();
        report.evaluated == Some(standby.change.serial)
            && report.drawn == Some((standby.plan.boundary.version(), standby.revision))
    }

    /// Whether the committed stack's picture at rest stands in for the photograph's frame under a
    /// gesture's frames, open or released and still drawn, that the picture at rest does not hold
    /// ([`Self::gpu_rest_holds_tick`]): the GPU presents the content on screen, so the CPU frame
    /// behind its picture is an earlier stack's, and no comparison is shown. A tick the surface
    /// does not draw — its plan's boundary or source still uploading, its sequence compiling over
    /// another boundary, a fallback that lets its slot go — then shows the committed stack's
    /// picture, never that frame.
    fn gpu_rest_stands_in(&self) -> bool {
        (self.core_gesture().is_some() || self.gpu.drag.is_some())
            && !self.gpu_rest_holds_tick()
            && self.presentation.frame_behind()
            && self.presentation.compare_after.is_none()
    }

    /// Whether the surface has drawn the picture at rest of `version` whole, its last tile in and
    /// no fallback: what it may be handed as in motion, where no tile is drawn.
    fn gpu_rest_drawn_whole(&self, version: u64) -> bool {
        #[cfg(test)]
        if let Some(done) = self.gpu.rest_done {
            return done == version;
        }
        luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE)
            .gpu_rest
            .is_some_and(|figures| {
                figures.version == version && figures.done && figures.fallback.is_none()
            })
    }

    /// Whether the picture at rest handed to the surface stands in for the photograph's frame, an
    /// earlier stack's, under a gesture's frames ([`Self::gpu_rest_stands_in`]): a whole frame draws
    /// it wherever no plan's output is drawn, and a percentage view draws its backdrop in place of
    /// that frame wherever its region's frame is not.
    pub(crate) fn gpu_rest_under(&self) -> bool {
        self.gpu_rest_stands_in()
            && matches!(
                self.rest_presentation(),
                Some(RestPresentation::StandIn(_) | RestPresentation::Backdrop(_))
            )
    }

    /// Whether the GPU may draw the committed stack's picture at rest at all: the gate lets the GPU
    /// stage draw, no crop draft is shown, and no evidence hook hands a plan of its own.
    fn gpu_rest_drawable(&self) -> bool {
        #[cfg(test)]
        if self.gpu.rest_off {
            return false;
        }
        self.gpu_preview_allowed().is_ok()
            && !self.drafting()
            && self
                .evidence
                .as_ref()
                .is_none_or(|evidence| evidence.gpu_identity.is_none())
    }

    /// The committed stack's view plan the surface draws at rest ([`AtRest`]), and through a
    /// gesture's tick that holds it ([`Self::gpu_rest_holds_tick`]), where the view shows it: its
    /// whole frame at Fit and below 100%, its region at 100% and above while that region holds the
    /// view.
    pub(crate) fn gpu_rest_plan(
        &self,
    ) -> Option<(&luxforge_gpu::GpuPlan, luxforge_gpu::GpuChange)> {
        if !self.gpu_rest_shown() {
            return None;
        }
        let at_rest = self.gpu.at_rest.as_ref()?;
        self.gpu_plan_shown(&at_rest.handed.plan)
            .then_some((&at_rest.handed.plan, at_rest.handed.change))
    }

    /// Whether the picture at rest in tiles handed to the surface has not been drawn whole yet:
    /// while it is still to land, the photograph is marked rendering.
    pub(crate) fn gpu_rest_landing(&self) -> bool {
        let Some(RestPresentation::Picture(rest)) = self.rest_presentation() else {
            return false;
        };
        let drawn = luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE);
        drawn.drawn_rest != Some(rest.version)
            && !drawn.gpu_rest.is_some_and(|figures| {
                figures.version == rest.version && figures.fallback.is_some()
            })
    }

    /// The displayed stack's picture at rest in tiles, from its job: held for the surfaces to draw
    /// ([`luxforge_gpu::GpuRest`]), under a new version unless they are the tiles held. `None` lets the
    /// one held go: a view that draws the stack at its own size or larger, or tiles the GPU cannot
    /// draw. Nothing while the GPU stage is refused. At 100% and above (`region`), tiles held that
    /// differ only in their reduction — the same stack's picture at rest Fit reduced — are kept:
    /// their reduction serves as the backdrop of the view's region, with no tile drawn again.
    pub(crate) fn gpu_rest_from(
        &mut self,
        tiles: Option<Box<luxforge_core::RestTiles>>,
        region: bool,
    ) {
        if self.gpu_preview_allowed().is_err() {
            self.gpu.rest = None;
            return;
        }
        let Some(tiles) = tiles else {
            if let Some(held) = self.gpu.rest.take() {
                let version = held.versions.picture;
                self.event(
                    "gpu_rest_released",
                    || json!({"version": version, "why": "no-tiles"}),
                );
            }
            return;
        };
        let overview = tiles.overview.as_ref().and(self.overviews.sweep_version());
        // Tiles handed without a minimap overview keep held ones swept with one: the overview
        // is not swept again ([`super::overview`]). Tiles handed for a sweep the held ones were
        // not swept as are drawn again: the lifecycle let the earlier sweep's overview go.
        if self.gpu.rest.as_ref().is_some_and(|held| {
            (overview.is_none() || held.overview == overview)
                && (held.tiles == tiles
                    || (region
                        && held.tiles.reduction.is_some()
                        && same_tiles(&held.tiles, &tiles)
                        && (tiles.overview.is_none() || held.tiles.overview == tiles.overview)))
        }) {
            return;
        }
        self.gpu.rests += 2;
        self.gpu.rest = Some(HeldRest {
            tiles,
            versions: RestVersions {
                picture: self.gpu.rests - 1,
                counts: self.gpu.rests,
            },
            conversion: Conversion::Pending,
            wanted: false,
            overview,
            content: None,
            again: false,
        });
        self.gpu_convert_rest();
    }

    /// Draw a crop draft's input stage on the GPU: `tiles`, the layer prefix's picture at rest at
    /// the stage's display bounds, which the owner planned with the stage's job, over `source`,
    /// the job's prepared source, held for the surfaces. Whether the GPU takes it: not while the
    /// gate refuses the GPU stage, for tiles with no reduction, or for tiles a conversion refuses
    /// at once; the reference renders the stage then. `O(tiles × steps)`, no pixel.
    pub(crate) fn gpu_stage_from(
        &mut self,
        tiles: Box<luxforge_core::RestTiles>,
        source: &PreviewSource,
    ) -> bool {
        self.gpu_stage_end();
        if self.gpu_preview_allowed().is_err() || tiles.reduction.is_none() {
            return false;
        }
        self.gpu_hold_source(source);
        self.gpu.rests += 1;
        self.gpu.stage = Some(StageRest {
            tiles,
            version: self.gpu.rests,
            conversion: Conversion::Pending,
        });
        self.gpu_convert_stage();
        !matches!(self.gpu_stage_state(), StageState::Refused(_))
    }

    /// Let the crop stage drawn on the GPU go: its draft ended, or the reference draws the stage.
    pub(crate) fn gpu_stage_end(&mut self) {
        if let Some(stage) = self.gpu.stage.take() {
            let version = stage.version;
            self.event("gpu_stage_released", || json!({"version": version}));
        }
    }

    /// Convert the crop stage held for the surfaces, once its source and any lens warp's stage grid
    /// are held, as [`Self::gpu_convert_rest`] converts the photograph's.
    pub(crate) fn gpu_convert_stage(&mut self) {
        let gpu = &mut self.gpu;
        let Some(held) = gpu.stage.as_mut().filter(|held| held.conversion.pending()) else {
            return;
        };
        let detail = match rest_of(
            gpu.source.as_ref(),
            &mut gpu.versions,
            &mut gpu.grids,
            &held.tiles,
            held.version,
            None,
        ) {
            Ok(None) | Err("source-missing") => return,
            Ok(Some(converted)) => {
                let detail = json!({"version": held.version, "tiles": converted.tiles.len(),
                    "view": converted.reduction.as_ref().map(|reduction| [reduction.view.0,
                        reduction.view.1]),
                    "output": [held.tiles.output.width, held.tiles.output.height]});
                held.conversion = Conversion::Ready(converted);
                detail
            }
            Err(reason) => {
                held.conversion = Conversion::Refused(reason);
                json!({"version": held.version, "refused": reason})
            }
        };
        self.event("gpu_stage", || detail);
    }

    /// The crop stage the surfaces are handed to draw under the frame: none while the gate refuses
    /// the GPU stage.
    pub(crate) fn gpu_stage_handed(&self) -> Option<&luxforge_gpu::GpuRest> {
        self.gpu_preview_allowed().ok()?;
        self.gpu.stage.as_ref()?.conversion.ready()
    }

    /// Where the crop stage on the GPU has got to: what the conversion and the surface's last draw
    /// say of its version.
    pub(crate) fn gpu_stage_state(&self) -> StageState {
        let Some(stage) = &self.gpu.stage else {
            return StageState::None;
        };
        if let Some(reason) = stage.conversion.refusal() {
            return StageState::Refused(reason);
        }
        if let Err(reason) = self.gpu_preview_allowed() {
            return StageState::Refused(reason);
        }
        let drawn = luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE);
        if let Some(figures) = drawn
            .gpu_rest
            .filter(|figures| figures.version == stage.version)
            && let Some(fallback) = figures.fallback
        {
            return StageState::Refused(fallback.as_str());
        }
        if drawn.drawn_rest == Some(stage.version) {
            StageState::Drawn(stage.version)
        } else {
            StageState::Pending
        }
    }

    /// Convert the picture at rest held for the surfaces, once its source and any lens warp's
    /// stage grid are held: run when it is held, and after any message that may bring either.
    pub(crate) fn gpu_convert_rest(&mut self) {
        let gpu = &mut self.gpu;
        let Some(held) = gpu.rest.as_mut().filter(|held| held.conversion.pending()) else {
            return;
        };
        let detail = match rest_of(
            gpu.source.as_ref(),
            &mut gpu.versions,
            &mut gpu.grids,
            &held.tiles,
            held.versions.picture,
            held.overview,
        ) {
            Ok(None) => return,
            Ok(Some(converted)) => {
                let anchor = held.tiles.plan.anchor();
                let detail = json!({"version": held.versions.picture, "tiles": converted.tiles.len(),
                    "view": converted.reduction.as_ref().map(|reduction| [reduction.view.0,
                        reduction.view.1]),
                    "output": [held.tiles.output.width, held.tiles.output.height],
                    "side": held.tiles.tiles.first().map(|tile| tile.rect.width.max(tile.rect.height)),
                    "sweeps": converted.stages.as_ref().map_or(0, |stages| stages.sweeps.len()),
                    "light_sweeps": converted.light_sweeps.len(),
                    "anchor": anchor.multiple, "lead": anchor.lead});
                held.conversion = Conversion::Ready(RestVariants::new(converted, &held.versions));
                detail
            }
            // The source the tiles read is not held yet: tried again when it is.
            Err("source-missing") => return,
            Err(reason) => {
                held.conversion = Conversion::Refused(reason);
                json!({"version": held.versions.picture, "refused": reason})
            }
        };
        self.event("gpu_rest", || detail);
    }

    /// The picture at rest in tiles the surfaces are handed: the committed stack's, while no
    /// gesture's draft is open — a released gesture's last plan may still be drawn, beside which
    /// the tiles are drawn, to dissolve in over it — and no crop draft or clipping overlay is shown,
    /// the overlay's marks being the view plan's; Compare's Before side among them. None at 100%
    /// and above, where the tiles are the backdrop ([`Self::gpu_counts_handed`]), while the gate
    /// refuses the GPU stage or while an evidence hook hands a plan of its own. Through a gesture's
    /// frames, the picture drawn whole already while it stands in for an earlier stack's frame
    /// ([`Self::gpu_rest_under`]).
    pub(crate) fn gpu_rest_handed(&self) -> Option<&luxforge_gpu::GpuRest> {
        match self.rest_presentation()? {
            RestPresentation::Picture(picture) | RestPresentation::StandIn(picture) => {
                Some(picture)
            }
            RestPresentation::Counts(_) | RestPresentation::Backdrop(_) => None,
        }
    }

    /// The picture at rest's tiles where the picture itself is not handed: at 100% and above,
    /// reduced to the backdrop the percentage view's region is drawn over where it does not cover
    /// the view, and counted as they are drawn; elsewhere for their histogram and clipping counts
    /// alone while the counts of the content the GPU presents are still to come — at 100% and
    /// above for a stage the backdrop does not reduce, and while the clipping overlay's marks are
    /// the view plan's. None while a crop draft is open, the gate refuses the GPU stage or an
    /// evidence hook hands a plan of its own; while a gesture's draft is open, only a backdrop
    /// the surface has drawn whole already, so no tile is drawn in motion.
    pub(crate) fn gpu_counts_handed(&self) -> Option<&luxforge_gpu::GpuRest> {
        match self.rest_presentation()? {
            RestPresentation::Counts(counts) | RestPresentation::Backdrop(counts) => Some(counts),
            RestPresentation::Picture(_) | RestPresentation::StandIn(_) => None,
        }
    }

    /// One eligibility decision for the picture, the backdrop and the tiles for counts alone. A
    /// released gesture may still have its last plan on screen; an active gesture or crop draft
    /// owns it, keeping at most a picture or backdrop already drawn: the backdrop, and the picture
    /// where it stands in for an earlier stack's frame ([`Self::gpu_rest_stands_in`]). A gesture
    /// whose tick the picture at rest holds ([`Self::gpu_rest_holds_tick`]) is handed it as at
    /// rest.
    fn rest_presentation(&self) -> Option<RestPresentation<'_>> {
        self.gpu_preview_allowed().ok()?;
        #[cfg(test)]
        if self.gpu.rest_off {
            return None;
        }
        if self.drafting()
            || self
                .evidence
                .as_ref()
                .is_some_and(|evidence| evidence.gpu_identity.is_some())
        {
            return None;
        }
        // A tick the picture at rest holds keeps it as it is.
        let moving = self.core_gesture().is_some() && !self.gpu_rest_holds_tick();
        let held = self.gpu.rest.as_ref()?;
        let ready = held.conversion.ready()?;
        // In motion only once drawn whole: the gesture's ticks own the frames.
        let drawn = || self.gpu_rest_drawn_whole(ready.picture.version);
        // At 100% and above the view's region plan is the picture at rest, and the tiles' reduction
        // its backdrop; a comparison draws neither.
        let region = matches!(self.session.preview.view.zoom,
            luxforge_core::Zoom::Percent { value } if value >= 100.0);
        if region && self.presentation.compare_after.is_none() && ready.picture.reduction.is_some()
        {
            return (!moving || drawn()).then_some(RestPresentation::Backdrop(&ready.picture));
        }
        let picture = ready.picture.reduction.is_some()
            && !region
            && super::gpu_settle::clip_flags(&self.session.workspace).is_none();
        if picture && self.gpu_rest_stands_in() && drawn() {
            return Some(RestPresentation::StandIn(&ready.picture));
        }
        if moving {
            return None;
        }
        if picture {
            Some(RestPresentation::Picture(&ready.picture))
        } else if held.wanted
            || held
                .overview
                .is_some_and(|version| self.overviews.awaits(version))
        {
            // For their counts, or for the minimap overview swept beside them where no backdrop
            // is drawn.
            Some(RestPresentation::Counts(&ready.counts))
        } else {
            None
        }
    }

    /// Evidence: whether a picture at rest is held, and the content serial it was handed for.
    pub(crate) fn gpu_rest_held_content(&self) -> Option<Option<u64>> {
        self.gpu.rest.as_ref().map(|held| held.content)
    }

    /// Evidence: whether a picture at rest is held, and the overview version it is swept as.
    pub(crate) fn gpu_rest_held_overview(&self) -> Option<Option<u64>> {
        self.gpu.rest.as_ref().map(|held| held.overview)
    }

    /// The content serial whose committed job just handed the picture at rest held: what the
    /// minimap overview keys its sweep by.
    pub(crate) fn gpu_rest_content(&mut self, content: u64) {
        if let Some(held) = self.gpu.rest.as_mut() {
            held.content = Some(content);
        }
    }

    /// The key of the minimap overview the held picture at rest can be swept with: its content's,
    /// over its output stage, while its conversion is not refused.
    pub(crate) fn gpu_rest_overview_key(
        &self,
        asset: &luxforge_core::AssetId,
    ) -> Option<super::overview::OverviewKey> {
        let held = self.gpu.rest.as_ref()?;
        if held.conversion.refusal().is_some() {
            return None;
        }
        let content = self.overviews.content(held.content?)?.clone();
        let output = held.tiles.output;
        super::overview::key_of(
            asset,
            content,
            super::overview::OverviewStage {
                kind: super::overview::StageKind::Output,
                width: output.width,
                height: output.height,
            },
        )
    }

    /// Whether the picture at rest swept with overview `version` stopped with a fallback, or its
    /// conversion was refused.
    pub(crate) fn gpu_rest_overview_failed(&self, version: u64) -> bool {
        let Some(held) = self
            .gpu
            .rest
            .as_ref()
            .filter(|held| held.overview == Some(version))
        else {
            return false;
        };
        if held.conversion.refusal().is_some() {
            return true;
        }
        // A picture at rest stopped for a source the surface had let go is drawn again once the
        // source is handed back ([`Self::gpu_rest_again`]): only a second stop fails the overview.
        self.surface_rest().is_some_and(|figures| {
            (figures.version == held.versions.picture || figures.version == held.versions.counts)
                && figures.fallback.is_some_and(|fallback| {
                    held.again || fallback != SurfaceFallback::SourceMissing
                })
        })
    }

    /// What the photograph's surface says of the picture at rest it draws.
    fn surface_rest(&self) -> Option<luxforge_gpu::RestFigures> {
        #[cfg(test)]
        return self.gpu.rest_figures;
        #[cfg(not(test))]
        luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE).gpu_rest
    }

    /// A picture at rest the surface began while it held no source — its source let go by frames
    /// that did not draw the photograph, as Select's, and handed again only by the job that
    /// follows — stops with `source-missing`, and nothing would draw it after. Once the source is
    /// handed again, or the surface holds it, the same tiles are drawn again under new versions,
    /// with the minimap overview and counts they were swept for; once, so a source the surface
    /// still cannot read leaves the stop standing. Run after every message; `O(1)` unless drawn
    /// again, then `O(tiles × steps)`, no pixel.
    pub(crate) fn gpu_rest_again(&mut self) {
        let Some(held) = self.gpu.rest.as_ref().filter(|held| !held.again) else {
            return;
        };
        let missing = self.surface_rest().is_some_and(|figures| {
            (figures.version == held.versions.picture || figures.version == held.versions.counts)
                && figures.fallback == Some(SurfaceFallback::SourceMissing)
        });
        if !missing {
            return;
        }
        let (surface, _) = self.surface_source();
        let handed = self
            .gpu
            .source
            .as_ref()
            .filter(|source| source.identity == held.tiles.source)
            .is_some_and(|source| {
                source.gpu.holds_pixels()
                    || surface.is_some_and(|figures| figures.version == source.gpu.version())
            });
        if !handed {
            return;
        }
        let stopped = held.versions.picture;
        let content = held.content;
        self.gpu.rests += 2;
        let versions = RestVersions {
            picture: self.gpu.rests - 1,
            counts: self.gpu.rests,
        };
        let (picture, counts) = (versions.picture, versions.counts);
        if let Some(held) = self.gpu.rest.as_mut() {
            held.versions = versions;
            held.conversion = Conversion::Pending;
            held.again = true;
        }
        self.event(
            "gpu_rest_again",
            || json!({"stopped": stopped, "version": picture, "why": "source-missing"}),
        );
        self.gpu_convert_rest();
        self.gpu_counts_reswept(content, [picture, counts]);
    }

    /// Sweep the held picture at rest again with the minimap overview `version` reduced beside it:
    /// one bounded sweep of the same tiles, the content's counts and backdrop drawn again with it.
    pub(crate) fn overview_sweep(&mut self, version: u64) {
        let Some(held) = self.gpu.rest.as_ref() else {
            self.overviews.sweep_lost(version);
            return;
        };
        let content = held.content;
        let tiles = held
            .tiles
            .clone()
            .with_overview(luxforge_core::OVERVIEW_BOUNDS);
        self.overviews.swept();
        self.gpu_rest_from(Some(tiles), true);
        // The same content's tiles, drawn again under new versions: its counts still to come are
        // theirs, since the tiles they were wanted under are drawn no more.
        if let Some(held) = self.gpu.rest.as_ref() {
            let versions = [held.versions.picture, held.versions.counts];
            self.gpu_counts_reswept(content, versions);
        }
        match self.gpu.rest.as_mut() {
            Some(held) if held.overview == Some(version) => {
                held.content = content;
                let picture = held.versions.picture;
                self.event(
                    "overview_sweep",
                    || json!({"version": version, "rest": picture}),
                );
            }
            _ => self.overviews.sweep_lost(version),
        }
    }

    /// Compare begins: the GPU picture of the stack on screen — its view plan and its picture at
    /// rest in tiles — is retained, to be drawn as Compare's After side, and the photograph's
    /// surface waits for the Before's own committed job to plan its own.
    /// The retained GPU picture covers the complete After view without a reference frame.
    pub(crate) fn gpu_compare_can_retain(&self) -> bool {
        let whole = match self.session.preview.view.zoom {
            luxforge_core::Zoom::Fit => true,
            luxforge_core::Zoom::Percent { value } => value < 100.0,
        };
        // Comparison owns another picture slot and Before may need another RAW development.
        // Reserve two more copies of the current charge plus staging headroom. A stack near
        // the shared budget keeps the reference After frame for allocation fallback.
        let figures = luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE);
        let headroom = figures
            .gpu_preview_in_use_bytes
            .saturating_mul(3)
            .saturating_add(64 << 20)
            <= self.gpu_budget();
        // The executor holds one prepared source. Before uses as-shot RAW gains; a changed
        // development needs the exact After raster, since its planes cannot stay resident
        // alongside Before's. Historical selections also keep the reference fallback.
        let shared_source = self.at_current()
            && self.document.state.as_ref().is_some_and(|state| {
                state
                    .asset
                    .source
                    .uses_original_development(&state.current_entry.snapshot.recipe)
                    .unwrap_or(false)
            });
        whole
            && headroom
            && shared_source
            && self.gpu_preview_allowed().is_ok()
            && super::gpu_settle::clip_flags(&self.session.workspace).is_none()
            && (self
                .gpu_rest_plan()
                .is_some_and(|(plan, _)| plan.region.is_none())
                || self.gpu_rest_handed().is_some())
    }

    pub(crate) fn gpu_compare_begin(&mut self) {
        if self.gpu.compare.is_some() {
            return;
        }
        // Only a shared source survives Before's preparation. Other comparisons already own
        // an exact After raster; drop their old GPU plans so exit prepares fresh resources.
        let shared_source = matches!(
            self.document.compare_return,
            Some(luxforge_core::HistorySelection::Current)
        ) && self.document.state.as_ref().is_some_and(|state| {
            state
                .asset
                .source
                .uses_original_development(&state.current_entry.snapshot.recipe)
                .unwrap_or(false)
        });
        let retained = Retained {
            source: self.gpu.source.clone().filter(|_| shared_source),
            at_rest: self.gpu.at_rest.take().filter(|_| shared_source),
            rest: self.gpu.rest.take().filter(|_| shared_source),
        };
        let detail = json!({
            "view_boundary": retained.at_rest.as_ref().map(|at_rest| at_rest.boundary.version()),
            "rest": retained.rest.as_ref().map(|rest| rest.versions.picture),
        });
        self.gpu.compare = Some(retained);
        self.event("gpu_compare_retained", || detail);
    }

    /// Compare ends: the stack it began over is on screen again, its retained GPU picture handed
    /// back to the photograph at once, which that stack's own job then plans again.
    pub(crate) fn gpu_compare_end(&mut self) {
        let Some(retained) = self.gpu.compare.take() else {
            return;
        };
        let detail = json!({
            "view_boundary": retained.at_rest.as_ref().map(|at_rest| at_rest.boundary.version()),
            "rest": retained.rest.as_ref().map(|rest| rest.versions.picture),
        });
        self.gpu.at_rest = retained.at_rest;
        self.gpu.rest = retained.rest;
        self.gpu.source = retained.source;
        self.event("gpu_compare_restored", || detail);
    }

    pub(crate) fn gpu_compare_source(&self) -> Option<&GpuSource> {
        self.gpu_preview_allowed().ok()?;
        self.gpu
            .compare
            .as_ref()?
            .source
            .as_ref()
            .map(|source| &source.gpu)
    }

    /// Compare's After side on the GPU: the retained view plan, with its serial, where the view
    /// draws it as a whole frame — at Fit and below 100% — and the retained picture at rest in
    /// tiles; nothing while the gate refuses the GPU stage, or no Compare runs.
    pub(crate) fn gpu_compare_after(
        &self,
    ) -> (
        Option<(&luxforge_gpu::GpuPlan, luxforge_gpu::GpuChange)>,
        Option<&luxforge_gpu::GpuRest>,
    ) {
        let Some(retained) = self
            .gpu
            .compare
            .as_ref()
            .filter(|_| self.presentation.compare_after.is_some())
            .filter(|_| self.gpu_preview_allowed().is_ok())
        else {
            return (None, None);
        };
        let whole = self
            .presentation
            .compare_after
            .as_ref()
            .is_some_and(|after| after.gpu_only)
            || match self.session.preview.view.zoom {
                luxforge_core::Zoom::Fit => true,
                luxforge_core::Zoom::Percent { value } => value < 100.0,
            };
        let plan = retained
            .at_rest
            .as_ref()
            .filter(|at_rest| whole && at_rest.handed.plan.region.is_none())
            .map(|at_rest| (&at_rest.handed.plan, at_rest.handed.change));
        let rest = retained
            .rest
            .as_ref()
            .filter(|_| whole && super::gpu_settle::clip_flags(&self.session.workspace).is_none())
            .and_then(|rest| rest.conversion.ready().map(|ready| &ready.picture))
            // Tiles with no reduction are the counts' alone: they draw no After side.
            .filter(|rest| rest.reduction.is_some());
        (plan, rest)
    }

    /// Whose picture of the displayed content the surface is handed to draw, as `preview_displayed`
    /// names it: `gpu` while a GPU picture stands in for the CPU's frame — the committed stack's
    /// view plan or its picture at rest in tiles, a gesture's plan drawn in place of its frame —
    /// and `reference` while the CPU's frame is the photograph.
    pub(crate) fn displayed_picture(&self) -> &'static str {
        let surfaces = self.surfaces();
        if (surfaces.gpu.is_some() && !surfaces.gpu_hold) || surfaces.gpu_rest.is_some() {
            "gpu"
        } else {
            "reference"
        }
    }

    /// After every message: the first draw of each picture at rest in tiles, as evidence records
    /// it, with the interface thread's time its tiles took.
    pub(crate) fn gpu_follow_rest_drawn(&mut self) {
        let Some(version) = self.gpu_rest_handed().map(|rest| rest.version) else {
            return;
        };
        if self.gpu.rest_drawn == Some(version) {
            return;
        }
        let drawn = luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE);
        if drawn.drawn_rest != Some(version) {
            return;
        }
        self.gpu.rest_drawn = Some(version);
        let figures = drawn.gpu_rest.filter(|figures| figures.version == version);
        // The open photograph's committed picture at rest, drawn by the GPU: a settled preview,
        // timed as the status bar's "GPU render" figure for its tiles.
        if let Some(figures) = figures {
            self.usage_preview_settled(
                luxforge_core::usage::Renderer::Gpu,
                figures.prepare_us as f64 / 1000.0,
            );
        }
        self.event("gpu_rest_drawn", || {
            json!({"version": version,
                "tiles": figures.map(|figures| figures.tiles),
                "prepare_ms": figures.map(|figures| figures.prepare_us as f64 / 1000.0),
                "attribution": figures.as_ref().map(rest_attribution),
                "dissolve": drawn.drawn_rest_dissolve.map(|dissolve| dissolve.from)})
        });
    }

    /// A committed stack's job carries the plans its gestures are likely to draw, the first `open`
    /// of them the open stack's and then the rest of the program set, and the light links the open
    /// stack's ticks compute: hand their sequences to the surface to compile, in that order, before
    /// a drag begins.
    pub(crate) fn gpu_warm_from(&mut self, warm: Option<&luxforge_core::GpuWarmList>) {
        let Some(warm) = warm else {
            return;
        };
        let plans = &warm.plans;
        // While a clipping overlay is shown the gestures' plans carry its marks.
        let clip = super::gpu_settle::clip_flags(&self.session.workspace);
        let mut open_sequences = 0;
        let mut sequences: Vec<(Vec<GpuStep>, luxforge_gpu::BoundaryFormat)> = Vec::new();
        for (index, plan) in plans.iter().enumerate() {
            if let Ok(steps) = gpu_plan::plan_steps(plan) {
                sequences.push((
                    super::gpu_settle::marked_steps(steps, plan, clip),
                    luxforge_core::BoundaryFormat::of(plan.linear),
                ));
            }
            if index < warm.open {
                open_sequences = sequences.len();
            }
        }
        // The light links the list warms, each writing the light plane its plans read.
        let lights: Vec<Vec<GpuStep>> = warm
            .lights
            .iter()
            .filter_map(|(k, light)| {
                let k = u32::try_from(*k).ok()?;
                gpu_plan::surface_light(light, k).ok()
            })
            .map(|light| light.steps)
            .collect();
        let same = self.gpu.warm.as_ref().is_some_and(|warm| {
            warm.sequences() == sequences.as_slice()
                && warm.lights() == lights.as_slice()
                && warm.open() == open_sequences
        });
        if same || sequences.is_empty() {
            return;
        }
        let version = self.gpu.warm.as_ref().map_or(1, |warm| warm.version() + 1);
        self.event("gpu_preview_warm", || {
            json!({"version": version, "sequences": sequences.len(),
                "open": open_sequences, "lights": lights.len()})
        });
        self.gpu.warm = Some(
            GpuWarm::new(version, sequences)
                .with_open(open_sequences)
                .with_lights(lights),
        );
    }

    /// What the next tick asks the owner to plan its GPU preview for: at Fit and below 100%, a
    /// whole frame at the job's bounds, which below 100% are the stage's displayed size and do not
    /// change with a pan; at 100% or more, the visible region of the output stage — or the region
    /// the open drag asked for at this zoom while it still holds the view, so a pan inside it keeps
    /// its boundary.
    pub(crate) fn gpu_ask(&self) -> GpuAsk {
        let value = match self.session.preview.view.zoom {
            luxforge_core::Zoom::Percent { value } if value >= 100.0 => value,
            luxforge_core::Zoom::Fit | luxforge_core::Zoom::Percent { .. } => return GpuAsk::Fit,
        };
        let Some(wanted) = self
            .presentation
            .dimensions
            .and_then(|stage| self.desired_view_for(stage))
        else {
            return GpuAsk::Off;
        };
        let asked = self
            .gpu
            .drag
            .as_ref()
            .filter(|drag| drag.ended.is_none() && drag.zoom == Some(value))
            .and_then(|drag| drag.wanted.as_ref())
            .and_then(|wanted| wanted.key.region())
            .filter(|rect| super::preview::contains_region(*rect, wanted));
        GpuAsk::Region(
            asked.unwrap_or(wanted),
            f64::from(value) / 100.0,
            self.gpu_reduce_after(),
        )
    }

    /// [`Self::gpu_ask`] for the open gesture's next tick: coarser than the view at Fit and below
    /// 100% once its drag has fallen behind.
    pub(crate) fn gpu_tick_ask(&mut self) -> GpuAsk {
        let ask = self.gpu_ask();
        let coarser = (ask == GpuAsk::Fit)
            .then(|| self.coarser_bounds())
            .flatten();
        if let Some(drag) = &mut self.gpu.drag {
            if coarser.is_some() && !drag.coarser {
                let detail = json!({"draft_id": drag.draft.as_str(), "times": COARSER});
                drag.coarser = true;
                self.event("gpu_preview_coarser", || detail);
            } else {
                drag.coarser = coarser.is_some();
            }
        }
        coarser.map_or(ask, GpuAsk::Coarser)
    }

    /// Whether the open drag's latest tick was planned coarser than the view, so its job's bounds
    /// are not the view's.
    pub(crate) fn gpu_tick_coarser(&self) -> bool {
        self.gpu.drag.as_ref().is_some_and(|drag| drag.coarser)
    }

    /// The bounds the open drag's next tick is planned at once it has fallen behind: the view's,
    /// [`COARSER`] times shorter a side.
    fn coarser_bounds(&self) -> Option<luxforge_core::ProxyBounds> {
        let drag = self.gpu.drag.as_ref()?;
        let open = self.session.draft.as_ref()?;
        if COARSER < 2 || !drag.pace.behind || drag.ended.is_some() || drag.draft != open.draft_id {
            return None;
        }
        let bounds = self.proxy_bounds()?;
        Some(luxforge_core::ProxyBounds {
            width: (bounds.width / COARSER).max(1),
            height: (bounds.height / COARSER).max(1),
        })
    }

    /// What a region's own figures pass before the owner plans its draft at the reduced stage of
    /// the view's area too: the core's figure, or a test's.
    fn gpu_reduce_after(&self) -> u64 {
        #[cfg(test)]
        if let Some(bytes) = self.gpu.reduce_after {
            return bytes;
        }
        luxforge_core::REDUCED_AFTER_BYTES
    }

    /// Whether the open gesture's GPU frame is the view's motion frame: the surface draws its plan
    /// of a region holding `wanted`, not held behind a CPU frame, and has evaluated it.
    pub(crate) fn gpu_draws_view(&self, wanted: Region) -> bool {
        let Some((plan, _)) = self.gesture_gpu_plan() else {
            return false;
        };
        plan.region.is_some_and(|region| holds_view(region, wanted))
            && !self.gpu_held()
            && self.surface_report().ready_boundary == Some(plan.boundary.version())
    }

    /// The open gesture's converted plan and the draft revision it draws, where the surface runs
    /// it, with no comparison on screen: a whole frame's plan at Fit and below 100%, and at 100% or
    /// more a region's while its region holds the view.
    pub(crate) fn gesture_gpu_plan(&self) -> Option<(&luxforge_gpu::GpuPlan, u64)> {
        if self.presentation.compare_after.is_some() {
            return None;
        }
        let (plan, revision) = self.gpu.surface_plan()?;
        if !self.gpu_plan_shown(plan) {
            return None;
        }
        // Between drafts the resident boundary's last plan is held behind the CPU frame, which
        // keeps the surface's slot for the next draft.
        if self.gpu.resident_plan() {
            return Some((plan, revision));
        }
        // An open draft that another client's commit conflicted, or that was reapplied over a
        // newer entry and whose first tick there has not answered yet, draws none of its plans:
        // each was planned over the entry before, which is no longer the photograph. The frame is
        // the CPU's until a tick plans over the current entry.
        let drag = self.gpu.drag.as_ref()?;
        if let Some(gesture) = self.core_gesture()
            && gesture.draft.draft_id == drag.draft
            && (gesture.draft.conflicted || Some(gesture.draft.base_revision) != drag.base)
        {
            return None;
        }
        self.gpu.surface_plan()
    }

    /// Whether the view shows what `plan` draws: at Fit and below 100% a whole frame's, the view
    /// drawing its photograph's frame alone as Fit does; at 100% and above a region's while that
    /// region holds the view. Over a stack the GPU presented with no CPU frame, the plan it has is
    /// shown at 100% and above while the view's region is planned — a pan's region, or the whole
    /// frame's plan a zoom from Fit leaves: it is the only picture of that stack, and the frame
    /// under it an earlier stack's.
    fn gpu_plan_shown(&self, plan: &luxforge_gpu::GpuPlan) -> bool {
        let presented =
            self.presentation.gpu_presented == Some(self.presentation.presented_content);
        match (&self.session.preview.view.zoom, plan.region) {
            (luxforge_core::Zoom::Fit, None) => true,
            (luxforge_core::Zoom::Percent { value }, None) if *value < 100.0 => true,
            (luxforge_core::Zoom::Percent { .. }, None) => presented,
            (luxforge_core::Zoom::Percent { value }, Some(region)) if *value >= 100.0 => self
                .presentation
                .dimensions
                .filter(|stage| *stage == region.full_stage)
                .and_then(|stage| self.desired_view_for(stage))
                .is_some_and(|wanted| presented || holds_view(region, wanted)),
            _ => false,
        }
    }

    /// Why the desktop hands the surface no plan for the open gesture's newest tick, or why that
    /// tick took the CPU path: the GPU stage refused, the plan's reason, a boundary not yet held, the
    /// converter's reason or the surface's fallback.
    pub(crate) fn gpu_plan_fallback(&self) -> Option<String> {
        self.gpu_cpu_reason().map(|reason| reason.code.to_owned())
    }

    /// [`Self::gpu_plan_fallback`] with what the status bar's notice is derived from
    /// ([`CpuReason::notice`]): the layer the reason names, and how long the ticks that named
    /// `compiling` have done so. The open gesture's, kept until its drag is released, which is when
    /// its settle ends: the frame replacing the drafted one is presented, or nothing more is coming
    /// (`after_message`).
    pub(crate) fn gpu_cpu_reason(&self) -> Option<CpuReason<'_>> {
        if let Err(code) = self.gpu_preview_allowed() {
            return Some(CpuReason {
                code,
                layer: None,
                compiling_for: None,
            });
        }
        let drag = self.gpu.drag.as_ref()?;
        Some(CpuReason {
            code: drag.reason.as_deref()?,
            layer: drag.layer.as_deref(),
            compiling_for: drag.compiling.map(|run| run.lasted),
        })
    }

    /// Whether the surface holds the drawn plan behind the CPU frame: the CPU frame of the drawn
    /// revision, or a newer one, is presented, and it is the reference.
    pub(crate) fn gpu_held(&self) -> bool {
        let Some((_, revision)) = self.gpu.surface_plan() else {
            return false;
        };
        // The resident boundary's plan is held: between drafts the CPU frame is drawn. A drag's own
        // last plan, the GPU frame on screen when its newest tick has none of its own, stays drawn
        // as its plan would until a CPU frame of the draft as new is presented.
        if self.gpu.resident_plan() && !self.gpu_standby_shown() {
            return true;
        }
        let draft = self.gpu.drag.as_ref().map(|drag| &drag.draft);
        self.presentation.displayed_draft_id.as_ref() == draft
            && self
                .presentation
                .displayed_draft_revision
                .is_some_and(|displayed| displayed >= revision)
    }

    /// Let go of everything the desktop holds of the photograph on the GPU while no surface draws
    /// it: its source, the boundary kept between drafts, the picture at rest's plan and tiles, a
    /// window of a paged source and Compare's retained picture. The surfaces are handed none of
    /// them, so the pipeline retires their textures, and the next job of the photograph hands its
    /// source again ([`Self::gpu_hold_source`]). Each is logged with `why`.
    pub(crate) fn gpu_release_photo(&mut self, why: &'static str) {
        self.gpu_release_resident_boundary(why);
        self.gpu.at_rest = None;
        self.gpu.compare = None;
        self.gpu.windows.clear();
        self.gpu.window_rest = None;
        self.gpu.counts = None;
        self.gpu.rest_planned_at = None;
        self.gpu.rest_compiling_since = None;
        if let Some(rest) = self.gpu.rest.take() {
            let version = rest.versions.picture;
            self.event(
                "gpu_rest_released",
                || json!({"version": version, "why": why}),
            );
        }
        if let Some(source) = self.gpu.source.take() {
            let version = source.gpu.version();
            let bytes = source.gpu.bytes();
            self.event(
                "gpu_source_released",
                || json!({"version": version, "bytes": bytes, "why": why}),
            );
        }
    }

    /// Let go of the boundary kept on the GPU between drafts, which the next draft derives again.
    pub(crate) fn gpu_release_resident_boundary(&mut self, why: &'static str) {
        if let Some(resident) = self.gpu.resident.take() {
            let version = resident.held.boundary.version();
            self.log_release(version, why);
        }
    }

    /// The evidence of a boundary let go.
    fn log_release(&self, version: u64, why: &str) {
        self.event(
            "gpu_boundary_released",
            || json!({"version": version, "why": why}),
        );
    }
}

/// After every message: a draft that ended keeps its drawn plan until the frame that replaces it
/// is presented, or until nothing more is coming, and then hands its boundary to the resident slot
/// the next draft starts from; a resident boundary of another photograph is let go.
pub(super) fn after_message(editor: &mut Editor, _: &super::Before) -> iced::Task<super::Message> {
    editor.gpu_release_source_pixels();
    let asset = editor
        .document
        .state
        .as_ref()
        .map(|state| state.asset.id.clone());
    if let Some(resident) = editor
        .gpu
        .resident
        .take_if(|resident| resident.asset != asset)
    {
        let version = resident.held.boundary.version();
        editor.event(
            "gpu_boundary_released",
            || json!({"version": version, "why": "asset-changed"}),
        );
    }
    // The source of another photograph, or of none, is let go with it: the surfaces are handed
    // none, and the pipeline lets its textures go; so is the picture at rest drawn from it, its
    // view plan and its tiles.
    if let Some(source) = editor.gpu.source.take_if(|source| source.asset != asset) {
        editor.gpu.at_rest = None;
        editor.gpu.compare = None;
        let version = source.gpu.version();
        editor.event(
            "gpu_source_released",
            || json!({"version": version, "why": "asset-changed"}),
        );
        if let Some(rest) = editor.gpu.rest.take() {
            let version = rest.versions.picture;
            editor.event(
                "gpu_rest_released",
                || json!({"version": version, "why": "asset-changed"}),
            );
        }
    }
    release_ended_drag(editor, asset);
    // With the GPU stage refused the reference renderer's frames are the photograph: no
    // view plan or tiles are kept to be drawn at rest once it is back, before a committed job
    // plans them for the stack on screen then.
    if editor.gpu_preview_allowed().is_err() {
        editor.gpu.at_rest = None;
        editor.gpu.rest = None;
        editor.gpu.compare = None;
    }
    editor.gpu_rest_again();
    editor.gpu_mark_at_rest();
    editor.gpu_follow_rest_drawn();
    editor.gpu_follow_warm_up();
    let probe = editor.gpu_view_probe();
    iced::Task::batch([editor.gpu_compute_grids(), probe])
}

/// A draft that ended keeps its drawn plan until the frame that replaces it is presented, or
/// until nothing more is coming, and then hands its boundary to the resident slot the next draft
/// starts from.
fn release_ended_drag(editor: &mut Editor, asset: Option<luxforge_core::AssetId>) {
    let open = editor
        .core_gesture()
        .map(|gesture| gesture.draft.draft_id.clone());
    let presented = editor.presentation.presented_generation;
    let idle = !editor.presentation.queue.is_busy() && !editor.presentation.queue.ready();
    let Some(drag) = &mut editor.gpu.drag else {
        return;
    };
    if open.as_ref() == Some(&drag.draft) {
        return;
    }
    let ended = *drag.ended.get_or_insert(presented);
    if presented > ended || idle {
        let Some(drag) = editor.gpu.drag.take() else {
            return;
        };
        match drag.held {
            // The boundary stays on the GPU for the next draft, behind the CPU frame.
            Some(held) => {
                let version = held.boundary.version();
                editor.gpu.resident = Some(Resident {
                    held,
                    plan: drag.surface.or(drag.standby),
                    asset,
                });
                editor.event(
                    "gpu_boundary_resident",
                    || json!({"version": version, "why": "draft-ended"}),
                );
            }
            None => editor.event(
                "gpu_boundary_released",
                || json!({"version": null, "why": "draft-ended"}),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_core::{
        BASIC_EFFECT, GpuAnswer, GpuPlanRequest, Layer, ModuleRegistry, Recipe, Stage,
    };

    /// A drag is behind after two slow passes running or one very slow one, whatever its first
    /// pass took; a pass reported again is not a second one, and a quick one ends the run.
    #[test]
    fn a_drag_falls_behind_on_what_its_own_later_passes_took() {
        let looked = |after: Option<(u64, u64)>, passes: &[(u64, u64)]| {
            let mut pace = Pace::after(after);
            for pass in passes {
                pace.look(Some(*pass));
            }
            pace.behind
        };
        let slow = BEHIND.as_micros() as u64;
        let far = FAR_BEHIND.as_micros() as u64;
        assert!(!looked(Some((4, far)), &[(4, far), (5, far)]), "its first");
        assert!(!looked(None, &[(1, far), (2, slow), (2, slow)]), "one slow");
        assert!(!looked(None, &[(1, 9), (2, slow), (3, 9), (4, slow)]));
        assert!(looked(None, &[(1, 9), (2, slow), (3, slow)]));
        assert!(looked(None, &[(1, 9), (2, far)]));
        assert!(
            looked(None, &[(1, 9), (2, far), (3, 9), (4, 9)]),
            "for good"
        );
    }

    /// A plan's change is measured from an earlier one only in the same context: over another
    /// boundary, or with other clipping marks, it changes anywhere, however its operations compare.
    #[test]
    fn a_change_is_measured_only_over_the_same_boundary_and_marks() {
        let recipe = Recipe {
            layers: vec![Layer::new(BASIC_EFFECT, json!({"exposure": 0.5}))],
            ..Recipe::default()
        };
        let side = Stage {
            width: 64,
            height: 64,
        };
        let request = GpuPlanRequest::fit(0, side, side);
        let GpuAnswer::Plan(core) =
            luxforge_core::gpu_plan(&ModuleRegistry::builtin(), &recipe, request)
                .expect("the stack compiles")
        else {
            panic!("a plan");
        };
        let over = |version: u64| {
            let boundary = GpuBoundary::from_linear(
                luxforge_gpu::BoundaryFormat::Half,
                64,
                64,
                version,
                std::iter::repeat_n([0.25, 0.5, 0.75, 1.0], 64 * 64),
            )
            .expect("a whole boundary");
            gpu_plan::surface_plan(&core, boundary).expect("a runnable plan")
        };
        let marked = |version: u64, flags: [bool; 2]| {
            super::super::gpu_settle::marked(over(version), &core, Some(flags))
        };
        let mut stamps = Stamps::default();
        let first = stamps.hand(over(1), 0, &core, None).change;
        assert_eq!(first.since, None, "nothing evaluated yet");
        let same = stamps.hand(over(1), 0, &core, Some(first.serial)).change;
        assert_eq!(same.since, Some((first.serial, [0; 4])));
        let other = stamps.hand(over(2), 0, &core, Some(same.serial)).change;
        assert_eq!(other.since, None, "another boundary");
        let shadows = stamps
            .hand(marked(2, [true, false]), 0, &core, Some(other.serial))
            .change;
        assert_eq!(shadows.since, None, "marks shown");
        let both = stamps
            .hand(marked(2, [true, true]), 0, &core, Some(shadows.serial))
            .change;
        assert_eq!(both.since, None, "other marks");
        let again = stamps
            .hand(marked(2, [true, true]), 0, &core, Some(both.serial))
            .change;
        assert_eq!(again.since, Some((both.serial, [0; 4])), "the same marks");
    }
}
