//! Guided upright: the Horizontal, Vertical and Rotate that make lines a person draws along
//! uprights and levels stand upright and level (`docs/design/guided-upright.md`).
//!
//! Each line gives one equation, its corrected tilt from the axis it lies nearest, and the three
//! values are the least that meet them: two uprights leave Horizontal alone, and one slightly
//! turned corner is a turn rather than a keystone.
use super::{PERSPECTIVE_EFFECT, PerspectiveModule};
use crate::{
    ActionDescriptor, ActionInput, ActionPlan, CanvasInteraction, Control, Error,
    ParameterDescriptor, StageContext, ToolModule, render::MAX_PERSPECTIVE_TURN,
};
use serde_json::{Map, Value, json};

pub(super) const ID: &str = "guided-upright";
const LINES: &str = "lines";
const LABEL: &str = "Guided upright";

const LEAST_LINES: usize = 2;
const MOST_LINES: usize = 4;
/// The shortest line that has a direction, as a fraction of the long side.
const SHORTEST: f64 = 0.01;
/// The weight of the values themselves beside the lines' tilts: enough to choose the least of the
/// values that meet the lines equally, too little to move them off it.
const RIDGE: f64 = 1e-6;
/// How far from its axis a line may stay when a value has reached its limit, in degrees.
const LEFT_OVER: f64 = 1.0;
/// The limits of the three unknowns: the two keystones as the map takes them, and the turn.
const LIMITS: [f64; 3] = [
    0.25,
    0.25,
    MAX_PERSPECTIVE_TURN * std::f64::consts::PI / 180.0,
];

pub(super) fn descriptor() -> ActionDescriptor {
    ActionDescriptor {
        preset: false,
        parameters: vec![
            ParameterDescriptor::points(LINES, 2 * LEAST_LINES, 2 * MOST_LINES)
                .required(true)
                .notes("two to four lines as their ends in turn, so positions 0 and 1 are the first line; each position is [x, y] as fractions of the content stage's width and height, the source after EXIF orientation. A line nearer vertical is made upright and one nearer level is made level"),
        ],
        ..ActionDescriptor::new(
            ID,
            LABEL,
            "Sets Horizontal, Vertical and Rotate absolutely to the least correction that makes the given lines upright or level, in one undoable entry. The lines lie on the content, so the answer does not depend on the values already set. Three or more lines that no correction meets together are met as nearly as one can. Refuses an odd number of positions, a line too short to have a direction, and lines that need a stronger correction than Perspective makes.",
        )
    }
}

pub(super) fn picker() -> Control {
    Control::picker(LABEL).into()
}

pub(super) fn canvas() -> CanvasInteraction {
    CanvasInteraction::DrawLines {
        action: ID.into(),
        lines: LINES.into(),
        title: LABEL.into(),
        shortcut: None,
        icon: None,
    }
}

pub(super) fn plan(input: &ActionInput, context: &StageContext<'_>) -> Result<ActionPlan, Error> {
    let positions: Vec<[f64; 2]> =
        serde_json::from_value(input.parameters.get(LINES).cloned().unwrap_or(Value::Null))
            .map_err(|error| Error::validation(format!("parameter {LINES}: {error}")))?;
    if !positions.len().is_multiple_of(2) {
        return Err(Error::validation(
            "Guided upright: a line has two ends, and the last one has only one",
        ));
    }
    let (index, next) = match context.own_layer(PERSPECTIVE_EFFECT)? {
        Some((index, _)) => (index, index + 1),
        None => {
            let index = context.insertion_index_for(PERSPECTIVE_EFFECT);
            (index, index)
        }
    };
    let map = context.questions.map_before(index)?;
    // A straightened crop turns what this layer makes, so the lines are squared for after it.
    let after = context.questions.turn_after(next)?;
    let (width, height) = (f64::from(map.content.width), f64::from(map.content.height));
    let stage = (f64::from(map.output.width), f64::from(map.output.height));
    let unit = stage.0.max(stage.1) / 2.0;
    let mut placed = Vec::with_capacity(positions.len());
    for [x, y] in positions {
        let (x, y) = map
            .to_output_unbounded(x * width, y * height)
            .map_err(|error| error.error())?;
        placed.push([(x - stage.0 / 2.0) / unit, (y - stage.1 / 2.0) / unit]);
    }
    let lines: Vec<Line> = placed
        .chunks_exact(2)
        .map(|ends| Line::new([ends[0], ends[1]], after))
        .collect::<Result<_, _>>()?;
    let [horizontal, vertical, rotate] = correction(&lines)?;
    PerspectiveModule::new().plan(
        &ActionInput {
            action_id: "set-perspective".into(),
            parameters: Map::from_iter([
                ("horizontal".to_owned(), json!(horizontal as i64)),
                ("vertical".to_owned(), json!(vertical as i64)),
                ("rotate".to_owned(), json!(rotate)),
            ]),
        },
        context,
    )
}

