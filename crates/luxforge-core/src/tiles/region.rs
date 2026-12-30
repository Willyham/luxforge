//! Bounded, reduced regions of a stage, served through the tile provider.
//!
//! A region is one rectangle of the stage one layer receives — or of one layer's output with a
//! payload a module supplies in place of its own — read in linear light and reduced by block
//! means, each reduced pixel the mean of the stage pixels of its `r × r` block that exist. It knows
//! nothing of the feature that reads it: a module's query asks for one through
//! [`crate::StageQuestions::region_before`], as Corrections' automatic source search reads the
//! repair stage's input around a destination.
//!
//! The rectangle is read in bands of whole blocks through the call's one tile session, so what it
//! holds at once is one band of linear values and the reduced sums, never the region at full
//! resolution; the region itself is held to the pixels one evaluated frame may hold and its reduced
//! form to [`MAX_REDUCED_POINTS`]. Every band is drawn by one renderer: a band drawn by another
//! than the first is read again, whole region, from the reference, so an answer never mixes them.
use super::{Answered, InputSite, MaskInputMode, ReadPixels, ReferenceReads, TileReads};
use crate::{
    Cancel, Error, Evaluation, Region, Stage,
    render::parallel::{self, RenderPass},
};
use rayon::prelude::*;
use serde_json::Value;

/// The most reduced pixels one region read answers: a 1024-square grid's worth, the bound a
/// sample grid keeps ([`super::GRID_MAX_SIDE`]).
pub const MAX_REDUCED_POINTS: usize = 1024 * 1024;

/// The largest block side a region may be reduced by.
pub const MAX_REDUCTION: u32 = 1 << 14;

/// The most stage pixels one band of a region read holds at once: 1 MP of linear values, 12 MiB.
const BAND_PIXELS: u64 = 1 << 20;

/// Which stage a region is read from.
#[derive(Clone, Debug, PartialEq)]
pub enum RegionStage {
    /// The stage layer `index` receives: the output of the layers before it. `index` may be the
    /// stack's length, whose prefix is the whole stack.
    Before(usize),
    /// The output of layer `layer` with `payload` in place of its own: the stage layer `layer + 1`
    /// receives from the stack with that one payload replaced, its strokes resolved from the
    /// recipe's table. How a module reads its own layer as an earlier state of it, as the repair
    /// layer's operations before one are.
    OutputWith { layer: usize, payload: Value },
}

/// What a [`BlockMeasure`] answers for one block; what each value means is the measure's own.
pub type BlockValues = [f64; 8];

/// One whole block of a region at full resolution, as a [`BlockMeasure`] reads it.
#[derive(Clone, Copy, Debug)]
pub struct Block<'a> {
    pub stage: Stage,
    /// Where the block lies in the stage. One at the far edges may be smaller than the reduction.
    pub rect: Region,
    /// Linear values, row by row, `stride` to a row; the block's own are the first `rect.width`.
    pub linear: &'a [[f32; 3]],
    pub stride: usize,
}

/// A statistic of each block a reduced mean cannot give, computed while the band that holds the
/// block is held, so a query can measure a whole photograph's finest detail and keep none of it.
#[derive(Clone, Copy)]
pub struct BlockMeasure {
    /// What tells one measure from another when a held read is matched to its request.
    pub name: &'static str,
    /// Computes a block's values from the block alone. Blocks run on the shared pool.
    pub measure: fn(&Block<'_>) -> BlockValues,
}
impl PartialEq for BlockMeasure {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}
impl std::fmt::Debug for BlockMeasure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("BlockMeasure").field(&self.name).finish()
    }
}

/// One bounded region read ([`read`]).
#[derive(Clone, Debug, PartialEq)]
pub struct RegionRequest {
    pub stage: RegionStage,
    /// The rectangle wanted, in the stage's pixels. It is widened to whole blocks of the reduction
    /// and clipped to the stage before it is read.
    pub rect: Region,
    /// The block side of the reduction, a power of two in `1..=`[`MAX_REDUCTION`].
    pub reduction: u32,
    /// How the stage is read, when the caller states it: a position no layer holds yet, such as an
    /// unbound mask's ([`crate::mask::commands::input_site`]). `None` reads it as the layer at that
    /// position receives it.
    pub mode: Option<MaskInputMode>,
    /// A statistic to answer beside each block's mean.
    pub measure: Option<BlockMeasure>,
}

impl RegionRequest {
    /// The layer whose input stage is read: the one [`RegionStage::Before`] names, or the one
    /// after the replaced layer.
    pub(crate) fn layer(&self) -> usize {
        match &self.stage {
            RegionStage::Before(index) => *index,
            RegionStage::OutputWith { layer, .. } => layer + 1,
        }
    }

