//! The Tone curve's region sliders (`docs/design/tone-curve.md`, "Region sliders"): Highlights,
//! Lights, Darks and Shadows, and the three splits between them, as the points of a curve that runs
//! ahead of the luminance curve through the same unit.

/// The points the regions' curve is read at, evenly over encoded luminance: as many as one curve
/// holds.
const SAMPLES: usize = super::MAX_POINTS;
/// The least distance between two splits.
pub(super) const LEAST_GAP: f64 = 0.1;
/// The share of an outer region's half width its slider moves its centre by at 100.
const OUTER_REACH: f64 = 0.5;
/// The share of an inner region's nearer side its slider moves its centre by at 100.
const INNER_REACH: f64 = 0.3;

/// The region values, -100 to 100, dark to light, and the splits between them, 0 to 100.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Regions {
    pub values: [f64; 4],
    pub splits: [f64; 3],
}

/// A smooth rise from `low` to 1 at `centre` and fall to `high`, 0 outside them.
fn bump(x: f64, low: f64, centre: f64, high: f64) -> f64 {
    let t = if x <= centre {
        (x - low) / (centre - low)
    } else {
        (high - x) / (high - centre)
    };
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Regions {
    /// Whether the sliders leave every tone; the splits alone move nothing.
    pub(super) fn is_neutral(&self) -> bool {
        self.values == [0.0; 4]
    }

    /// The splits as fractions, dark to light. Splits a client brings together or out of order keep
    /// the least gap, from the dark end.
    fn spaced(&self) -> [f64; 3] {
        let first = self.splits[0] / 100.0;
        let second = (self.splits[1] / 100.0).max(first + LEAST_GAP);
        [
            first,
            second,
            (self.splits[2] / 100.0).max(second + LEAST_GAP),
        ]
    }

    /// The region the encoded luminance `tone` lies in, counted from the dark end.
    pub(super) fn holding(&self, tone: f64) -> usize {
        self.spaced().iter().filter(|split| tone >= **split).count()
    }

    /// The regions' curve as points the curve kind would admit: ends fixed, `x` increasing and `y`
    /// never falling, however the sliders oppose each other.
    pub(super) fn points(&self) -> Vec<[f64; 2]> {
        let [first, second, third] = self.spaced();
        let [shadows, darks, lights, highlights] = self.values.map(|value| value / 100.0);
        let centres = [
            first / 2.0,
            (first + second) / 2.0,
            (second + third) / 2.0,
            (third + 1.0) / 2.0,
        ];
        let regions = [
            (shadows * OUTER_REACH * centres[0], 0.0, centres[0], second),
            (
                darks * INNER_REACH * centres[1].min(third - centres[1]),
                0.0,
                centres[1],
                third,
            ),
            (
                lights * INNER_REACH * (centres[2] - first).min(1.0 - centres[2]),
                first,
                centres[2],
                1.0,
            ),
            (
                highlights * OUTER_REACH * (1.0 - centres[3]),
                second,
                centres[3],
                1.0,
            ),
        ];
        let mut highest = 0.0_f64;
        (0..SAMPLES)
            .map(|index| {
                let x = index as f64 / (SAMPLES - 1) as f64;
                let moved: f64 = regions
                    .iter()
                    .map(|&(reach, low, centre, high)| reach * bump(x, low, centre, high))
                    .sum();
                highest = highest.max((x + moved).clamp(0.0, 1.0));
                [x, highest]
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPLITS: [f64; 3] = [25.0, 50.0, 75.0];

    fn points(values: [f64; 4], splits: [f64; 3]) -> Vec<[f64; 2]> {
        Regions { values, splits }.points()
    }

    /// Over every corner of the sliders and splits, legal or not, the points are the reference's
    /// and make a curve the unit takes: ends fixed and never falling.
    #[test]
    fn the_region_points_match_the_reference_and_never_fall() {
        for corner in 0..81 {
            let values = [1, 3, 9, 27].map(|place| f64::from(corner / place % 3 - 1) * 100.0);
            for splits in [
                SPLITS,
                [10.0, 20.0, 30.0],
                [70.0, 80.0, 90.0],
                [70.0, 20.0, 30.0],
            ] {
                let points = points(values, splits);
                let reference = luxforge_reference::curve::region_points(values, splits);
                assert_eq!(points.len(), reference.len());
                for (point, expected) in points.iter().zip(reference) {
                    assert!(
                        (point[0] - expected[0]).abs() < 1e-12
                            && (point[1] - expected[1]).abs() < 1e-12,
                        "{values:?} {splits:?}: {point:?} against {expected:?}"
                    );
                }
                assert_eq!((points[0], points[15]), ([0.0, 0.0], [1.0, 1.0]));
                assert!(points.windows(2).all(|pair| pair[0][1] <= pair[1][1]));
            }
        }
    }

    /// Each slider lifts its own part of the scale most and leaves the far end alone.
    #[test]
    fn each_slider_moves_its_own_region() {
        let peak = |region: usize| {
            let mut values = [0.0; 4];
            values[region] = 100.0;
            points(values, SPLITS)
                .into_iter()
                .map(|[x, y]| (x, y - x))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap()
                .0
        };
        for (region, range) in [
            (0, 0.0..0.25),
            (1, 0.25..0.5),
            (2, 0.5..0.75),
            (3, 0.75..1.0),
        ] {
            assert!(range.contains(&peak(region)), "{region}: {}", peak(region));
        }
        let shadows = points([100.0, 0.0, 0.0, 0.0], SPLITS);
        assert!(shadows[8..].iter().all(|[x, y]| x == y));
    }
}
