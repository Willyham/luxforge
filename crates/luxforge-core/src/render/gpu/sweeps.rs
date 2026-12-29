//! Staged sweeps (`docs/design/gpu-first.md`, "Staged sweeps"): a stack whose spatial layers
//! together reach far is drawn in sweeps, each sweep a run of its links over tiles of the stage it
//! writes, so a tile's window carries only its own sweep's halos and leads rather than every
//! layer's. Planned here, with no pixel read and nothing that names a GPU crate; the photo surface
//! and the tile runner draw them.
//!
//! - **Grouping.** The plan's spatial operations, each with the colour operations after it, are
//!   grouped in order. A sweep ends before a spatial operation only where the halos and leads of
//!   the operations already in it pass [`SWEEP_SPLIT_REACH`]: Detail rides with the Presence layer
//!   after it, and a stack whose one large reach is its last link is drawn chained, as before. The
//!   first sweep also runs the content operations before the first spatial one, the last the
//!   geometry tail and the output operations after the last.
//! - **Staged lights.** An operation reading a light whose input is the spatial operations before
//!   it ([`super::GpuLightInput::Stage`], Dehaze behind Clarity or Detail) always starts a sweep,
//!   whatever the reach, so the stage texture that sweep reads holds the light's exact input; the
//!   sweep before it covers the whole content stage, and the light is reduced from the texture
//!   before the reading sweep's first tile ([`GpuSweep::lights`]).
//! - **Stage textures.** Every sweep but the last writes its tiles' rectangles of its last link's
//!   output, the content stage in the boundary's format, into a stage texture the size of the
//!   content stage; the next sweep cuts its windows from it. At most [`SWEEP_STAGE_TEXTURES`] are
//!   held, used in turn, each charged before it is created.
//! - **Windows.** A sweep's tile reads the window its own links need of the stage before them
//!   ([`WindowPlan::gpu_window_between`]), anchored to its own links ([`anchor_of`]), so every
//!   texel a sweep writes is the whole stage's, bit for bit, whatever tile wrote it, and the last
//!   sweep's codes are the chained tiles' own. A sweep before the last covers the bounding box of
//!   every window the sweep after it reads.
//! - **Masked sweeps.** A sweep between the first and the last whose every operation is masked
//!   gives what it reads, bit for bit, outside its masks' bounds, so its tiles cover only those and
//!   the rest is copied from the stage texture it reads into the one it writes
//!   ([`GpuSweep::carries`], [`drawn_over`]).
//! - **Sides.** Each sweep takes the longest side whose every tile's slot ([`super::preview`]'s
//!   `links_bytes`) and light links fit the budget beside the stage textures and whose window
//!   carries at most [`super::REST_TILE_WORK`]. A stack one of whose sweeps fits no side is drawn
//!   chained, and the figures say why ([`Chained`]).
use super::{
    GpuAnchor, GpuPlan, REST_TILE_WORK, RestTile, anchored,
    plan::anchor_of,
    preview::{Links, lights_bytes, links_bytes},
};
use crate::{
    BoundaryFormat,
    modules::{Region, Stage},
    render::{Compiled, compiled::Entry, window::WindowPlan},
};
use std::ops::Range;

/// The halos and leads, in pixels of the content stage, that the spatial operations already in a
/// sweep may carry before the next spatial operation starts a sweep of its own.
pub const SWEEP_SPLIT_REACH: u32 = 64;

/// The most stage textures a staged stack holds at once, used in turn: a sweep reads the one the
/// sweep before it wrote and writes the other.
pub const SWEEP_STAGE_TEXTURES: u32 = 2;

/// The longest side a stage texture holds: two of the device's 8,192-texel textures, as the photo
/// surface's and the tile worker's stage holders tile it (`luxforge_gpu`'s `STAGE_SIDE`). A
/// content stage past it, a paged derived source's level 0, takes no staged sweep.
pub(crate) const SWEEP_STAGE_SIDE_LIMIT: u32 = 2 * 8192;