    /// Where the region is read in `recipe`, and how: the request's mode, or the layer's.
    pub(crate) fn site(
        &self,
        registry: &crate::ModuleRegistry,
        recipe: &crate::Recipe,
    ) -> InputSite {
        let layer = self.layer();
        match self.mode {
            Some(mode) => InputSite { index: layer, mode },
            None => InputSite::of_layer(registry, recipe, layer),
        }
    }
}

/// A region's reduced linear values.
#[derive(Clone, Debug, PartialEq)]
pub struct RegionRead {
    /// The whole stage the region was read from, at full resolution.
    pub stage: Stage,
    /// The stage rectangle read: the request's, widened to whole blocks and clipped to the stage.
    /// Its origin is a multiple of the reduction, so block `(bx, by)` of the read is block
    /// `(rect.x0 / reduction + bx, rect.y0 / reduction + by)` of the whole stage reduced.
    pub rect: Region,
    pub reduction: u32,
    /// The reduced region's width and height: `ceil` of the rectangle's over the reduction.
    pub size: [u32; 2],
    /// One linear RGB mean per reduced pixel, row by row from the top left: the mean of the stage
    /// pixels of its block that exist, summed row by row, left to right, in `f64`.
    pub linear: Vec<[f64; 3]>,
    /// One [`BlockMeasure`] answer per reduced pixel in the same order; empty when none was asked.
    pub measures: Vec<BlockValues>,
    /// The renderer that drew every pixel of it.
    pub answered: Answered,
}

impl RegionRead {
    /// The mean at reduced position `(x, y)` of the read, `None` outside it.
    pub fn at(&self, x: u32, y: u32) -> Option<[f64; 3]> {
        (x < self.size[0] && y < self.size[1])
            .then(|| self.linear[y as usize * self.size[0] as usize + x as usize])
    }
}