/// A line on the stage Perspective receives, about its centre in halves of its long side.
struct Line {
    ends: [[f64; 2]; 2],
    upright: bool,
    /// The clockwise turn the layers after Perspective add, in radians.
    after: f64,
}

impl Line {
    fn new(ends: [[f64; 2]; 2], after: f64) -> Result<Self, Error> {
        let (x, y) = (ends[1][0] - ends[0][0], ends[1][1] - ends[0][1]);
        let across = (x * after.cos() - y * after.sin()).abs();
        let down = (x * after.sin() + y * after.cos()).abs();
        if across.hypot(down) < 2.0 * SHORTEST {
            return Err(Error::validation(
                "Guided upright: a line is too short to have a direction",
            ));
        }
        Ok(Self {
            ends,
            upright: down >= across,
            after,
        })
    }

    /// Its tilt from its axis once corrected, in radians. The keystone is `render::map`'s, without
    /// the cover zoom, which turns nothing.
    fn tilt(&self, [h, v, turn]: [f64; 3]) -> f64 {
        let [a, b] = self.ends.map(|[x, y]| {
            let scale = 1.0 + h * x + v * y;
            [x / scale, y / scale]
        });
        let (across, down) = (b[0] - a[0], b[1] - a[1]);
        if self.upright {
            self.after + turn - (across / down).atan()
        } else {
            self.after + turn + (down / across).atan()
        }
    }
}

/// The least of the values that meet `lines`, the unknowns `held` marks staying where `from` has
/// them, and whether a limit stopped one.
fn meet(lines: &[Line], from: [f64; 3], held: [bool; 3]) -> ([f64; 3], bool) {
    let mut at = from;
    let mut limited = false;
    for _ in 0..40 {
        // The normal equations of the tilts and the ridge.
        let mut normal = [[0.0; 3]; 3];
        let mut pull = [0.0; 3];
        for line in lines {
            let tilt = line.tilt(at);
            let slope: [f64; 3] = std::array::from_fn(|unknown| {
                let step = 1e-6;
                let (mut less, mut more) = (at, at);
                less[unknown] -= step;
                more[unknown] += step;
                (line.tilt(more) - line.tilt(less)) / (2.0 * step)
            });
            for row in 0..3 {
                pull[row] -= slope[row] * tilt;
                for column in 0..3 {
                    normal[row][column] += slope[row] * slope[column];
                }
            }
        }
        for unknown in 0..3 {
            normal[unknown][unknown] += RIDGE;
            pull[unknown] -= RIDGE * at[unknown];
        }
        // An unknown the step would push past its limit stays there and the others make up for it.
        let mut fixed = held;
        limited = false;
        let step = loop {
            let step = solve(normal, pull, fixed);
            let Some(stopped) = (0..3).find(|&unknown| {
                !fixed[unknown]
                    && at[unknown].abs() >= LIMITS[unknown]
                    && step[unknown] * at[unknown] > 0.0
            }) else {
                break step;
            };
            fixed[stopped] = true;
            limited = true;
        };
        for unknown in 0..3 {
            at[unknown] = (at[unknown] + step[unknown]).clamp(-LIMITS[unknown], LIMITS[unknown]);
        }
        if step.iter().all(|step| step.abs() < 1e-10) {
            break;
        }
    }
    (at, limited)
}

/// The step that `normal` and `pull` ask of the unknowns not `fixed`, by elimination. The ridge
/// keeps every pivot positive.
fn solve(mut normal: [[f64; 3]; 3], mut pull: [f64; 3], fixed: [bool; 3]) -> [f64; 3] {
    for unknown in (0..3).filter(|&unknown| fixed[unknown]) {
        normal[unknown] = [0.0; 3];
        for row in &mut normal {
            row[unknown] = 0.0;
        }
        normal[unknown][unknown] = 1.0;
        pull[unknown] = 0.0;
    }
    for pivot in 0..3 {
        let above = normal[pivot];
        for row in pivot + 1..3 {
            let share = normal[row][pivot] / above[pivot];
            for (value, above) in normal[row].iter_mut().zip(above) {
                *value -= share * above;
            }
            pull[row] -= share * pull[pivot];
        }
    }
    let mut step = [0.0; 3];
    for row in (0..3).rev() {
        let known: f64 = (row + 1..3).map(|at| normal[row][at] * step[at]).sum();
        step[row] = (pull[row] - known) / normal[row][row];
    }
    step
}