/// How a stack's tiles are drawn: in staged sweeps, or chained, every tile running every link,
/// and why.
#[derive(Clone, Debug, PartialEq)]
pub enum GpuStaging {
    Staged(Box<GpuSweeps>),
    Chained(Chained),
}

impl GpuStaging {
    /// The sweeps, when the stack is staged.
    pub fn sweeps(&self) -> Option<&GpuSweeps> {
        match self {
            Self::Staged(sweeps) => Some(sweeps),
            Self::Chained(_) => None,
        }
    }
}

/// Why a stack is drawn chained rather than in staged sweeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chained {
    /// Its links make one sweep: no spatial operation's reach before another passes
    /// [`SWEEP_SPLIT_REACH`].
    OneSweep,
    /// A sweep fits no side: what its smallest tile's slot, light links and the stage textures
    /// take together, and the budget.
    OverBudget { needed: u64, budget: u64 },
    /// The compilation's spatial boundaries are not the plan's, or a sweep's window cannot be cut.
    Unplannable(String),
}

/// A stack's staged sweeps over its content stage ([`GpuStaging::Staged`]).
#[derive(Clone, Debug, PartialEq)]
pub struct GpuSweeps {
    /// The sweeps in the order they are drawn, at least two: every one but the last writes a stage
    /// texture, and the last the stack's output, its tiles the picture's or the stream's own.
    pub sweeps: Vec<GpuSweep>,
    /// The content stage every stage texture holds: the plan's boundary stage.
    pub stage: Stage,
    /// How a stage texture's texels are held: as the boundary's and a chain's intermediates are,
    /// half floats on the byte path and `f32` on the linear path.
    pub format: BoundaryFormat,
    /// How many stage textures are held: one for two sweeps, [`SWEEP_STAGE_TEXTURES`] for more.
    pub textures: u32,
    /// What one stage texture takes: the content stage's texels in `format`.
    pub texture_bytes: u64,
}

impl GpuSweeps {
    /// What the stage textures take together.
    pub fn stage_bytes(&self) -> u64 {
        u64::from(self.textures) * self.texture_bytes
    }

    /// The largest a sweep's slot and its light links take beside the stage textures.
    pub fn slot_bytes(&self) -> u64 {
        self.sweeps
            .iter()
            .map(|sweep| sweep.slot_bytes)
            .max()
            .unwrap_or(0)
    }
}

/// One sweep of a staged stack.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuSweep {
    /// The plan's spatial operations it runs, `plan.spatial[spatial]`, each with the colour
    /// operations after it.
    pub spatial: Range<usize>,
    /// It runs the content operations before the first spatial operation, and reads the source.
    pub first: bool,
    /// It runs the geometry tail and the output operations, and writes the stack's output.
    pub last: bool,
    /// Where its windows start: its own spatial operations' anchor.
    pub anchor: GpuAnchor,
    /// The halos and leads its spatial operations carry, in pixels of the content stage.
    pub reach: u32,
    /// The stage texture it cuts its windows from; `None` for the first, which cuts them from the
    /// source.
    pub reads: Option<u32>,
    /// What that stage texture holds, the layers before its first operation over the source: the
    /// same for two stacks that differ only after it, so the texture one wrote serves the other.
    /// `None` for the first sweep, and for a stream's.
    pub input: Option<String>,
    /// The stage texture it copies its tiles' rectangles of its last link's output into; `None`
    /// for the last, whose tiles are the output's.
    pub writes: Option<u32>,
    /// The rectangle of the stage texture it reads that is copied into the one it writes before its
    /// first tile's own, all it covers, where its tiles draw only a part of that: a masked sweep's.
    /// `None` for a sweep whose tiles cover it all.
    pub carries: Option<Region>,
    /// The rectangle it writes, its tiles' and what it carries: of the content stage for every sweep but the last, the
    /// bounding box of what the sweep after it reads; of the output stage for the last.
    pub covers: Region,
    /// Its tiles' side.
    pub side: u32,
    /// Its tiles, each its rectangle of the stage it writes and the window it reads of the stage
    /// before it, anchored.
    pub tiles: Vec<RestTile>,
    /// What its middle tile's slot and its light links take by the plan's own figures.
    pub slot_bytes: u64,
    /// The plan's lights, `k` of [`GpuPlan::lights`], whose input is the stage texture it reads
    /// ([`super::GpuLightInput::Stage`]): each reduced from the whole texture before its first
    /// tile, which its first operation reads. Empty for a sweep whose lights, if any, are over the
    /// source.
    pub lights: Vec<usize>,
}

