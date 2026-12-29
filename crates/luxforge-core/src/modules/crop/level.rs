//! Auto straighten: the angle that levels the longest straight lines near horizontal and vertical
//! (`docs/design/auto-straighten.md`).
//!
//! The crop layer's input stage is read reduced by block means. Every pixel on a clear edge votes
//! for the lines that could pass through it at the angles close to its own gradient's, and the
//! angle whose lines collect the longest runs of votes wins, upright lines before level ones. A
//! picture whose lines are all short answers no angle rather than a guess.
use super::CROP_EFFECT;
use crate::{
    Error, Region, StageContext,
    tiles::region::{RegionRead, RegionRequest, RegionStage},
};
use serde_json::{Value, json};

/// The query that suggests a straightening angle.
pub(super) const SUGGEST_ANGLE: &str = "suggest-angle";

/// The long side the stage is reduced to at most before the search.
const SIDE: u32 = 1024;
/// The largest tilt the search considers, in degrees: beyond it a line is composition, not a slip.
const RANGE: f64 = 15.0;
/// The angle between two candidates, in degrees.
const STEP: f64 = 0.1;
/// How far a pixel's own gradient may lie from a line it votes for, in degrees. A line crossing
/// pixel rows turns the gradients of its own steps by a few degrees: 2 loses enough of a line at 3
/// degrees to answer 1.95.
pub(crate) const SPREAD: f64 = 5.0;
/// The least gradient that is an edge, in encoded units per reduced pixel.
const EDGE: f64 = 0.02;
/// The gradient whose vote is whole.
const STRONG: f64 = 0.10;
/// The shortest line that counts, as a fraction of the short side.
const LINE: f64 = 0.12;
/// The fall of the preference for a small correction, in degrees.
const PRIOR: f64 = 10.0;
/// The least score that upright lines, and level ones, are believed at. On photographs of a hedge,
/// a stream and a bicycle, which have nothing to level by, chance runs reach 0 upright and 0.0093
/// level; the weakest real building reaches 0.0011 and the weakest real shoreline 0.027.
const UPRIGHT: f64 = 0.001;
const LEVEL: f64 = 0.015;

