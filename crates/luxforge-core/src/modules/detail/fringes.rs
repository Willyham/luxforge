//! Auto colour fringes: how far the lens put red and blue from green along the radius, measured
//! from the photograph (`docs/design/lateral-fringes.md`).
//!
//! Every block of the photograph with an edge in it answers how far its red and its blue detail
//! lies outward of its green; a robust fit of the lateral unit's own curve through those answers is
//! the correction.
use super::{
    BLUE_SHIFT, BLUE_SHIFT_CURVE, DETAIL_EFFECT, DetailModule, RED_SHIFT, RED_SHIFT_CURVE,
    lateral::{SHIFT_MAX, Shift},
};
use crate::{
    ActionDescriptor, ActionInput, ActionPlan, AnalysisAction, AnalysisRefusal, Error, Region,
    Stage, StageContext, ToolModule,
    tiles::region::{Block, BlockMeasure, BlockValues, RegionRead, RegionRequest, RegionStage},
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub(super) const ID: &str = "auto-colour-fringes";
pub(super) const SET_DETAIL: &str = "set-detail";

/// The side of a block, in stage pixels, on a photograph and on a small picture.
const BLOCK: u32 = 128;
const SMALL_BLOCK: u32 = 64;
/// The long side from which a stage is a photograph.
const PHOTOGRAPH: u32 = 2400;
/// Nearer the centre than this fraction of the half-diagonal a shift is too small to measure.
const CENTRE: f64 = 0.12;
/// How far from its edges a block's detail is compared: the wide blur's reach.
const MARGIN: usize = 10;
/// A block takes part when its channels' detail correlates at least this much, and its radial
/// slope's mean square reaches this.
const ALIKE: f64 = 0.85;
const SLOPE: f64 = 2e-5;
/// The largest shift a block may answer, in pixels.
const FARTHEST: f64 = 8.0;
/// A linear value from which a pixel may be clipped, which moves its edge in one channel alone.
const CLIPPED: f32 = 0.97;
/// The fewest blocks a channel is fitted through.
const BLOCKS: usize = 12;
/// A fit nowhere past this many pixels is no fringe.
const VISIBLE: f64 = 0.15;

pub(super) fn descriptor() -> ActionDescriptor {
    let mut descriptor = ActionDescriptor::new(
        ID,
        "Auto colour fringes",
        "Sets Red-cyan, Blue-yellow and their curves absolutely on the global Detail layer to the lens's lateral colour fringing as measured from the photograph, in one undoable entry, and leaves the other Detail fields unchanged. A photograph without fringes gives 0. Analysis runs off the catalog owner. Refuses mask targets, drafts, historical selection and a photograph with too little fine detail to measure.",
    );
    descriptor.analysis = Some(AnalysisAction {
        query: ID.into(),
        writes: BTreeMap::from([(
            SET_DETAIL.into(),
            [RED_SHIFT, RED_SHIFT_CURVE, BLUE_SHIFT, BLUE_SHIFT_CURVE]
                .map(str::to_owned)
                .into(),
        )]),
    });
    descriptor
}

pub(super) fn query_descriptor() -> ActionDescriptor {
    ActionDescriptor::new(
        ID,
        "Auto colour fringes",
        "Measures the lens's lateral colour fringing from the photograph, without committing: returns red-shift, red-shift-curve, blue-shift and blue-shift-curve. It reads the stage the Detail layer receives, so the answer does not depend on the values already set. Refuses a photograph with too little fine detail to measure.",
    )
}

fn global(context: &StageContext<'_>) -> Result<(), Error> {
    if context.target.is_some() {
        return Err(Error::validation(
            "Auto colour fringes applies to the photo's global Detail layer",
        ));
    }
    Ok(())
}

pub(super) fn plan(input: &ActionInput, context: &StageContext<'_>) -> Result<ActionPlan, Error> {
    if input.action_id != ID {
        return Err(Error::validation(format!(
            "unknown action {}",
            input.action_id
        )));
    }
    global(context)?;
    let answer = context.questions.query(ID, &Map::new())?;
    DetailModule::new().plan(
        &ActionInput {
            action_id: SET_DETAIL.into(),
            parameters: [RED_SHIFT, RED_SHIFT_CURVE, BLUE_SHIFT, BLUE_SHIFT_CURVE]
                .into_iter()
                .map(|name| (name.to_owned(), answer[name].clone()))
                .collect(),
        },
        context,
    )
}

pub(super) fn query(context: &StageContext<'_>) -> Result<Value, Error> {
    global(context)?;
    let index = match context.own_layer(DETAIL_EFFECT)? {
        Some((index, _)) => index,
        None => context.insertion_index_for(DETAIL_EFFECT),
    };
    let stage = context.stage_before(index)?;
    let read = context.questions.region_before(&RegionRequest {
        stage: RegionStage::Before(index),
        rect: Region {
            x0: 0,
            y0: 0,
            width: stage.width,
            height: stage.height,
        },
        reduction: block_side(stage),
        mode: None,
        measure: Some(BlockMeasure {
            name: ID,
            measure: measured,
        }),
    })?;
    match shifts(&read) {
        Some([red, blue]) => Ok(json!({
            RED_SHIFT: red.shift,
            RED_SHIFT_CURVE: red.curve,
            BLUE_SHIFT: blue.shift,
            BLUE_SHIFT_CURVE: blue.curve,
        })),
        None => Err(AnalysisRefusal::new(
            "too-little-detail",
            "Auto colour fringes: too little fine detail to measure by",
        )
        .into()),
    }
}

fn block_side(stage: Stage) -> u32 {
    if stage.width.max(stage.height) >= PHOTOGRAPH {
        BLOCK
    } else {
        SMALL_BLOCK
    }
}

/// One plane of a block's detail: the fine structure between a pixel's own noise and a shape
/// `MARGIN` across, of the square root of the light.
struct Detail {
    width: usize,
    values: Vec<f32>,
}

/// `values` smoothed along rows and then columns by a running mean of `2 * reach + 1`, the edges
/// held.
fn boxed(values: &[f32], width: usize, reach: usize) -> Vec<f32> {
    let height = values.len() / width;
    let share = 1.0 / (2 * reach + 1) as f32;
    let mut across = vec![0.0; values.len()];
    for (row, out) in values
        .chunks_exact(width)
        .zip(across.chunks_exact_mut(width))
    {
        let mut sum = (reach + 1) as f32 * row[0];
        sum += (1..=reach).map(|x| row[x.min(width - 1)]).sum::<f32>();
        for x in 0..width {
            out[x] = sum * share;
            sum += row[(x + reach + 1).min(width - 1)] - row[x.saturating_sub(reach)];
        }
    }
    let mut sums: Vec<f32> = across[..width]
        .iter()
        .map(|value| (reach + 1) as f32 * value)
        .collect();
    for y in 1..=reach {
        let row = &across[y.min(height - 1) * width..][..width];
        sums.iter_mut()
            .zip(row)
            .for_each(|(sum, value)| *sum += value);
    }
    let mut out = vec![0.0; values.len()];
    for y in 0..height {
        let enters = &across[(y + reach + 1).min(height - 1) * width..][..width];
        let leaves = &across[y.saturating_sub(reach) * width..][..width];
        for x in 0..width {
            out[y * width + x] = sums[x] * share;
            sums[x] += enters[x] - leaves[x];
        }
    }
    out
}

impl Detail {
    fn of(block: &Block<'_>, channel: usize) -> Self {
        let width = block.rect.width as usize;
        let light: Vec<f32> = block
            .linear
            .chunks(block.stride)
            .take(block.rect.height as usize)
            .flat_map(|row| &row[..width])
            .map(|pixel| pixel[channel].max(0.0).sqrt())
            .collect();
        let fine = boxed(&light, width, 1);
        let wide = boxed(&boxed(&light, width, 4), width, 4);
        Self {
            width,
            values: fine.iter().zip(&wide).map(|(a, b)| a - b).collect(),
        }
    }

    /// The slope outward along `[x, y]`, by central differences; zero at the edges.
    fn slope(&self, outward: [f32; 2]) -> Self {
        let (width, values) = (self.width, &self.values);
        let mut slope = vec![0.0; values.len()];
        for at in width..values.len() - width {
            if at % width != 0 && (at + 1) % width != 0 {
                slope[at] = 0.5
                    * (outward[0] * (values[at + 1] - values[at - 1])
                        + outward[1] * (values[at + width] - values[at - width]));
            }
        }
        Self {
            width,
            values: slope,
        }
    }

    /// The value `[x, y]` pixels before that at index `at`, between its four neighbours.
    #[inline(always)]
    fn before(&self, at: usize, whole: isize, part: [f32; 2]) -> f32 {
        let from = (at as isize + whole) as usize;
        let (top, down) = (&self.values[from..from + 2], from + self.width);
        let down = &self.values[down..down + 2];
        let upper = top[0] + part[0] * (top[1] - top[0]);
        let lower = down[0] + part[0] * (down[1] - down[0]);
        upper + part[1] * (lower - upper)
    }
}

/// How far `other`'s detail lies outward of `green`'s, in pixels, and how much that answer weighs;
/// `None` where the two are not one shape moved.
fn displaced(
    green: &Detail,
    slope: &Detail,
    other: &Detail,
    outward: [f32; 2],
    counted: &[usize],
) -> Option<(f64, f64)> {
    let mut shift = 0.0_f64;
    for step in 0..8 {
        let moved = outward.map(|part| -part * shift as f32);
        let floor = moved.map(f32::floor);
        let part = [moved[0] - floor[0], moved[1] - floor[1]];
        let whole = floor[1] as isize * green.width as isize + floor[0] as isize;
        // Least squares of `other ≈ gain · green + b · slope`; the shift still wanted is -b / gain.
        let (mut gg, mut gs, mut ss, mut go, mut so, mut oo) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for &at in counted {
            let g = f64::from(green.before(at, whole, part));
            let s = f64::from(slope.before(at, whole, part));
            let o = f64::from(other.values[at]);
            gg += g * g;
            gs += g * s;
            ss += s * s;
            go += g * o;
            so += s * o;
            oo += o * o;
        }
        let determinant = gg * ss - gs * gs;
        if determinant <= 1e-9 * gg * ss || go <= 0.0 {
            return None;
        }
        let gain = (go * ss - so * gs) / determinant;
        let along = (so * gg - go * gs) / determinant;
        if gain <= 0.0 {
            return None;
        }
        let more = -along / gain;
        shift += more.clamp(-1.5, 1.5);
        if shift.abs() > FARTHEST {
            return None;
        }
        if more.abs() < 0.01 {
            let slope = determinant / gg / counted.len() as f64;
            let alike = go / (gg * oo).sqrt();
            return (alike > ALIKE && slope > SLOPE).then_some((shift, slope.sqrt()));
        }
        if step == 7 {
            return None;
        }
    }
    None
}

/// A block's answer: its distance from the centre in half-diagonals, then red's shift in pixels and
/// its weight, and blue's. A weight of zero is no answer.
fn measured(block: &Block<'_>) -> BlockValues {
    let mut answer = [0.0; 8];
    let (width, height) = (block.rect.width as usize, block.rect.height as usize);
    if width.min(height) < 3 * MARGIN {
        return answer;
    }
    let centre = |start: u32, side: u32, stage: u32| {
        f64::from(start) + f64::from(side) / 2.0 - f64::from(stage) / 2.0
    };
    let x = centre(block.rect.x0, block.rect.width, block.stage.width);
    let y = centre(block.rect.y0, block.rect.height, block.stage.height);
    let radius = x.hypot(y);
    let rho = radius / half_diagonal(block.stage);
    if rho < CENTRE {
        return answer;
    }
    // Most of a photograph is smooth, and has nothing to say.
    let (mut least, mut most) = (f32::MAX, f32::MIN);
    for row in block.linear.chunks(block.stride).take(height).step_by(2) {
        for pixel in row[..width].iter().step_by(2) {
            least = least.min(pixel[1]);
            most = most.max(pixel[1]);
        }
    }
    if most.max(0.0).sqrt() - least.max(0.0).sqrt() < 0.05 {
        return answer;
    }
    // A shift reaches `FARTHEST` before the pixel and its interpolation one past it.
    let margin = MARGIN.max(FARTHEST as usize + 2);
    let counted: Vec<usize> = (margin..height - margin)
        .flat_map(|y| (margin..width - margin).map(move |x| (x, y)))
        .filter(|(x, y)| {
            block.linear[y * block.stride + x]
                .iter()
                .all(|value| *value < CLIPPED)
        })
        .map(|(x, y)| y * width + x)
        .collect();
    if counted.len() < 400 {
        return answer;
    }
    answer[0] = rho;
    let outward = [(x / radius) as f32, (y / radius) as f32];
    let green = Detail::of(block, 1);
    let slope = green.slope(outward);
    for (place, channel) in [(1, 0), (3, 2)] {
        let other = Detail::of(block, channel);
        if let Some((shift, weight)) = displaced(&green, &slope, &other, outward, &counted) {
            (answer[place], answer[place + 1]) = (shift, weight);
        }
    }
    answer
}

fn half_diagonal(stage: Stage) -> f64 {
    f64::from(stage.width).hypot(f64::from(stage.height)) / 2.0
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// The shift through `points` of `(rho, pixels, weight)`, or `None` with too few to go by.
fn fitted(points: &[(f64, f64, f64)], half: f64) -> Option<Shift> {
    if points.len() < BLOCKS {
        return None;
    }
    // Without blocks far enough out the curve is a guess, and the straight line is kept.
    let mut radii: Vec<f64> = points.iter().map(|point| point.0).collect();
    radii.sort_by(f64::total_cmp);
    let curved = radii[radii.len() * 9 / 10] > 0.6 && radii[radii.len() / 10] < 0.5;
    let mut trust = vec![1.0; points.len()];
    let (mut shift, mut curve) = (0.0, 0.0);
    for _ in 0..12 {
        let (mut aa, mut ab, mut bb, mut ay, mut by) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (&(rho, y, weight), trust) in points.iter().zip(&trust) {
            let (w, b) = (weight * trust, rho * (rho * rho - 1.0));
            aa += w * rho * rho;
            ab += w * rho * b;
            bb += w * b * b;
            ay += w * rho * y;
            by += w * b * y;
        }
        let determinant = aa * bb - ab * ab;
        (shift, curve) = if curved && determinant > 1e-6 * aa * bb {
            (
                (ay * bb - by * ab) / determinant,
                (by * aa - ay * ab) / determinant,
            )
        } else {
            (ay / aa, 0.0)
        };
        let left: Vec<f64> = points
            .iter()
            .map(|(rho, y, _)| (y - rho * (shift + curve * (rho * rho - 1.0))).abs())
            .collect();
        let spread = 1.5 * median(&mut left.clone()) + 0.02;
        for (trust, left) in trust.iter_mut().zip(left) {
            *trust = 1.0 / (1.0 + (left / spread).powi(2));
        }
    }
    let units = |pixels: f64| {
        let units = (pixels / half * 1e4).clamp(-SHIFT_MAX, SHIFT_MAX);
        (units * 10.0).round() / 10.0 + 0.0
    };
    let found = Shift {
        shift: units(shift),
        curve: units(curve),
    };
    let most = (0..=20)
        .map(|at| (found.at(f64::from(at) / 20.0) * half).abs())
        .fold(0.0, f64::max);
    Some(if most < VISIBLE {
        Shift {
            shift: 0.0,
            curve: 0.0,
        }
    } else {
        found
    })
}

/// Red's and blue's shifts, or `None` when neither can be measured. One alone that cannot is left
/// where it is.
fn shifts(read: &RegionRead) -> Option<[Shift; 2]> {
    let half = half_diagonal(read.stage);
    let [red, blue] = [1, 3].map(|place| {
        let points: Vec<_> = read
            .measures
            .iter()
            .filter(|values| values[place + 1] > 0.0)
            .map(|values| (values[0], values[place], values[place + 1]))
            .collect();
        fitted(&points, half)
    });
    let none = Shift {
        shift: 0.0,
        curve: 0.0,
    };
    (red.is_some() || blue.is_some()).then(|| [red.unwrap_or(none), blue.unwrap_or(none)])
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAGE: Stage = Stage {
        width: 960,
        height: 640,
    };

    /// Soft-edged tiles of two greys, whose red and blue lie outward by `red` and `blue`.
    fn picture(red: Shift, blue: Shift) -> Vec<[f32; 3]> {
        let half = half_diagonal(STAGE);
        let shade = |x: f64, y: f64| {
            let (u, v) = (0.9 * x + 0.43 * y, 0.9 * y - 0.43 * x);
            0.3 + 0.2 * (4.0 * (u / 7.0).sin()).tanh() * (4.0 * (v / 9.0).cos()).tanh()
        };
        (0..STAGE.height)
            .flat_map(|y| (0..STAGE.width).map(move |x| (x, y)))
            .map(|(x, y)| {
                let x = f64::from(x) + 0.5 - f64::from(STAGE.width) / 2.0;
                let y = f64::from(y) + 0.5 - f64::from(STAGE.height) / 2.0;
                let radius = x.hypot(y);
                // The displacement is small and smooth, so where it is read is where it lands.
                let at = |shift: Shift| 1.0 - shift.at(radius / half) * half / radius;
                let (r, b) = (at(red), at(blue));
                [
                    shade(x * r, y * r) as f32,
                    shade(x, y) as f32,
                    0.8 * shade(x * b, y * b) as f32,
                ]
            })
            .collect()
    }

    fn read(pixels: &[[f32; 3]]) -> RegionRead {
        let side = block_side(STAGE);
        let size = [STAGE.width.div_ceil(side), STAGE.height.div_ceil(side)];
        let measures = (0..size[0] * size[1])
            .map(|block| {
                let (x0, y0) = (block % size[0] * side, block / size[0] * side);
                measured(&Block {
                    stage: STAGE,
                    rect: Region {
                        x0,
                        y0,
                        width: side.min(STAGE.width - x0),
                        height: side.min(STAGE.height - y0),
                    },
                    linear: &pixels[(y0 * STAGE.width + x0) as usize..],
                    stride: STAGE.width as usize,
                })
            })
            .collect();
        RegionRead {
            stage: STAGE,
            rect: Region {
                x0: 0,
                y0: 0,
                width: STAGE.width,
                height: STAGE.height,
            },
            reduction: side,
            size,
            linear: Vec::new(),
            measures,
            answered: crate::tiles::Answered::reference(None),
        }
    }

    fn shift(shift: f64, curve: f64) -> Shift {
        Shift { shift, curve }
    }

    /// The half-diagonal is 577 pixels, so 30 is 1.7 pixels at the corner.
    #[test]
    fn each_planes_shift_is_found_to_a_tenth_of_a_pixel() {
        for (red, blue) in [
            (shift(26.0, 0.0), shift(-18.0, 0.0)),
            (shift(10.0, 24.0), shift(24.0, 0.0)),
        ] {
            let [r, b] = shifts(&read(&picture(red, blue))).unwrap();
            for (found, given) in [(r, red), (b, blue)] {
                for at in 1..=20 {
                    let rho = f64::from(at) / 20.0;
                    let off = (found.at(rho) - given.at(rho)) * half_diagonal(STAGE);
                    assert!(off.abs() < 0.1, "{found:?} for {given:?}: {off} at {rho}");
                }
            }
        }
    }

    #[test]
    fn a_photograph_without_fringes_answers_zero_and_a_smooth_one_nothing() {
        let still = shift(0.0, 0.0);
        assert_eq!(shifts(&read(&picture(still, still))), Some([still, still]));
        let smooth: Vec<[f32; 3]> = (0..STAGE.width * STAGE.height)
            .map(|at| [0.2 + 0.5 * (at / STAGE.width) as f32 / 640.0; 3])
            .collect();
        assert_eq!(shifts(&read(&smooth)), None);
    }
}