/// What one spatial operation carries into a window: its summed halo and the larger of its
/// anchor's leads, in pixels of its stage. A repair carries nothing: it holds its read set in an
/// atlas of its own ([`super::repair::GpuReadAtlas`]), so its sources grow no window.
fn reach(spatial: &super::GpuSpatial) -> u32 {
    if spatial.repair.is_some() {
        return 0;
    }
    let lead = anchor_of(std::slice::from_ref(spatial)).lead;
    spatial.halos.iter().sum::<u32>() + lead.0.max(lead.1)
}

/// The staged lights operation `spatial` of `plan` reads ([`super::GpuLightInput::Stage`]): their
/// places among the plan's lights.
fn staged_lights<'a>(
    plan: &'a GpuPlan,
    spatial: &'a [super::GpuSpatial],
) -> impl Iterator<Item = usize> + 'a {
    spatial.iter().filter_map(|operation| {
        operation.light?;
        plan.light_of(operation.layer)
            .filter(|k| plan.lights[*k].staged())
    })
}

/// `plan`'s spatial operations grouped into sweeps, in order: a sweep ends before an operation
/// where the reach of those already in it passes [`SWEEP_SPLIT_REACH`], and before every operation
/// reading a staged light. One range, `0..0`, for a plan with none. `O(passes)`.
pub(crate) fn sweep_ranges(plan: &GpuPlan) -> Vec<Range<usize>> {
    ranges_of(plan, true)
}

/// `plan`'s spatial operations grouped into sweeps, split before every operation reading a staged
/// light and, `by_reach`, where the reach already in a sweep passes [`SWEEP_SPLIT_REACH`].
fn ranges_of(plan: &GpuPlan, by_reach: bool) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let (mut start, mut carried) = (0, 0);
    for (index, spatial) in plan.spatial.iter().enumerate() {
        let staged = staged_lights(plan, std::slice::from_ref(spatial))
            .next()
            .is_some();
        if index > start && ((by_reach && carried > SWEEP_SPLIT_REACH) || staged) {
            ranges.push(start..index);
            (start, carried) = (index, 0);
        }
        carried += reach(spatial);
    }
    ranges.push(start..plan.spatial.len());
    ranges
}

/// The order a sweep's tiles are drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TileOrder {
    /// By slot shape, row by row within a shape: a picture at rest's.
    ByShape,
    /// Row by row from the covered rectangle's origin: a stream's, whose bands are its rows.
    Rows,
}

/// What a staged plan is planned with.
pub(crate) struct SweepRequest<'a> {
    pub(crate) compiled: &'a Compiled,
    /// The source's dimensions, which the first sweep's windows are rectangles of.
    pub(crate) source: (u32, u32),
    pub(crate) plan: &'a GpuPlan,
    pub(crate) format: BoundaryFormat,
    /// The sides each sweep is tried at, longest first.
    pub(crate) sides: &'a [u32],
    /// What a sweep's slot, its light links and the stage textures may take together; `None` takes
    /// the first side whatever it takes, for a caller that names its side.
    pub(crate) budget: Option<u64>,
    pub(crate) order: TileOrder,
}