/// Answer [`SUGGEST_ANGLE`]: `found` with the `angle` that `crop` and `crop-fit` take, or
/// `no-line`. The read is served off the catalog owner, and nothing is committed.
pub(super) fn query(context: &StageContext<'_>) -> Result<Value, Error> {
    let index = match context.own_layer(CROP_EFFECT)? {
        Some((index, _)) => index,
        None => context.insertion_index_for(CROP_EFFECT),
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
    Ok(match angle(&read) {
        Some(angle) => json!({"outcome": "found", "angle": angle}),
        None => json!({"outcome": "no-line"}),
    })
}

/// A pixel on an edge: the axis its line lies near, its place, its tilt from that axis in degrees
/// and its vote.
pub(crate) struct Edge {
    pub vertical: bool,
    /// From the middle, in reduced pixels.
    pub x: f64,
    pub y: f64,
    pub tilt: f64,
    pub vote: f64,
}

/// The straightening angle in degrees that levels `read`, rounded to a twentieth of a degree.
fn angle(read: &RegionRead) -> Option<f64> {
    let [width, height] = read.size.map(|side| side as usize);
    if width < 16 || height < 16 {
        return None;
    }
    // Upright lines lean with perspective the further they stand from the middle, so they count
    // less there.
    let edges = edges(read, width, height, |aside| 0.8 * (1.0 - 0.75 * aside));
    let least = (LINE * width.min(height) as f64).max(8.0);
    let count = (2.0 * RANGE / STEP).round() as usize + 1;
    let tilt_of = |at: usize| -RANGE + at as f64 * STEP;
    // The offsets a line of the frame can have.
    let reach = width + height + 4;
    // The edges in tilt order, so each candidate reads one run of them.
    let mut order = edges;
    order.sort_by(|a, b| a.tilt.total_cmp(&b.tilt));
    let scale = (width.min(height) as f64).powi(2);
    // Every candidate's score from the lines near one axis, as a share of the short side squared.
    let scored = |vertical: bool| -> Vec<f64> {
        let mut votes = vec![0.0f64; reach];
        (0..count)
            .map(|at| {
                let tilt = tilt_of(at);
                votes.fill(0.0);
                let (sin, cos) = tilt.to_radians().sin_cos();
                let from = order.partition_point(|edge| edge.tilt < tilt - SPREAD);
                let to = order.partition_point(|edge| edge.tilt <= tilt + SPREAD);
                for edge in order[from..to].iter().filter(|e| e.vertical == vertical) {
                    // The distance of the line from the stage's middle, shifted to a positive
                    // place.
                    let offset = if vertical {
                        edge.x * cos + edge.y * sin
                    } else {
                        edge.y * cos - edge.x * sin
                    };
                    let place = offset + reach as f64 / 2.0;
                    let bin = place as usize;
                    let part = place - bin as f64;
                    votes[bin] += edge.vote * (1.0 - part);
                    votes[bin + 1] += edge.vote * part;
                }
                let lines: f64 = votes.iter().map(|run| (run - least).max(0.0).powi(2)).sum();
                lines / scale * (-0.5 * (tilt / PRIOR).powi(2)).exp()
            })
            .collect()
    };
    let peak = |scores: &[f64]| (0..count).max_by(|&a, &b| scores[a].total_cmp(&scores[b]));
    // Upright lines first: seen at an angle a level line slopes, an upright one stays upright.
    let mut scores = scored(true);
    let mut best = peak(&scores)?;
    if scores[best] < UPRIGHT {
        scores = scored(false);
        best = peak(&scores)?;
        if scores[best] < LEVEL {
            return None;
        }
    }
    // The peak between the candidates, by the parabola through the best and its neighbours.
    let between = match (
        best.checked_sub(1).map(|at| scores[at]),
        scores.get(best + 1),
    ) {
        (Some(before), Some(&after)) => {
            let curve = before - 2.0 * scores[best] + after;
            if curve < 0.0 {
                (0.5 * (before - after) / curve).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        }
        _ => 0.0,
    };
    let tilt = tilt_of(best) + between * STEP;
    // A line that falls to the right is levelled by a counter-clockwise turn. `+ 0.0` keeps a
    // level picture's answer from reading as negative zero.
    Some((-tilt * 20.0).round() / 20.0 + 0.0)
}

/// The edges of `read` whose lines lie near an axis. `upright` weighs an upright one by how far
/// aside of the middle it stands, from 0 to 1 at the side.
pub(crate) fn edges(
    read: &RegionRead,
    width: usize,
    height: usize,
    upright: impl Fn(f64) -> f64,
) -> Vec<Edge> {
    let tone: Vec<f64> = read
        .linear
        .iter()
        .map(|[r, g, b]| {
            let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            if luminance.is_finite() {
                luminance.clamp(0.0, 1.0).sqrt()
            } else {
                0.0
            }
        })
        .collect();
    let (middle_x, middle_y) = (width as f64 / 2.0, height as f64 / 2.0);
    let mut edges = Vec::new();
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            let at = |dx: usize, dy: usize| tone[(y + dy - 1) * width + x + dx - 1];
            // The Scharr gradient, whose direction is the truest of the 3 x 3 kernels.
            let across = (3.0 * (at(2, 0) - at(0, 0))
                + 10.0 * (at(2, 1) - at(0, 1))
                + 3.0 * (at(2, 2) - at(0, 2)))
                / 32.0;
            let down = (3.0 * (at(0, 2) - at(0, 0))
                + 10.0 * (at(1, 2) - at(1, 0))
                + 3.0 * (at(2, 2) - at(2, 0)))
                / 32.0;
            let strength = across.hypot(down);
            if strength < EDGE {
                continue;
            }
            let vertical = across.abs() > down.abs();
            let tilt = if vertical {
                (down / across).atan()
            } else {
                (-across / down).atan()
            }
            .to_degrees();
            if tilt.abs() > RANGE + SPREAD {
                continue;
            }
            let (x, y) = (x as f64 + 0.5 - middle_x, y as f64 + 0.5 - middle_y);
            let place = if vertical {
                upright(x.abs() / middle_x)
            } else {
                1.0
            };
            edges.push(Edge {
                vertical,
                x,
                y,
                tilt,
                vote: place * (strength / STRONG).min(1.0),
            });
        }
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Stage, tiles::Answered};

    /// A read of `width` x `height` whose value at each pixel is the mean of `shade` over it.
    fn picture(width: u32, height: u32, shade: impl Fn(f64, f64) -> f64) -> RegionRead {
        let stage = Stage { width, height };
        let linear = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| {
                let mean = (0..16)
                    .map(|at| {
                        let (dx, dy) = (f64::from(at % 4), f64::from(at / 4));
                        shade(
                            f64::from(x) + (dx + 0.5) / 4.0,
                            f64::from(y) + (dy + 0.5) / 4.0,
                        )
                    })
                    .sum::<f64>()
                    / 16.0;
                [mean; 3]
            })
            .collect();
        RegionRead {
            stage,
            rect: Region {
                x0: 0,
                y0: 0,
                width,
                height,
            },
            reduction: 1,
            size: [width, height],
            linear,
            measures: Vec::new(),
            answered: Answered::reference(None),
        }
    }

    fn close(found: Option<f64>, expected: f64) {
        let found = found.expect("a line to level");
        assert!(
            (found - expected).abs() <= 0.1,
            "{found} levels a tilt that needs {expected}"
        );
    }

    /// A facade seen at an angle: its level lines slope with distance, its posts stand upright.
    #[test]
    fn uprights_are_believed_over_level_lines_that_recede() {
        let read = picture(480, 320, |x, y| {
            let post = [170.0, 240.0, 310.0].iter().any(|at| (x - at).abs() < 4.0);
            let rail = (0..6).any(|at| {
                let from = 40.0 + 45.0 * f64::from(at);
                (y - from - 0.08 * x).abs() < 3.0
            });
            if post {
                0.05
            } else if rail {
                0.3
            } else {
                0.7
            }
        });
        close(angle(&read), 0.0);
    }

    /// The ragged top of a hedge collects chance runs, which are no line to level by.
    #[test]
    fn a_ragged_edge_levels_nothing() {
        let read = picture(480, 320, |x, y| {
            let ragged = 12.0 * (x * 0.21).sin() + 9.0 * (x * 0.53 + 1.0).sin();
            if y < 130.0 + 0.1 * x + ragged {
                0.6
            } else {
                0.1
            }
        });
        assert_eq!(angle(&read), None);
    }

    #[test]
    fn a_tilted_horizon_is_levelled_from_either_side() {
        for tilt in [-7.3f64, -1.25, 0.0, 0.4, 3.0, 12.0] {
            let slope = tilt.to_radians().tan();
            let read = picture(360, 240, |x, y| {
                if y < 110.0 + slope * (x - 180.0) {
                    0.7
                } else {
                    0.15
                }
            });
            close(angle(&read), -tilt);
        }
    }

    #[test]
    fn upright_lines_level_as_horizontal_ones_do() {
        // A picture turned clockwise by 2 degrees: its uprights lean to the left going down.
        let (sin, cos) = 2.0f64.to_radians().sin_cos();
        let read = picture(300, 300, |x, y| {
            let across = (x - 150.0) * cos + (y - 150.0) * sin;
            if across.rem_euclid(60.0) < 24.0 {
                0.6
            } else {
                0.1
            }
        });
        close(angle(&read), -2.0);
    }

    #[test]
    fn a_picture_without_a_long_line_answers_none() {
        assert_eq!(angle(&picture(200, 200, |_, _| 0.4)), None);
        // Discs have edges at every angle and no line.
        let discs = picture(320, 240, |x, y| {
            let (x, y) = (x.rem_euclid(40.0) - 20.0, y.rem_euclid(40.0) - 20.0);
            if x.hypot(y) < 9.0 { 0.8 } else { 0.1 }
        });
        assert_eq!(angle(&discs), None);
        // A line at 45 degrees is composition.
        let diagonal = picture(240, 240, |x, y| if x > y { 0.8 } else { 0.1 });
        assert_eq!(angle(&diagonal), None);
    }
}
