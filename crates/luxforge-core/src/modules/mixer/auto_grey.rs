//! Auto black and white: the mix that keeps apart, as greys, the colours the photograph keeps
//! apart (`docs/design/black-and-white.md`, "Auto").
//!
//! Two places that differ in colour should differ in grey, the warmer the lighter. Each pair of
//! places asks for a difference, the mix's first-order effect on a pixel is linear in its eight sliders,
//! and the mix that answers all the pairs best is one small least-squares solve.
use super::{GREY_FIELDS, MIXER_EFFECT, MONOCHROME, MixerModule, SET_MIXER, unit};
use crate::{
    ActionDescriptor, ActionInput, ActionPlan, AnalysisAction, Error, Region, StageContext,
    ToolModule,
    colour::oklab,
    tiles::region::{RegionRead, RegionRequest, RegionStage},
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub(super) const ID: &str = "auto-black-and-white";

const COUNT: usize = unit::RANGE_COUNT;
/// The long side the stage is reduced to at most.
const SIDE: u32 = 256;
/// How much lighter a warmer colour's grey should be, for its difference in Oklab chroma.
const CHROMA: f64 = 1.0;
/// Moving a slider costs this much for each pair, so a mix moves only as far as it pays.
const COST: f64 = 1e-4;
/// How firmly the picture keeps its mean lightness.
const MEAN: f64 = 0.5;
/// The strongest slider it suggests.
const LIMIT: f64 = 60.0;

pub(super) fn descriptor() -> ActionDescriptor {
    let mut descriptor = ActionDescriptor::new(
        ID,
        "Auto black & white",
        "Converts the photograph to black and white and sets the eight mix sliders absolutely on the global Colour mixer layer, so that colours that differ stay apart as greys, in one undoable entry. Leaves the HSL, grading and calibration fields unchanged; repeats are no-ops. Analysis runs off the catalog owner. Refuses mask targets, drafts and historical selection.",
    );
    descriptor.analysis = Some(AnalysisAction {
        query: ID.into(),
        writes: BTreeMap::from([(
            SET_MIXER.into(),
            std::iter::once(MONOCHROME)
                .chain(GREY_FIELDS)
                .map(str::to_owned)
                .collect(),
        )]),
    });
    descriptor
}

pub(super) fn query_descriptor() -> ActionDescriptor {
    ActionDescriptor::new(
        ID,
        "Auto black & white",
        "Finds the black and white mix that keeps the photograph's different colours apart as greys, without committing: returns the eight mix fields. It reads the stage the Colour mixer layer receives, so the answer does not depend on the values already set. A photograph without colour gives zeros.",
    )
}

fn global(context: &StageContext<'_>) -> Result<(), Error> {
    if context.target.is_some() {
        return Err(Error::validation(
            "Auto black & white applies to the photo's global Colour mixer layer",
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
    MixerModule::new().plan(
        &ActionInput {
            action_id: SET_MIXER.into(),
            parameters: std::iter::once((MONOCHROME.to_owned(), json!(true)))
                .chain(GREY_FIELDS.map(|name| (name.to_owned(), answer[name].clone())))
                .collect(),
        },
        context,
    )
}

pub(super) fn query(context: &StageContext<'_>) -> Result<Value, Error> {
    global(context)?;
    let index = match context.own_layer(MIXER_EFFECT)? {
        Some((index, _)) => index,
        None => context.insertion_index_for(MIXER_EFFECT),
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
        reduction: stage
            .width
            .max(stage.height)
            .div_ceil(SIDE)
            .next_power_of_two(),
        mode: None,
        measure: None,
    })?;
    let mix = mix(&read);
    Ok(Value::Object(
        GREY_FIELDS
            .into_iter()
            .zip(mix)
            .map(|(name, value)| (name.to_owned(), json!(value)))
            .collect(),
    ))
}

/// One place of the picture: its Oklab colour, and how much lightness each slider adds to its grey
/// at 100, to first order.
struct Place {
    l: f64,
    a: f64,
    b: f64,
    moves: [f64; COUNT],
}

impl Place {
    fn of(linear: [f64; 3]) -> Self {
        let lab = oklab::to_oklab(linear.map(|value| value.clamp(0.0, 1.0) as f32));
        let l = f64::from(lab.l).clamp(0.0, 1.0);
        // The slope at no movement of the response `L^(2^-m)`.
        let slope = if l > 0.0 {
            -std::f64::consts::LN_2 * l * l.ln()
        } else {
            0.0
        };
        Self {
            l,
            a: f64::from(lab.a),
            b: f64::from(lab.b),
            moves: unit::grey_shares(lab).map(|share| f64::from(share) * unit::GREY_GAIN * slope),
        }
    }
}

/// The difference in grey two places should show: their difference in lightness, and the warmer one
/// lighter by its difference in colour, as a yellow or orange filter on the lens makes it.
fn wanted(one: &Place, other: &Place) -> f64 {
    let warmer = 0.5 * (one.a - other.a) + 0.87 * (one.b - other.b);
    one.l - other.l + CHROMA * warmer
}

fn mix(read: &RegionRead) -> [f64; COUNT] {
    let places: Vec<Place> = read
        .linear
        .iter()
        .map(|linear| Place::of(*linear))
        .collect();
    let (count, width) = (places.len(), read.size[0] as usize);
    if count < 2 {
        return [0.0; COUNT];
    }
    let mut normal = [[0.0; COUNT]; COUNT];
    let mut right = [0.0; COUNT];
    let mut mean = [0.0; COUNT];
    // Each place with one nearby, whose edge the eye compares, and one anywhere.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut pairs = 0.0;
    for (at, place) in places.iter().enumerate() {
        for (sum, moves) in mean.iter_mut().zip(place.moves) {
            *sum += moves / count as f64;
        }
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let far = (state >> 33) as usize % count;
        for other in [at + 6 * width + 4, far] {
            let Some(other) = places.get(other) else {
                continue;
            };
            pairs += 1.0;
            let row: [f64; COUNT] = std::array::from_fn(|i| place.moves[i] - other.moves[i]);
            let missing = wanted(place, other) - (place.l - other.l);
            for i in 0..COUNT {
                right[i] += row[i] * missing;
                for j in 0..COUNT {
                    normal[i][j] += row[i] * row[j];
                }
            }
        }
    }
    for i in 0..COUNT {
        normal[i][i] += COST * pairs;
        for j in 0..COUNT {
            normal[i][j] += MEAN * pairs * mean[i] * mean[j];
        }
    }
    solve(normal, right).map(|value| (100.0 * value).clamp(-LIMIT, LIMIT).round() + 0.0)
}

/// The solution of a symmetric positive definite system, by elimination.
fn solve(mut matrix: [[f64; COUNT]; COUNT], mut right: [f64; COUNT]) -> [f64; COUNT] {
    for pivot in 0..COUNT {
        for row in pivot + 1..COUNT {
            let factor = matrix[row][pivot] / matrix[pivot][pivot];
            let above = matrix[pivot];
            for (value, above) in matrix[row].iter_mut().zip(above).skip(pivot) {
                *value -= factor * above;
            }
            right[row] -= factor * right[pivot];
        }
    }
    let mut solution = [0.0; COUNT];
    for row in (0..COUNT).rev() {
        let known: f64 = (row + 1..COUNT)
            .map(|column| matrix[row][column] * solution[column])
            .sum();
        solution[row] = (right[row] - known) / matrix[row][row];
    }
    solution
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Stage, tiles::Answered};

    fn read(colour: impl Fn(u32, u32) -> [f64; 3]) -> RegionRead {
        let (width, height) = (96, 64);
        RegionRead {
            stage: Stage { width, height },
            rect: Region {
                x0: 0,
                y0: 0,
                width,
                height,
            },
            reduction: 1,
            size: [width, height],
            linear: (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .map(|(x, y)| colour(x, y))
                .collect(),
            measures: Vec::new(),
            answered: Answered::reference(None),
        }
    }

    /// Red petals and green leaves of one lightness, which no mix at all renders as one grey.
    #[test]
    fn colours_of_one_lightness_come_apart_as_greys() {
        let (petal, leaf) = ([0.42, 0.06, 0.05], [0.09, 0.20, 0.05]);
        let picture = read(|x, y| {
            if (x / 8 + y / 8) % 2 == 0 {
                petal
            } else {
                leaf
            }
        });
        let mix = mix(&picture);
        let grey = |mix: [f64; COUNT], linear: [f64; 3]| {
            let stage = unit::Monochrome::new(mix);
            f64::from(
                stage
                    .apply(oklab::to_oklab(linear.map(|value| value as f32)))
                    .l,
            )
        };
        let apart = |mix| (grey(mix, petal) - grey(mix, leaf)).abs();
        assert!(apart([0.0; COUNT]) < 0.03);
        assert!(apart(mix) > 0.06, "{mix:?}: {}", apart(mix));
        assert!(grey(mix, petal) > grey(mix, leaf), "the warmer is lighter");
    }

    #[test]
    fn a_picture_without_colour_and_colours_it_does_not_hold_are_left_at_zero() {
        assert_eq!(mix(&read(|x, _| [f64::from(x) / 96.0; 3])), [0.0; COUNT]);
        let sky = mix(&read(
            |x, _| {
                if x < 48 { [0.12, 0.25, 0.6] } else { [0.35; 3] }
            },
        ));
        assert_eq!(sky[0..3], [0.0; 3], "{sky:?}");
        assert!(sky[5] < -5.0, "a blue sky darkens beside grey: {sky:?}");
    }
}