/// `request`'s plan in staged sweeps ([`GpuSweeps`]), or why it is drawn chained. Planned from the
/// last sweep back, each earlier sweep covering what the one after it reads: `O(sweeps × sides ×
/// segments + tiles × segments)`, no pixel read.
pub(crate) fn plan_sweeps(request: &SweepRequest) -> GpuStaging {
    let staging = plan_ranges(request, sweep_ranges(request.plan));
    // A stack reading a staged light that does not fit is tried again split only where a light
    // needs it: fewer sweeps hold fewer stage textures, each sweep's windows carrying more.
    if let GpuStaging::Chained(Chained::OverBudget { .. }) = &staging {
        let forced = ranges_of(request.plan, false);
        if forced.len() >= 2
            && forced != sweep_ranges(request.plan)
            && let staged @ GpuStaging::Staged(_) = plan_ranges(request, forced)
        {
            return staged;
        }
    }
    staging
}

/// [`plan_sweeps`] over the sweeps `ranges`.
fn plan_ranges(request: &SweepRequest, ranges: Vec<Range<usize>>) -> GpuStaging {
    let SweepRequest {
        compiled,
        source,
        plan,
        format,
        sides,
        budget,
        order,
    } = *request;
    if ranges.len() < 2 {
        return GpuStaging::Chained(Chained::OneSweep);
    }
    // The segment each spatial operation enters: its compiled boundary.
    let entries: Vec<usize> = compiled
        .segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.entry.as_ref().is_some_and(Entry::materializes))
        .map(|(index, _)| index)
        .collect();
    if entries.len() != plan.spatial.len() {
        return GpuStaging::Chained(Chained::Unplannable(format!(
            "{} spatial boundaries compiled for {} planned spatial operations",
            entries.len(),
            plan.spatial.len()
        )));
    }
    let stage = plan.boundary.stage;
    // A stage texture is held as the source is, in at most two textures of the device's side
    // across and down: a content stage past them, a paged source's level 0, is drawn chained, each
    // tile's whole chain over its own window.
    if stage.width > SWEEP_STAGE_SIDE_LIMIT || stage.height > SWEEP_STAGE_SIDE_LIMIT {
        return GpuStaging::Chained(Chained::Unplannable(format!(
            "its {}x{} content stage is past the GPU's 2 x 2 stage textures of {} texels",
            stage.width,
            stage.height,
            SWEEP_STAGE_SIDE_LIMIT / 2
        )));
    }
    let texture_bytes =
        u64::from(stage.width) * u64::from(stage.height) * format.texel_bytes() as u64;
    let textures = (ranges.len() as u32 - 1).min(SWEEP_STAGE_TEXTURES);
    let stage_bytes = u64::from(textures) * texture_bytes;
    let last_segment = compiled.segments.len() - 1;
    let mut sweeps: Vec<GpuSweep> = Vec::with_capacity(ranges.len());
    for (index, range) in ranges.iter().enumerate().rev() {
        let (first, last) = (index == 0, index == ranges.len() - 1);
        // The segment the sweep's windows are cut before, and the one whose output it writes.
        let from = if first { 0 } else { entries[range.start] };
        let end = if last {
            last_segment
        } else {
            entries[ranges[index + 1].start] - 1
        };
        let produced = compiled.segments[end].stage();
        if !last && produced != stage {
            return GpuStaging::Chained(Chained::Unplannable(format!(
                "a sweep writes a {}x{} stage, not the {}x{} content stage",
                produced.width, produced.height, stage.width, stage.height
            )));
        }
        // A sweep before one reading a staged light writes the whole stage the light reduces.
        let covers = match sweeps.last() {
            None => Region::whole(produced),
            Some(after) if !after.lights.is_empty() => Region::whole(produced),
            Some(after) => bounding(
                after
                    .tiles
                    .iter()
                    .map(|tile| tile.window)
                    .chain(after.carries),
            ),
        };
        let part = match first || last {
            true => None,
            false => drawn_over(plan, range.clone(), covers),
        };
        let drawn = part.unwrap_or(covers);
        let anchor = anchor_of(&plan.spatial[range.clone()]);
        let window_of = |rect: Region| {
            WindowPlan::gpu_window_between(compiled, source, from, end, rect)
                .map(|window| anchored(window, anchor))
                .map_err(|reason| {
                    Chained::Unplannable(format!(
                        "sweep {index}'s tile at ({}, {}): {}",
                        rect.x0,
                        rect.y0,
                        reason.reason()
                    ))
                })
        };
        let links = Links {
            spatial: range.clone(),
            first,
            last,
        };
        let work = range.len().max(1) as u64;
        // The longest side whose every tile fits, a masked operation's windows not all the middle
        // one's; the smallest's figures name a stack none fits.
        let mut chosen = None;
        let mut smallest = 0;
        let lights = lights_bytes(plan, range.clone(), format);
        for &side in sides {
            let tiles = match cut(drawn, side, window_of) {
                Ok(tiles) => tiles,
                Err(chained) => return GpuStaging::Chained(chained),
            };
            let (slot, pixels) = largest(&tiles, |tile| {
                links_bytes(
                    plan,
                    &links,
                    tile.window,
                    format,
                    (tile.rect.width, tile.rect.height),
                    true,
                )
            });
            let slot = slot + lights;
            smallest = slot;
            let fits = budget.is_none_or(|budget| {
                slot + stage_bytes <= budget && pixels * work <= REST_TILE_WORK
            });
            if fits {
                chosen = Some((side, slot, tiles));
                break;
            }
        }
        let Some((side, slot_bytes, mut tiles)) = chosen else {
            return GpuStaging::Chained(Chained::OverBudget {
                needed: smallest + stage_bytes,
                budget: budget.unwrap_or(0),
            });
        };
        if order == TileOrder::ByShape {
            tiles = super::preview::by_shape(tiles);
        }
        sweeps.push(GpuSweep {
            spatial: range.clone(),
            first,
            last,
            anchor,
            reach: plan.spatial[range.clone()].iter().map(reach).sum(),
            reads: (!first).then(|| (index as u32 - 1) % textures),
            input: None,
            writes: (!last).then(|| index as u32 % textures),
            carries: part.map(|_| covers),
            covers,
            side,
            tiles,
            slot_bytes,
            lights: match first {
                true => Vec::new(),
                false => staged_lights(plan, &plan.spatial[range.clone()]).collect(),
            },
        });
    }
    sweeps.reverse();
    GpuStaging::Staged(Box::new(GpuSweeps {
        sweeps,
        stage,
        format,
        textures,
        texture_bytes,
    }))
}

