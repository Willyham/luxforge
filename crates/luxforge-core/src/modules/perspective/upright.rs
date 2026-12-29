//! Auto upright and Full upright: the correction that stands the picture's uprights up, and with
//! Full the one that levels its receding levels too (`docs/design/auto-upright.md`).
//!
//! It is Auto straighten's line search with the keystone as a second unknown: every edge near
//! vertical is carried through the correction a value would make, and the value whose uprights
//! gather into the longest lines at one shared tilt wins. Rotate takes that tilt back. Full then
//! searches the one keystone left that keeps those uprights parallel, for the picture's levels.
use super::PerspectiveModule;
use crate::{
    ActionDescriptor, ActionInput, ActionPlan, AnalysisAction, AnalysisRefusal, Error, Region,
    StageContext, ToolModule,
    modules::crop::level::{Edge, edges},
    render::MAX_PERSPECTIVE_TURN,
    tiles::region::{RegionRead, RegionRequest, RegionStage},
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub(super) const ID: &str = "auto-upright";
pub(super) const FULL: &str = "full-upright";

/// The long side the stage is reduced to at most before the search.
const SIDE: u32 = 1024;
/// The strongest value it suggests: beyond it the picture is looking up on purpose.
const LIMIT: i64 = 80;
/// The strongest it suggests across the uprights: the slider's end, since a wall seen aside often
/// asks for more and is nearer square there.
const ACROSS: i64 = 100;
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

pub(super) const AUTO_LABEL: &str = "Auto upright";
pub(super) const FULL_LABEL: &str = "Full upright";

pub(super) fn descriptors() -> [ActionDescriptor; 2] {
    [
        (
            ID,
            AUTO_LABEL,
            "Sets Vertical and Rotate absolutely so that the photograph's upright lines stand parallel and upright, in one undoable entry, and leaves Horizontal unchanged. A straightened crop keeps its angle, which Rotate allows for. Analysis runs off the catalog owner. Refuses drafts, historical selection and a photograph without long enough upright lines.",
            &["vertical", "rotate"][..],
        ),
        (
            FULL,
            FULL_LABEL,
            "Sets Horizontal, Vertical and Rotate absolutely so that the photograph's upright lines stand upright and its receding levels lie level, in one undoable entry. Without long enough levels it corrects what auto-upright does, with Horizontal 0. A straightened crop keeps its angle, which Rotate allows for. Analysis runs off the catalog owner. Refuses drafts, historical selection and a photograph without long enough upright lines.",
            &["horizontal", "vertical", "rotate"][..],
        ),
    ]
    .map(|(id, label, notes, fields)| {
        let mut descriptor = ActionDescriptor::new(id, label, notes);
        descriptor.preset = false;
        descriptor.analysis = Some(AnalysisAction {
            query: id.into(),
            writes: BTreeMap::from([(
                "set-perspective".into(),
                fields.iter().map(|field| (*field).to_owned()).collect(),
            )]),
        });
        descriptor
    })
}

pub(super) fn query_descriptors() -> [ActionDescriptor; 2] {
    [
        ActionDescriptor::new(
            ID,
            AUTO_LABEL,
            "Finds the Vertical and Rotate that make the photograph's upright lines parallel and upright, without committing: returns vertical and rotate. It reads the stage the Perspective layer receives, so the answer depends neither on the values already set nor on a straightened crop, whose angle the action takes from rotate. Refuses a photograph without long enough upright lines.",
        ),
        ActionDescriptor::new(
            FULL,
            FULL_LABEL,
            "Finds the Horizontal, Vertical and Rotate that square the photograph's uprights and receding levels, without committing: returns horizontal, vertical and rotate, read as auto-upright's are. Refuses a photograph without long enough upright lines.",
        ),
    ]
}

pub(super) fn plan(input: &ActionInput, context: &StageContext<'_>) -> Result<ActionPlan, Error> {
    let id = input.action_id.as_str();
    if ![ID, FULL].contains(&id) {
        return Err(Error::validation(format!("unknown action {id}")));
    }
    let Value::Object(mut parameters) = context.questions.query(id, &Map::new())? else {
        return Err(Error::internal("the upright search answered no fields"));
    };
    let (_, next) = super::place(context)?;
    let found = parameters["rotate"].as_f64().unwrap_or_default();
    let rotate = found - context.questions.turn_after(next)?.to_degrees();
    if rotate.abs() > MAX_PERSPECTIVE_TURN {
        return Err(Error::validation(
            "Upright: the crop's angle leaves more to turn back than Rotate can",
        ));
    }
    parameters.insert("rotate".into(), json!(twentieth(rotate)));
    PerspectiveModule::new().plan(
        &ActionInput {
            action_id: "set-perspective".into(),
            parameters,
        },
        context,
    )
}

/// To Rotate's fine step. `+ 0.0` keeps a value that rounds to nothing from reading as negative
/// zero.
pub(super) fn twentieth(degrees: f64) -> f64 {
    (degrees * 20.0).round() / 20.0 + 0.0
}

pub(super) fn query(id: &str, context: &StageContext<'_>) -> Result<Value, Error> {
    let (index, _) = super::place(context)?;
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
    let full = id == FULL;
    let Some(found) = upright(&read, full) else {
        return Err(AnalysisRefusal::new(
            "no-upright-lines",
            "Upright: no upright lines long enough to go by",
        )
        .into());
    };
    let mut answer = json!({"vertical": found.vertical, "rotate": twentieth(-found.tilt)});
    if full {
        answer["horizontal"] = json!(found.horizontal);
    }
    Ok(answer)
}

/// What squares a picture: the keystones as the sliders hold them, and the clockwise tilt in
/// degrees that its uprights share once those are applied.
#[derive(Debug, PartialEq)]
struct Found {
    horizontal: i64,
    vertical: i64,
    tilt: f64,
}

/// An edge once a keystone is applied: its place in reduced pixels, its tilt in degrees and its
/// vote.
struct Corrected {
    x: f64,
    y: f64,
    tilt: f64,
    vote: f64,
}

/// The search over a picture's edges near one axis.
struct Search {
    edges: Vec<Edge>,
    vertical: bool,
    /// Half the long side, the unit of the keystone's coordinates.
    unit: f64,
    /// The side the lines run along.
    side: f64,
    least: f64,
    reach: usize,
}

impl Search {
    fn new(edges: Vec<Edge>, vertical: bool, width: usize, height: usize) -> Self {
        let side = if vertical { height } else { width } as f64;
        Self {
            edges,
            vertical,
            unit: width.max(height) as f64 / 2.0,
            side,
            least: (LINE * side).max(8.0),
            // A value of 100 stretches one side by a third.
            reach: 2 * (width + height),
        }
    }

    /// The edges as the keystones `h` and `v`, in slider values, leave them.
    fn corrected(&self, h: f64, v: f64) -> Vec<Corrected> {
        let (h, v) = (h / 400.0, v / 400.0);
        self.edges
            .iter()
            .map(|edge| {
                // `render::map`'s keystone, without the cover zoom that every value shares.
                let (x, y) = (edge.x / self.unit, edge.y / self.unit);
                let scale = 1.0 + h * x + v * y;
                let (sin, cos) = edge.tilt.to_radians().sin_cos();
                // Along the edge's line, and how the scale grows that way.
                let (along_x, along_y) = if self.vertical {
                    (-sin, cos)
                } else {
                    (cos, sin)
                };
                let grows = h * along_x + v * along_y;
                let across = along_x * scale - x * grows;
                let down = along_y * scale - y * grows;
                let slope = if self.vertical {
                    -across / down
                } else {
                    down / across
                };
                Corrected {
                    x: edge.x / scale,
                    y: edge.y / scale,
                    tilt: slope.atan().to_degrees(),
                    vote: edge.vote,
                }
            })
            .collect()
    }

    /// How well the corrected edges gather into long lines at `tilt`.
    fn score(&self, corrected: &[Corrected], tilt: f64, votes: &mut Vec<f64>) -> f64 {
        votes.clear();
        votes.resize(self.reach, 0.0);
        let (sin, cos) = tilt.to_radians().sin_cos();
        for edge in corrected {
            if (edge.tilt - tilt).abs() > SPREAD {
                continue;
            }
            let offset = if self.vertical {
                edge.x * cos + edge.y * sin
            } else {
                edge.y * cos - edge.x * sin
            };
            let place = offset + self.reach as f64 / 2.0;
            let bin = place as usize;
            if place < 0.0 || bin + 1 >= self.reach {
                continue;
            }
            let part = place - bin as f64;
            votes[bin] += edge.vote * (1.0 - part);
            votes[bin + 1] += edge.vote * part;
        }
        // Less than the square, so several shorter lines outweigh the single longest, which any
        // value can stand up alone.
        let lines: f64 = votes
            .iter()
            .map(|run| (run - self.least).max(0.0).powf(1.5))
            .sum();
        lines / self.side.powf(1.5) * (-0.5 * (tilt / TILT_PRIOR).powi(2)).exp()
    }

    /// The best score Vertical `value` reaches at the tilts from `from` to `to`, and its tilt.
    fn best(&self, value: i64, from: f64, to: f64, step: f64, votes: &mut Vec<f64>) -> (f64, f64) {
        let corrected = self.corrected(0.0, value as f64);
        let count = ((to - from) / step).round() as usize;
        (0..=count)
            .map(|at| from + at as f64 * step)
            .map(|tilt| (self.score(&corrected, tilt, votes) * prior(value), tilt))
            .fold(
                (0.0, 0.0),
                |best, next| if next.0 > best.0 { next } else { best },
            )
    }
}

fn prior(value: i64) -> f64 {
    (-0.5 * (value as f64 / VALUE_PRIOR).powi(2)).exp()
}

/// What stands the uprights of `read` up, and with `full` levels its levels, or `None` when it has
/// no upright line long enough.
fn upright(read: &RegionRead, full: bool) -> Option<Found> {
    let [width, height] = read.size.map(|side| side as usize);
    if width < 16 || height < 16 {
        return None;
    }
    let (uprights, levels) = edges(read, width, height, |_| 1.0)
        .into_iter()
        .partition(|edge| edge.vertical);
    let mut votes = Vec::new();
    let (vertical, tilt) = parallel(&Search::new(uprights, true, width, height), &mut votes)?;
    let auto = Found {
        horizontal: 0,
        vertical,
        tilt,
    };
    if !full {
        return Some(auto);
    }
    let levels = Search::new(levels, false, width, height);
    Some(receding(&levels, &auto, &mut votes).unwrap_or(auto))
}

/// The Vertical that makes the uprights parallel, and the tilt they then share.
fn parallel(search: &Search, votes: &mut Vec<f64>) -> Option<(i64, f64)> {
    let (untouched, lean) = search.best(0, -TILT, TILT, 0.1, votes);
    let mut best = (untouched, 0, lean);
    for value in (-LIMIT..=LIMIT).step_by(4) {
        let (score, tilt) = search.best(value, -TILT, TILT, 0.5, votes);
        if score > best.0 {
            best = (score, value, tilt);
        }
    }
    let (_, coarse, tilt) = best;
    for value in (coarse - 3).max(-LIMIT)..=(coarse + 3).min(LIMIT) {
        let (score, tilt) = search.best(value, tilt - 0.5, tilt + 0.5, 0.1, votes);
        if score > best.0 {
            best = (score, value, tilt);
        }
    }
    if best.0 < EVIDENCE {
        return None;
    }
    Some(if best.0 < untouched * GAIN {
        (0, lean)
    } else {
        (best.1, best.2)
    })
}

/// `auto` with the keystone across its uprights that makes the levels parallel to each other and
/// square to them, or `None` when the levels do not ask for one.
///
/// A keystone along a direction leaves the lines square to it parallel at the tilt they had, so
/// everything found for the uprights stands and one unknown is left.
fn receding(levels: &Search, auto: &Found, votes: &mut Vec<f64>) -> Option<Found> {
    let (sin, cos) = auto.tilt.to_radians().sin_cos();
    let keystone = |value: i64| {
        (
            value as f64 * cos,
            auto.vertical as f64 + value as f64 * sin,
        )
    };
    let mut score = |value: i64| {
        let (h, v) = keystone(value);
        levels.score(&levels.corrected(h, v), auto.tilt, votes) * prior(value)
    };
    let untouched = score(0);
    let mut best = (untouched, 0);
    for value in (-ACROSS..=ACROSS).step_by(4) {
        best = best_of(best, (score(value), value));
    }
    let coarse = best.1;
    for value in (coarse - 3).max(-ACROSS)..=(coarse + 3).min(ACROSS) {
        best = best_of(best, (score(value), value));
    }
    if best.0 < EVIDENCE || best.0 < untouched * GAIN {
        return None;
    }
    let (h, v) = keystone(best.1);
    Some(Found {
        horizontal: h.round() as i64,
        vertical: v.round() as i64,
        tilt: auto.tilt,
    })
}

fn best_of(best: (f64, i64), next: (f64, i64)) -> (f64, i64) {
    if next.0 > best.0 { next } else { best }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Stage, tiles::Answered};

    const WIDTH: u32 = 480;
    const HEIGHT: u32 = 320;

    /// Dark bars on light whose edges `keystone` makes upright after a turn of `lean` degrees.
    fn building(keystone: f64, lean: f64) -> RegionRead {
        facade([0.0, keystone], lean, |across, _| {
            (across / 45.0).rem_euclid(1.0) < 0.4
        })
    }

    /// A picture that the keystones and a turn back of `lean` degrees square, dark where `dark`
    /// says once they have.
    fn facade(keystone: [f64; 2], lean: f64, dark: impl Fn(f64, f64) -> bool) -> RegionRead {
        let unit = f64::from(WIDTH.max(HEIGHT)) / 2.0;
        let [h, v] = keystone.map(|value| value / 400.0);
        let (sin, cos) = lean.to_radians().sin_cos();
        picture(|x, y| {
            let scale = 1.0 + (h * x + v * y) / unit;
            let (x, y) = (x / scale, y / scale);
            if dark(x * cos + y * sin, y * cos - x * sin) {
                0.05
            } else {
                0.6
            }
        })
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
    fn converging_uprights_give_the_correction_that_stands_them_up() {
        for (keystone, lean) in [
            (30.0, 0.0),
            (-45.0, 0.0),
            (60.0, 0.0),
            (24.0, 2.0),
            (0.0, 0.0),
            (0.0, 3.0),
        ] {
            let found = upright(&building(keystone, lean), false).unwrap();
            assert!(
                (found.vertical as f64 - keystone).abs() <= 3.0,
                "{keystone} at {lean}: {found:?}"
            );
            assert!((found.tilt - lean).abs() <= 0.2, "{lean}: {found:?}");
            assert_eq!(found.horizontal, 0);
        }
    }

    /// Windows on a wall seen from below and aside: Full finds both keystones and the turn.
    #[test]
    fn receding_levels_give_the_whole_correction() {
        let windows =
            |x: f64, y: f64| (x / 90.0).rem_euclid(1.0) < 0.5 && (y / 60.0).rem_euclid(1.0) < 0.5;
        for (keystone, lean) in [
            ([40.0, 0.0], 0.0),
            ([-35.0, 25.0], 0.0),
            ([30.0, -30.0], 2.0),
            ([0.0, 30.0], -2.0),
        ] {
            let found = upright(&facade(keystone, lean, windows), true).unwrap();
            assert!(
                (found.horizontal as f64 - keystone[0]).abs() <= 4.0
                    && (found.vertical as f64 - keystone[1]).abs() <= 4.0
                    && (found.tilt - lean).abs() <= 0.3,
                "{keystone:?} at {lean}: {found:?}"
            );
        }
    }

    /// One leaning line says nothing about convergence, so it is turned and not keystoned; and
    /// uprights alone leave Full with nothing to level.
    #[test]
    fn full_and_auto_make_no_keystone_without_lines_that_ask_for_one() {
        let line = picture(|x, y| if x + 0.05 * y < 90.0 { 0.05 } else { 0.6 });
        let found = upright(&line, false).unwrap();
        assert_eq!(found.vertical, 0);
        assert!((found.tilt - 2.86).abs() <= 0.2, "{found:?}");
        let bars = building(30.0, 0.0);
        assert_eq!(upright(&bars, true), upright(&bars, false));
    }

    #[test]
    fn a_picture_without_uprights_answers_nothing() {
        assert_eq!(upright(&picture(|_, _| 0.3), true), None);
        let horizon = picture(|_, y| if y < 0.0 { 0.6 } else { 0.1 });
        assert_eq!(upright(&horizon, true), None);
    }
}
