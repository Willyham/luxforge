//! Auto upright: the vertical keystone that makes the picture's converging uprights parallel
//! (`docs/design/auto-upright.md`).
//!
//! It is Auto straighten's line search with the keystone as a second unknown: every edge near
//! vertical is carried through the correction a value would make, and the value whose uprights
//! gather into the longest lines at one shared tilt wins. The shared tilt is the crop's to level,
//! so it is searched and not reported.
use super::{PERSPECTIVE_EFFECT, PerspectiveModule};
use crate::{
    ActionDescriptor, ActionInput, ActionPlan, AnalysisAction, AnalysisRefusal, Error, Region,
    StageContext, ToolModule,
    modules::crop::level::{Edge, edges},
    tiles::region::{RegionRead, RegionRequest, RegionStage},
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub(super) const ID: &str = "auto-upright";

/// The long side the stage is reduced to at most before the search.
const SIDE: u32 = 1024;
/// The strongest value it suggests: beyond it the picture is looking up on purpose.
const LIMIT: i64 = 80;
/// The tilt the uprights may share, in degrees.
const TILT: f64 = 6.0;
/// The shortest line that counts, as a fraction of the height.
const LINE: f64 = 0.08;
/// The falls of the preference for a small value and for a small shared tilt. One leaning line
/// can be stood up by either, and the tilt is the cheaper explanation.
const VALUE_PRIOR: f64 = 150.0;
const TILT_PRIOR: f64 = 10.0;
/// How far an edge's corrected tilt may lie from a line it votes for, in degrees.
const SPREAD: f64 = 3.0;
/// The least score that uprights are believed at. Trees and grass reach 0.003 on photographs; the
/// weakest real building reaches 0.05.
const EVIDENCE: f64 = 0.01;
/// How much better than no correction a value must do to be suggested.
const GAIN: f64 = 1.1;

pub(super) fn descriptor() -> ActionDescriptor {
    let mut descriptor = ActionDescriptor::new(
        ID,
        "Auto upright",
        "Sets Vertical absolutely to the keystone that makes the photograph's upright lines parallel, in one undoable entry, and leaves Horizontal unchanged. Uprights that are already parallel give 0. Analysis runs off the catalog owner. Refuses drafts, historical selection and a photograph without long enough upright lines.",
    );
    descriptor.preset = false;
    descriptor.analysis = Some(AnalysisAction {
        query: ID.into(),
        writes: BTreeMap::from([("set-perspective".into(), vec!["vertical".to_owned()])]),
    });
    descriptor
}

pub(super) fn query_descriptor() -> ActionDescriptor {
    ActionDescriptor::new(
        ID,
        "Auto upright",
        "Finds the Vertical value that makes the photograph's upright lines parallel, without committing: returns vertical. It reads the stage the Perspective layer receives, so the answer does not depend on the values already set. Refuses a photograph without long enough upright lines.",
    )
}

pub(super) fn plan(input: &ActionInput, context: &StageContext<'_>) -> Result<ActionPlan, Error> {
    if input.action_id != ID {
        return Err(Error::validation(format!(
            "unknown action {}",
            input.action_id
        )));
    }
    let answer = context.questions.query(ID, &Map::new())?;
    PerspectiveModule::new().plan(
        &ActionInput {
            action_id: "set-perspective".into(),
            parameters: Map::from_iter([("vertical".to_owned(), answer["vertical"].clone())]),
        },
        context,
    )
}

pub(super) fn query(context: &StageContext<'_>) -> Result<Value, Error> {
    let index = match context.own_layer(PERSPECTIVE_EFFECT)? {
        Some((index, _)) => index,
        None => context.insertion_index_for(PERSPECTIVE_EFFECT),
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
    match vertical(&read) {
        Some(value) => Ok(json!({"vertical": value})),
        None => Err(AnalysisRefusal::new(
            "no-upright-lines",
            "Auto upright: no upright lines long enough to go by",
        )
        .into()),
    }
}

/// The search over one picture's upright edges.
struct Search {
    edges: Vec<Edge>,
    /// Half the long side, the unit of the keystone's coordinates.
    unit: f64,
    least: f64,
    height: f64,
    reach: usize,
}

impl Search {
    /// The edges as `value` leaves them: their place and their tilt in degrees.
    fn corrected(&self, value: f64) -> Vec<(f64, f64, f64, f64)> {
        let v = value / 400.0;
        self.edges
            .iter()
            .map(|edge| {
                // `render::map`'s keystone, without the cover zoom that every value shares.
                let (x, y) = (edge.x / self.unit, edge.y / self.unit);
                let scale = 1.0 + v * y;
                let (sin, cos) = edge.tilt.to_radians().sin_cos();
                let across = -sin * scale - x * v * cos;
                let down = cos * scale - y * v * cos;
                (
                    edge.x / scale,
                    edge.y / scale,
                    (-across / down).atan().to_degrees(),
                    edge.vote,
                )
            })
            .collect()
    }

    /// How well the corrected edges gather into long lines at `tilt`.
    fn score(&self, corrected: &[(f64, f64, f64, f64)], tilt: f64, votes: &mut Vec<f64>) -> f64 {
        votes.clear();
        votes.resize(self.reach, 0.0);
        let (sin, cos) = tilt.to_radians().sin_cos();
        for &(x, y, own, vote) in corrected {
            if (own - tilt).abs() > SPREAD {
                continue;
            }
            let place = x * cos + y * sin + self.reach as f64 / 2.0;
            let bin = place as usize;
            if place < 0.0 || bin + 1 >= self.reach {
                continue;
            }
            let part = place - bin as f64;
            votes[bin] += vote * (1.0 - part);
            votes[bin + 1] += vote * part;
        }
        // Less than the square, so several shorter uprights outweigh the single longest, which any
        // value can stand up alone.
        let lines: f64 = votes
            .iter()
            .map(|run| (run - self.least).max(0.0).powf(1.5))
            .sum();
        lines / self.height.powf(1.5) * (-0.5 * (tilt / TILT_PRIOR).powi(2)).exp()
    }

    /// The best score `value` reaches at the tilts from `from` to `to`, and its tilt.
    fn best(&self, value: i64, from: f64, to: f64, step: f64, votes: &mut Vec<f64>) -> (f64, f64) {
        let corrected = self.corrected(value as f64);
        let prior = (-0.5 * (value as f64 / VALUE_PRIOR).powi(2)).exp();
        let count = ((to - from) / step).round() as usize;
        (0..=count)
            .map(|at| from + at as f64 * step)
            .map(|tilt| (self.score(&corrected, tilt, votes) * prior, tilt))
            .fold(
                (0.0, 0.0),
                |best, next| if next.0 > best.0 { next } else { best },
            )
    }
}

/// The Vertical value that makes the uprights of `read` parallel, or `None` when it has no upright
/// line long enough.
fn vertical(read: &RegionRead) -> Option<i64> {
    let [width, height] = read.size.map(|side| side as usize);
    if width < 16 || height < 16 {
        return None;
    }
    let mut upright = edges(read, width, height, |_| 1.0);
    upright.retain(|edge| edge.vertical);
    let search = Search {
        edges: upright,
        unit: width.max(height) as f64 / 2.0,
        least: (LINE * height as f64).max(8.0),
        height: height as f64,
        // A value of 100 stretches one side by a third.
        reach: 2 * (width + height),
    };
    let mut votes = Vec::new();
    let (untouched, _) = search.best(0, -TILT, TILT, 0.1, &mut votes);
    let mut best = (untouched, 0, 0.0);
    for value in (-LIMIT..=LIMIT).step_by(4) {
        let (score, tilt) = search.best(value, -TILT, TILT, 0.5, &mut votes);
        if score > best.0 {
            best = (score, value, tilt);
        }
    }
    let (_, coarse, tilt) = best;
    for value in (coarse - 3).max(-LIMIT)..=(coarse + 3).min(LIMIT) {
        let (score, tilt) = search.best(value, tilt - 0.5, tilt + 0.5, 0.1, &mut votes);
        if score > best.0 {
            best = (score, value, tilt);
        }
    }
    if best.0 < EVIDENCE {
        return None;
    }
    Some(if best.0 < untouched * GAIN { 0 } else { best.1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Stage, tiles::Answered};

    const WIDTH: u32 = 480;
    const HEIGHT: u32 = 320;

    /// Dark bars on light whose edges `keystone` makes upright after a turn of `lean` degrees.
    fn building(keystone: f64, lean: f64) -> RegionRead {
        let unit = f64::from(WIDTH.max(HEIGHT)) / 2.0;
        let v = keystone / 400.0;
        let shade = |x: f64, y: f64| {
            let scale = 1.0 + v * y / unit;
            let (sin, cos) = lean.to_radians().sin_cos();
            let across = x / scale * cos + y / scale * sin;
            if (across / 45.0).rem_euclid(1.0) < 0.4 {
                0.05
            } else {
                0.6
            }
        };
        picture(shade)
    }

    fn picture(shade: impl Fn(f64, f64) -> f64) -> RegionRead {
        let linear = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
            .map(|(x, y)| {
                let mean = (0..16)
                    .map(|at| {
                        let (dx, dy) = (f64::from(at % 4), f64::from(at / 4));
                        shade(
                            f64::from(x) + (dx + 0.5) / 4.0 - f64::from(WIDTH) / 2.0,
                            f64::from(y) + (dy + 0.5) / 4.0 - f64::from(HEIGHT) / 2.0,
                        )
                    })
                    .sum::<f64>()
                    / 16.0;
                [mean; 3]
            })
            .collect();
        read(linear)
    }

    fn read(linear: Vec<[f64; 3]>) -> RegionRead {
        let stage = Stage {
            width: WIDTH,
            height: HEIGHT,
        };
        RegionRead {
            stage,
            rect: Region {
                x0: 0,
                y0: 0,
                width: WIDTH,
                height: HEIGHT,
            },
            reduction: 1,
            size: [WIDTH, HEIGHT],
            linear,
            measures: Vec::new(),
            answered: Answered::reference(None),
        }
    }

    #[test]
    fn converging_uprights_give_the_value_that_makes_them_parallel() {
        for (keystone, lean) in [(30.0, 0.0), (-45.0, 0.0), (60.0, 0.0), (24.0, 2.0)] {
            let found = vertical(&building(keystone, lean)).unwrap();
            assert!(
                (found as f64 - keystone).abs() <= 3.0,
                "{keystone} at {lean}: {found}"
            );
        }
    }

    #[test]
    fn parallel_uprights_are_left_alone_even_when_they_lean() {
        assert_eq!(vertical(&building(0.0, 0.0)), Some(0));
        assert_eq!(vertical(&building(0.0, 3.0)), Some(0));
    }

    /// One leaning line says nothing about convergence: straightening is the crop's.
    #[test]
    fn a_single_leaning_line_is_not_a_keystone() {
        let line = picture(|x, y| if x + 0.05 * y < 90.0 { 0.05 } else { 0.6 });
        assert_eq!(vertical(&line), Some(0));
    }

    #[test]
    fn a_picture_without_uprights_answers_nothing() {
        assert_eq!(vertical(&picture(|_, _| 0.3)), None);
        let horizon = picture(|_, y| if y < 0.0 { 0.6 } else { 0.1 });
        assert_eq!(vertical(&horizon), None);
    }
}