/// The part of `covers` a sweep of the operations `range` of `plan` must draw, where outside it
/// every one of them gives its input as it is, so the stage it reads is the stage it writes there:
/// where their masks cover anything, and where a masked colour operation just before them may have
/// left a value the first one's clamp changes. `None` where an operation is unmasked, a value may
/// need clamping anywhere, or the part is most of `covers` and copying the rest gains nothing.
fn drawn_over(plan: &GpuPlan, range: Range<usize>, covers: Region) -> Option<Region> {
    let spatial = &plan.spatial[range.clone()];
    let before = plan.spatial.get(range.start.checked_sub(1)?)?;
    let clamps = spatial.iter().any(|operation| operation.clamps);
    if clamps && !before.clamps {
        return None;
    }
    let mut parts = Vec::new();
    for mask in spatial.iter().flat_map(|operation| {
        std::iter::once(&operation.mask).chain(operation.after.iter().map(|after| &after.mask))
    }) {
        parts.push(super::changes::covered(mask.as_ref()?, covers));
    }
    if clamps {
        for after in &before.after {
            parts.push(super::changes::covered(after.mask.as_ref()?, covers));
        }
    }
    let part = match bounding(parts.into_iter()) {
        // A sweep has a tile: one pixel, drawn as it is.
        nowhere if nowhere.is_empty() => Region {
            width: 1,
            height: 1,
            ..covers
        },
        part => part,
    };
    (part.pixels() * 4 <= covers.pixels() * 3).then_some(part)
}