/// Read `request` of `evaluation`'s stack through `reads` under `cancel`.
///
/// Validation first, reading nothing: a reduction that is not a power of two in range, a layer
/// outside the stack, a replaced layer the stack does not hold, and a region whose reduced form
/// exceeds [`MAX_REDUCED_POINTS`] or whose stage rectangle exceeds what one evaluated frame may
/// hold are refused by name. A region that misses the stage answers an empty read. Costs one
/// prefix compile, `O(layers)`, and the bands' reads; holds one band and the reduced sums.
pub fn read(
    evaluation: &Evaluation,
    request: &RegionRequest,
    reads: &dyn TileReads,
    cancel: &Cancel,
) -> Result<RegionRead, Error> {
    cancel.check()?;
    let reduction = request.reduction;
    if !reduction.is_power_of_two() || reduction > MAX_REDUCTION {
        return Err(Error::validation(format!(
            "a region's reduction must be a power of two within 1..={MAX_REDUCTION}"
        )));
    }
    let replaced = match &request.stage {
        RegionStage::Before(_) => None,
        RegionStage::OutputWith { layer, payload } => {
            let mut recipe = evaluation.recipe().clone();
            let target = recipe.layers.get_mut(*layer).ok_or_else(|| {
                Error::validation(format!(
                    "layer index {layer} is outside the {} layers of the stack",
                    evaluation.recipe().layers.len()
                ))
            })?;
            target.payload = payload.clone();
            Some(
                Evaluation::new(
                    evaluation.registry().clone(),
                    evaluation.context().clone(),
                    evaluation.source().clone(),
                    evaluation.entry().clone(),
                    recipe,
                    None,
                )
                .with_sensor(evaluation.sensor_arc()),
            )
        }
    };
    let evaluation = replaced.as_ref().unwrap_or(evaluation);
    let layer = request.layer();
    let recipe = evaluation.recipe();
    let prefix = recipe.layers.get(..layer).ok_or_else(|| {
        Error::validation(format!(
            "layer index {layer} is outside the {} layers of the stack",
            recipe.layers.len()
        ))
    })?;
    let (width, height) = evaluation.source().dimensions();
    let stage = evaluation
        .registry()
        .compile_layers(
            width,
            height,
            prefix,
            &recipe.masks,
            &recipe.strokes,
            &recipe.artifacts,
        )?
        .stage();
    let rect = aligned(request.rect, reduction, stage);
    let size = [
        rect.width.div_ceil(reduction),
        rect.height.div_ceil(reduction),
    ];
    let points = size[0] as usize * size[1] as usize;
    if points > MAX_REDUCED_POINTS {
        return Err(Error::resource_limit(format!(
            "a region of {} x {} reduced pixels exceeds the {MAX_REDUCED_POINTS} one read answers",
            size[0], size[1]
        )));
    }
    let empty = |answered| RegionRead {
        stage,
        rect,
        reduction,
        size,
        linear: Vec::new(),
        measures: Vec::new(),
        answered,
    };
    if rect.width == 0 || rect.height == 0 {
        return Ok(empty(Answered::reference(None)));
    }
    let stage_read = request.site(evaluation.registry(), recipe).stage();
    // Before allocation: the reduced sums and one band of linear values.
    let band_rows = band_rows(rect.width, reduction).min(rect.height);
    let _scratch = evaluation
        .context()
        .scratch()
        .reserve(points * size_of::<[f64; 3]>() + band_rows as usize * rect.width as usize * 12);
    let read_with = |reads: &dyn TileReads| -> Result<Option<RegionRead>, Error> {
        let mut session = reads.session(evaluation, cancel);
        let mut linear = vec![[0.0_f64; 3]; points];
        let mut measures = Vec::new();
        let mut answered: Option<Answered> = None;
        let mut y = rect.y0;
        while y < rect.y0 + rect.height {
            cancel.check()?;
            let rows = band_rows.min(rect.y0 + rect.height - y);
            let band = Region {
                x0: rect.x0,
                y0: y,
                width: rect.width,
                height: rows,
            };
            let answer = session.read_band(stage_read, band)?;
            match &answered {
                None => answered = Some(answer.answered.clone()),
                // A band drawn by another renderer than the first: the whole region is read
                // again from the reference.
                Some(first) if first.record != answer.answered.record => return Ok(None),
                Some(_) => {}
            }
            let ReadPixels::Linear(values) = &answer.pixels else {
                return Err(Error::internal("a linear region read answered codes"));
            };
            if answer.rect != band {
                return Err(Error::internal("a region band was answered clipped"));
            }
            if values.len() as u64 != band.pixels() {
                return Err(Error::internal("a region band has the wrong pixel count"));
            }
            let first = ((y - rect.y0) / reduction) as usize * size[0] as usize;
            let count = rows.div_ceil(reduction) as usize * size[0] as usize;
            reduce_band(
                values,
                rect.width as usize,
                reduction as usize,
                &mut linear[first..first + count],
                cancel,
            )?;
            if let Some(BlockMeasure { measure, .. }) = request.measure {
                let stride = rect.width as usize;
                measures.par_extend((0..rows.div_ceil(reduction) * size[0]).into_par_iter().map(
                    |block| {
                        let x = block % size[0] * reduction;
                        let down = block / size[0] * reduction;
                        measure(&Block {
                            stage,
                            rect: Region {
                                x0: rect.x0 + x,
                                y0: y + down,
                                width: reduction.min(rect.width - x),
                                height: reduction.min(rows - down),
                            },
                            linear: &values[down as usize * stride + x as usize..],
                            stride,
                        })
                    },
                ));
            }
            y += rows;
        }
        Ok(Some(RegionRead {
            linear,
            measures,
            answered: answered.unwrap_or_else(|| Answered::reference(None)),
            ..empty(Answered::reference(None))
        }))
    };
    match read_with(reads)? {
        Some(read) => Ok(read),
        None => read_with(&ReferenceReads)?
            .ok_or_else(|| Error::internal("the reference answered a region in two renderers")),
    }
}

/// Bands end on block boundaries or at the bottom edge. Each block therefore belongs to
/// one worker, which visits its pixels in scan order and writes its final mean directly.
fn reduce_band(
    values: &[[f32; 3]],
    width: usize,
    side: usize,
    output: &mut [[f64; 3]],
    cancel: &Cancel,
) -> Result<(), Error> {
    let height = values.len() / width;
    let columns = width.div_ceil(side);
    // Check for cancellation every few thousand input pixels, or within each large block.
    let chunk = (4096 / (side * side)).max(1);
    let reduce = |(n, answers): (usize, &mut [[f64; 3]])| -> Result<(), Error> {
        cancel.check()?;
        let first = n * chunk;
        if side == 1 {
            for (out, value) in answers.iter_mut().zip(&values[first..]) {
                // Keep the sum's initial positive zero, including for a negative zero input.
                *out = value.map(|v| 0.0 + f64::from(v));
            }
            return Ok(());
        }
        for (i, out) in answers.iter_mut().enumerate() {
            let x = (first + i) % columns * side;
            let y = (first + i) / columns * side;
            let across = side.min(width - x);
            let down = side.min(height - y);
            let mut sum = [0.0; 3];
            for row in values[y * width..(y + down) * width].chunks_exact(width) {
                if side > 64 {
                    cancel.check()?;
                }
                for pixel in &row[x..x + across] {
                    for channel in 0..3 {
                        sum[channel] += f64::from(pixel[channel]);
                    }
                }
            }
            *out = sum.map(|v| v / (across * down) as f64);
        }
        Ok(())
    };
    if parallel::pooled(RenderPass::Proxy, values.len() as u64) {
        output
            .par_chunks_mut(chunk)
            .enumerate()
            .try_for_each(reduce)
    } else {
        output.chunks_mut(chunk).enumerate().try_for_each(reduce)
    }
}