/// Horizontal, Vertical and Rotate for `lines`, as the sliders hold them.
fn correction(lines: &[Line]) -> Result<[f64; 3], Error> {
    let (met, limited) = meet(lines, [0.0; 3], [false; 3]);
    if limited
        && lines
            .iter()
            .any(|line| line.tilt(met).abs().to_degrees() > LEFT_OVER)
    {
        return Err(Error::validation(
            "Guided upright: these lines need a stronger correction than Perspective can make",
        ));
    }
    // The keystones are whole numbers, so the turn is found again for the ones they round to.
    let whole = |value: f64| (value * 400.0).round();
    let (h, v) = (whole(met[0]), whole(met[1]));
    let (met, _) = meet(lines, [h / 400.0, v / 400.0, met[2]], [true, true, false]);
    // `+ 0.0` keeps a value that rounds to nothing from reading as negative zero.
    Ok([h, v, (met[2].to_degrees() * 20.0).round() / 20.0].map(|value| value + 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Stage, render::map::WarpStep};

    const STAGE: Stage = Stage {
        width: 6000,
        height: 4000,
    };

    /// Lines that are upright or level once `values` correct them, given by their ends then.
    fn lines(values: (i64, i64, f64), corrected: &[[[f64; 2]; 2]]) -> Vec<Line> {
        let step = WarpStep::perspective(values.0, values.1, values.2, STAGE).unwrap();
        corrected
            .iter()
            .map(|ends| {
                Line::new(
                    ends.map(|[x, y]| {
                        let (x, y) = step.input_at(x, y);
                        [(x - 3000.0) / 3000.0, (y - 2000.0) / 3000.0]
                    }),
                    0.0,
                )
                .unwrap()
            })
            .collect()
    }

    const LEFT: [[f64; 2]; 2] = [[900.0, 3500.0], [900.0, 400.0]];
    const RIGHT: [[f64; 2]; 2] = [[5200.0, 700.0], [5200.0, 3300.0]];
    const TOP: [[f64; 2]; 2] = [[1000.0, 600.0], [5000.0, 600.0]];
    const FOOT: [[f64; 2]; 2] = [[4800.0, 3400.0], [1200.0, 3400.0]];

    #[test]
    fn two_uprights_and_two_levels_give_back_the_correction_that_squares_them() {
        for values in [(0, 0, 0.0), (30, -45, 2.5), (-60, 50, -4.0), (12, 80, 0.0)] {
            let [h, v, turn] = correction(&lines(values, &[LEFT, RIGHT, TOP, FOOT])).unwrap();
            assert!((h - values.0 as f64).abs() <= 1.0, "{values:?}: {h}");
            assert!((v - values.1 as f64).abs() <= 1.0, "{values:?}: {v}");
            assert!((turn - values.2).abs() <= 0.1, "{values:?}: {turn}");
        }
    }

    /// Two lines leave one value free: uprights alone never touch Horizontal by more than the turn
    /// explains, and a corner turned as one is turned back without a keystone to speak of.
    #[test]
    fn two_lines_are_met_by_the_least_correction() {
        for (values, drawn) in [
            ((0, -40, 0.0), [LEFT, RIGHT]),
            ((0, 35, 3.0), [LEFT, RIGHT]),
            ((25, 0, -2.0), [TOP, FOOT]),
            ((0, 0, 3.0), [LEFT, TOP]),
        ] {
            let lines = lines(values, &drawn);
            let [h, v, turn] = correction(&lines).unwrap();
            for line in &lines {
                let left = line.tilt([h / 400.0, v / 400.0, turn.to_radians()]);
                assert!(left.to_degrees().abs() < 0.12, "{values:?}: {left}");
            }
            let size =
                |h: f64, v: f64, turn: f64| (h / 400.0).hypot(v / 400.0).hypot(turn.to_radians());
            assert!(
                size(h, v, turn) <= size(values.0 as f64, values.1 as f64, values.2) + 0.004,
                "{values:?}: {h} {v} {turn}"
            );
        }
    }

    #[test]
    fn lines_beyond_the_sliders_and_specks_are_refused() {
        let leaning =
            |x: f64, lean: f64| Line::new([[x - lean, -0.6], [x + lean, 0.6]], 0.0).unwrap();
        let error = correction(&[leaning(-0.8, 0.35), leaning(0.8, -0.35)]).unwrap_err();
        assert!(error.detail.contains("stronger correction"), "{error:?}");
        assert!(Line::new([[0.1, 0.1], [0.11, 0.1]], 0.0).is_err());
    }
}