/// The tiles of `covers`, `side` pixels a side and cut at its right and bottom, row by row, each
/// with the window `window_of` names for it.
pub(super) fn cut<E>(
    covers: Region,
    side: u32,
    window_of: impl Fn(Region) -> Result<Region, E>,
) -> Result<Vec<RestTile>, E> {
    let mut tiles = Vec::new();
    for y0 in (covers.y0..covers.y1()).step_by(side as usize) {
        for x0 in (covers.x0..covers.x1()).step_by(side as usize) {
            let rect = Region {
                x0,
                y0,
                width: side.min(covers.x1() - x0),
                height: side.min(covers.y1() - y0),
            };
            tiles.push(RestTile {
                rect,
                window: window_of(rect)?,
            });
        }
    }
    Ok(tiles)
}

/// The most bytes a tile's slot takes, as `bytes` counts them, and the most pixels a window holds,
/// over `tiles`: a masked operation grows only the windows its mask meets, so any tile's may be the
/// largest.
pub(super) fn largest(tiles: &[RestTile], bytes: impl Fn(&RestTile) -> u64) -> (u64, u64) {
    tiles.iter().fold((0, 0), |(most, pixels), tile| {
        (most.max(bytes(tile)), pixels.max(tile.window.pixels()))
    })
}

/// The smallest rectangle holding every one of `regions`, or an empty one for none.
fn bounding(regions: impl Iterator<Item = Region>) -> Region {
    let mut held: Option<(u32, u32, u32, u32)> = None;
    for region in regions.filter(|region| !region.is_empty()) {
        held = Some(match held {
            None => (region.x0, region.y0, region.x1(), region.y1()),
            Some((x0, y0, x1, y1)) => (
                x0.min(region.x0),
                y0.min(region.y0),
                x1.max(region.x1()),
                y1.max(region.y1()),
            ),
        });
    }
    held.map_or(Region::EMPTY, |(x0, y0, x1, y1)| Region {
        x0,
        y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

/// A staged light's sweep with no stage texture ([`plan_light_sweeps`]): the spatial operations
/// before the light's own drawn over tiles of the whole content stage, each tile's rectangle of
/// their output reduced into the light's block plane where it lies, then the light selected — the
/// same blocks, summed in the same order, as a reduction of the whole stage held in a stage
/// texture, so the same light.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuLightSweep {
    /// The light it computes, `k` of [`GpuPlan::lights`].
    pub light: usize,
    /// The plan's spatial operations it runs, `plan.spatial[spatial]`, each with the colour
    /// operations after it, after the content operations: every one before the light's.
    pub spatial: Range<usize>,
    /// Where its windows start: its own spatial operations' anchor.
    pub anchor: GpuAnchor,
    /// Its tiles' side, a multiple of the light's 16-pixel block, so every block lies in one tile.
    pub side: u32,
    /// Its tiles, row by row from the content stage's origin, covering it once: each its
    /// rectangle and the window of the source it reads, anchored.
    pub tiles: Vec<RestTile>,
    /// What its middle tile's slot, its light links and the light's own link take by the plan's
    /// own figures.
    pub slot_bytes: u64,
}

/// What a light link reducing the content stage `stage` of `light` in tiles of `side` takes by the
/// plan's own figures: the stage's block plane and one tile texture of the side in `format`.
fn light_sweep_link_bytes(light: &super::GpuLight, format: BoundaryFormat, side: u32) -> u64 {
    let stage = light.stage;
    let blocks = u64::from(stage.width.div_ceil(LIGHT_BLOCK))
        * u64::from(stage.height.div_ceil(LIGHT_BLOCK))
        * 16;
    blocks
        + u64::from(side.min(stage.width))
            * u64::from(side.min(stage.height))
            * format.texel_bytes() as u64
}

/// The side of the block a light's reduction writes, which a light sweep's tiles are multiples of.
const LIGHT_BLOCK: u32 = 16;

/// The light sweeps of `request`'s plan ([`GpuLightSweep`]), one for each staged light, in the
/// plan's order, so a light behind an earlier one reads it kept: what a picture at rest, an export
/// or a read whose stage textures do not fit draws before its chained tiles, which then read each
/// light kept. Each takes the longest of `request`'s sides that are multiples of the block whose
/// middle tile's slot and links fit the budget beside nothing else and carry at most
/// [`REST_TILE_WORK`]; why none fits otherwise. Empty for a plan reading no staged light.
/// `O(lights × sides × segments + tiles × segments)`, no pixel read.
pub(crate) fn plan_light_sweeps(request: &SweepRequest) -> Result<Vec<GpuLightSweep>, Chained> {
    let SweepRequest {
        compiled,
        source,
        plan,
        format,
        sides,
        budget,
        ..
    } = *request;
    let entries: Vec<usize> = compiled
        .segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.entry.as_ref().is_some_and(Entry::materializes))
        .map(|(index, _)| index)
        .collect();
    if entries.len() != plan.spatial.len() {
        return Err(Chained::Unplannable(format!(
            "{} spatial boundaries compiled for {} planned spatial operations",
            entries.len(),
            plan.spatial.len()
        )));
    }
    let stage = plan.boundary.stage;
    let mut sweeps = Vec::new();
    for (k, light) in plan
        .lights
        .iter()
        .enumerate()
        .filter(|(_, light)| light.staged())
    {
        let Some(at) = plan
            .spatial
            .iter()
            .position(|operation| operation.layer == light.layer)
        else {
            continue;
        };
        if at == 0 {
            return Err(Chained::Unplannable(format!(
                "light {k} is staged with no spatial operation before it"
            )));
        }
        let end = entries[at] - 1;
        let produced = compiled.segments[end].stage();
        if produced != stage || light.stage != stage {
            return Err(Chained::Unplannable(format!(
                "light {k}'s input is a {}x{} stage, not the {}x{} content stage",
                produced.width, produced.height, stage.width, stage.height
            )));
        }
        let anchor = anchor_of(&plan.spatial[..at]);
        let window_of = |rect: Region| {
            WindowPlan::gpu_window_between(compiled, source, 0, end, rect)
                .map(|window| anchored(window, anchor))
                .map_err(|reason| {
                    Chained::Unplannable(format!(
                        "light {k}'s sweep tile at ({}, {}): {}",
                        rect.x0,
                        rect.y0,
                        reason.reason()
                    ))
                })
        };
        let links = Links {
            spatial: 0..at,
            first: true,
            last: false,
        };
        let work = at as u64;
        let mut chosen = None;
        let mut smallest = 0;
        for &side in sides.iter().filter(|side| *side % LIGHT_BLOCK == 0) {
            let tiles = cut(Region::whole(stage), side, window_of)?;
            let (slot, pixels) = largest(&tiles, |tile| {
                links_bytes(
                    plan,
                    &links,
                    tile.window,
                    format,
                    (tile.rect.width, tile.rect.height),
                    true,
                )
            });
            let slot = slot
                + lights_bytes(plan, 0..at, format)
                + light_sweep_link_bytes(light, format, side);
            smallest = slot;
            if budget.is_none_or(|budget| slot <= budget && pixels * work <= REST_TILE_WORK) {
                chosen = Some((side, slot, tiles));
                break;
            }
        }
        let Some((side, slot_bytes, tiles)) = chosen else {
            return Err(Chained::OverBudget {
                needed: smallest,
                budget: budget.unwrap_or(0),
            });
        };
        sweeps.push(GpuLightSweep {
            light: k,
            spatial: 0..at,
            anchor,
            side,
            tiles,
            slot_bytes,
        });
    }
    Ok(sweeps)
}