/// `rect` widened to whole blocks of `reduction` on the stage's block grid and clipped to the
/// stage: the origin rounds down to a multiple of the reduction and the far edges round up, then
/// both are held inside the stage. Empty when `rect` misses the stage.
pub(crate) fn aligned(rect: Region, reduction: u32, stage: Stage) -> Region {
    let x1 = rect.x0.saturating_add(rect.width).min(stage.width);
    let y1 = rect.y0.saturating_add(rect.height).min(stage.height);
    let x0 = rect.x0.min(stage.width) / reduction * reduction;
    let y0 = rect.y0.min(stage.height) / reduction * reduction;
    let x1 = x1
        .div_ceil(reduction)
        .saturating_mul(reduction)
        .min(stage.width);
    let y1 = y1
        .div_ceil(reduction)
        .saturating_mul(reduction)
        .min(stage.height);
    if x1 <= x0 || y1 <= y0 {
        return Region {
            x0,
            y0,
            width: 0,
            height: 0,
        };
    }
    Region {
        x0,
        y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

/// How many stage rows one band holds: whole blocks, as many as keep the band within
/// [`BAND_PIXELS`], and at least one block.
fn band_rows(width: u32, reduction: u32) -> u32 {
    let blocks = (BAND_PIXELS / (u64::from(width) * u64::from(reduction)).max(1)).max(1);
    u32::try_from(blocks.saturating_mul(u64::from(reduction))).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(width: u32, height: u32) -> Stage {
        Stage { width, height }
    }

    #[test]
    fn a_region_widens_to_whole_blocks_and_stays_inside_the_stage() {
        let region = |x0, y0, width, height| Region {
            x0,
            y0,
            width,
            height,
        };
        assert_eq!(
            aligned(region(5, 9, 10, 3), 4, stage(100, 50)),
            region(4, 8, 12, 4)
        );
        // The far edge rounds up past the stage and is clipped back to it.
        assert_eq!(
            aligned(region(90, 40, 20, 20), 8, stage(100, 50)),
            region(88, 40, 12, 10)
        );
        assert_eq!(aligned(region(120, 0, 5, 5), 1, stage(100, 50)).width, 0);
    }

    #[test]
    fn a_band_holds_whole_blocks_within_its_pixel_bound() {
        assert_eq!(band_rows(1024, 1), 1024);
        assert_eq!(band_rows(1024, 16) % 16, 0);
        assert!(u64::from(band_rows(6000, 4)) * 6000 <= BAND_PIXELS);
        // A block wider than the bound still reads one block row.
        assert_eq!(band_rows(1 << 20, 64), 64);
    }

    #[test]
    fn both_schedules_preserve_the_scan_order_and_edge_counts_of_every_mean() {
        let (width, height) = (137_usize, 131_usize);
        let values: Vec<_> = (0..width * height)
            .map(|i| {
                let large = [1.0e26_f32, 1.0, -1.0e26, 0.25][i % 4];
                [large, (i % 53) as f32 / 53.0, -0.0]
            })
            .collect();
        for side in [1, 2, 8, 128] {
            let columns = width.div_ceil(side);
            let mut expected = vec![[0.0_f64; 3]; columns * height.div_ceil(side)];
            let mut counts = vec![0; expected.len()];
            for (i, pixel) in values.iter().enumerate() {
                let block = (i / width / side) * columns + (i % width) / side;
                counts[block] += 1;
                for (channel, value) in expected[block].iter_mut().zip(pixel) {
                    *channel += f64::from(*value);
                }
            }
            for (sum, count) in expected.iter_mut().zip(counts) {
                *sum = sum.map(|v| v / f64::from(count));
            }
            for pooled in [false, true] {
                let mut output = vec![[f64::NAN; 3]; expected.len()];
                let previous = parallel::force(Some(pooled));
                let result = reduce_band(&values, width, side, &mut output, &Cancel::never());
                parallel::force(previous);
                result.unwrap();
                for (actual, wanted) in output.iter().zip(&expected) {
                    assert_eq!(actual.map(f64::to_bits), wanted.map(f64::to_bits));
                }
            }
        }
    }
}
