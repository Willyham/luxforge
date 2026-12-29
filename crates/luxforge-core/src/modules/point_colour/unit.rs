//! Point colour's one pointwise unit (`docs/design/point-colour.md`): one Oklab round trip for a
//! pixel near a picked colour, and nothing for every other pixel.
use crate::{
    colour::oklab::{self, Oklab},
    modules::PointwiseColor,
    render::gpu::{GpuDescription, GpuProgram, GpuProgramKind},
};

pub(super) const COUNT: usize = 4;
pub(super) const DEFAULT_RANGE: f64 = 50.0;

/// The turn a hue shift of 100 gives, in degrees.
const HUE_REACH_DEG: f64 = 60.0;
/// How far a point reaches at [`DEFAULT_RANGE`]: in degrees of hue, in chroma as a part that
/// grows with the colour's own, and in lightness.
const HUE_WIDTH_DEG: f64 = 30.0;
const CHROMA_WIDTH: [f64; 2] = [0.08, 0.8];
const LIGHTNESS_WIDTH: f64 = 0.5;
/// Range moves the widths by this many times two for every 50 of it.
const RANGE_OCTAVES: f64 = 2.0;
/// The share of the reach at which a shift starts to fade.
const PLATEAU: f32 = 0.2;
/// The chroma at which a pixel's hue counts in full.
const CHROMA_RAMP_EDGE: f32 = 0.02;

const POINT_WORDS: usize = 10;

pub(crate) static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_point_colour",
    source: include_str!("unit.wgsl"),
    kind: GpuProgramKind::Colour,
    words: 1 + COUNT * POINT_WORDS,
    enabled: true,
};

/// One point's values: its colour as Oklab lightness, chroma and hue in degrees, and its sliders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Point {
    pub colour: [f64; 3],
    pub hue: f64,
    pub saturation: f64,
    pub luminance: f64,
    pub range: f64,
}

impl Point {
    fn is_neutral(&self) -> bool {
        self.colour[1] == 0.0 || [self.hue, self.saturation, self.luminance] == [0.0; 3]
    }

    /// The point as the pixel loop and the GPU read it: lightness, chroma, the hue's cosine and
    /// sine, one over each width (lightness, chroma, radians of hue), the turn in radians, the
    /// chroma gain and the luminance amount.
    fn compile(&self) -> [f32; POINT_WORDS] {
        let [lightness, chroma, hue] = self.colour;
        let (sin, cos) = hue.to_radians().sin_cos();
        let scale = ((self.range - DEFAULT_RANGE) / 50.0 * RANGE_OCTAVES).exp2();
        [
            lightness,
            chroma,
            cos,
            sin,
            1.0 / (scale * LIGHTNESS_WIDTH),
            1.0 / (scale * (CHROMA_WIDTH[0] + CHROMA_WIDTH[1] * chroma)),
            1.0 / (scale * HUE_WIDTH_DEG).to_radians(),
            (self.hue / 100.0 * HUE_REACH_DEG).to_radians(),
            self.saturation / 100.0,
            self.luminance / 100.0,
        ]
        .map(|value| value as f32)
    }
}

fn smoothstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Debug)]
pub(super) struct PointColour {
    points: [Point; COUNT],
    /// The points that change something, in order.
    active: Vec<[f32; POINT_WORDS]>,
}

impl PointColour {
    pub(super) fn new(points: [Point; COUNT]) -> Self {
        Self {
            points,
            active: points
                .iter()
                .filter(|point| !point.is_neutral())
                .map(Point::compile)
                .collect(),
        }
    }

    pub(super) fn is_neutral(&self) -> bool {
        self.active.is_empty()
    }

    /// The turn in radians, the chroma gain and the luminance amount a pixel takes from all the
    /// points together, or `None` when no point reaches it.
    fn shift(&self, lab: Oklab) -> Option<[f32; 3]> {
        if lab.a == 0.0 && lab.b == 0.0 {
            return None;
        }
        let chroma = oklab::chroma(lab);
        let ramp = smoothstep(chroma / CHROMA_RAMP_EDGE);
        let mut reached = false;
        let mut total = [0.0; 3];
        for point in &self.active {
            let [l, c, cos, sin, per_l, per_c, per_h, shifts @ ..] = *point;
            let turn = (cos * lab.b - sin * lab.a).atan2(cos * lab.a + sin * lab.b);
            let offset = [(lab.l - l) * per_l, (chroma - c) * per_c, turn * per_h];
            let distance =
                (offset[0] * offset[0] + offset[1] * offset[1] + offset[2] * offset[2]).sqrt();
            if distance < 1.0 {
                reached = true;
                let weight = ramp * smoothstep((1.0 - distance) / (1.0 - PLATEAU));
                for (sum, shift) in total.iter_mut().zip(shifts) {
                    *sum += weight * shift;
                }
            }
        }
        reached.then_some(total)
    }

    fn words(&self) -> Vec<u32> {
        let mut words = vec![self.active.len() as u32];
        words.extend(self.active.iter().flatten().map(|value| value.to_bits()));
        words.resize(1 + COUNT * POINT_WORDS, 0);
        words
    }
}

impl PointwiseColor for PointColour {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new("point-colour", [])
            .with_words(self.words().into_iter().map(u64::from))
    }

    fn apply_row(&self, _y: u32, _x0: u32, rgb: &mut [[f32; 3]]) {
        for pixel in rgb.iter_mut() {
            let lab = oklab::to_oklab(*pixel);
            let Some([turn, gain, amount]) = self.shift(lab) else {
                continue;
            };
            let (sin, cos) = turn.sin_cos();
            let scale = (1.0 + gain).max(0.0);
            let core = lab.l.clamp(0.0, 1.0);
            *pixel = oklab::from_oklab(Oklab {
                l: core.powf((-amount).exp2()) + (lab.l - core),
                a: scale * (lab.a * cos - lab.b * sin),
                b: scale * (lab.a * sin + lab.b * cos),
            });
        }
    }

    fn is_finite(&self) -> bool {
        self.active.iter().flatten().all(|value| value.is_finite())
    }

    fn describe(&self) -> String {
        let mut fields = Vec::new();
        for (index, point) in self.points.iter().enumerate() {
            if !point.is_neutral() {
                fields.push(format!(
                    "{}: hue {:+} saturation {:+} luminance {:+} range {}",
                    index + 1,
                    point.hue,
                    point.saturation,
                    point.luminance,
                    point.range
                ));
            }
        }
        if fields.is_empty() {
            fields.push("neutral".to_owned());
        }
        format!("point-colour({})", fields.join(", "))
    }

    fn gpu(&self) -> Option<GpuDescription> {
        Some(GpuDescription::new(&PROGRAM, self.words()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_reference::point_colour as reference;

    fn colour_of(rgb: [f32; 3]) -> [f64; 3] {
        let lab = oklab::to_oklab(rgb);
        [
            f64::from(lab.l),
            f64::from(oklab::chroma(lab)),
            f64::from(oklab::hue_degrees(lab)).rem_euclid(360.0),
        ]
    }

    fn point(rgb: [f32; 3], hue: f64, saturation: f64, luminance: f64, range: f64) -> Point {
        Point {
            colour: colour_of(rgb),
            hue,
            saturation,
            luminance,
            range,
        }
    }

    const NONE: Point = Point {
        colour: [0.0; 3],
        hue: 50.0,
        saturation: 50.0,
        luminance: 50.0,
        range: DEFAULT_RANGE,
    };

    fn apply(points: [Point; COUNT], pixel: [f32; 3]) -> [f32; 3] {
        let mut row = [pixel];
        PointColour::new(points).apply_row(0, 0, &mut row);
        row[0]
    }

    const RED: [f32; 3] = [0.5, 0.05, 0.04];
    const BLUE: [f32; 3] = [0.04, 0.1, 0.5];

    #[test]
    fn point_colour_matches_the_reference() {
        let settings = [
            [NONE; COUNT],
            [point(RED, 100.0, -40.0, 60.0, 50.0), NONE, NONE, NONE],
            [
                point(RED, -100.0, 100.0, -100.0, 100.0),
                point(BLUE, 30.0, -100.0, 20.0, 0.0),
                point([0.3, 0.25, 0.02], 20.0, 30.0, 0.0, 80.0),
                NONE,
            ],
        ];
        for points in settings {
            for pixel in [
                [0.0, 0.0, 0.0],
                [0.2, 0.2, 0.2],
                RED,
                BLUE,
                [0.6, 0.2, 0.1],
                [0.31, 0.24, 0.03],
                [-0.05, 0.4, 1.7],
            ] {
                let expected = reference::apply(
                    pixel.map(f64::from),
                    &points.map(|point| reference::Point {
                        colour: point.colour,
                        shifts: [point.hue, point.saturation, point.luminance],
                        range: point.range,
                    }),
                );
                let actual = apply(points, pixel);
                for channel in 0..3 {
                    assert!(
                        (f64::from(actual[channel]) - expected[channel]).abs() <= 4e-6,
                        "{points:?} {pixel:?}: {actual:?} against {expected:?}"
                    );
                }
            }
        }
    }

    /// The picked colour takes the whole shift; greys and other colours keep their exact values.
    #[test]
    fn a_shift_reaches_its_colour_and_leaves_the_others() {
        let grey = [point(RED, 0.0, -100.0, 0.0, 50.0), NONE, NONE, NONE];
        let [r, g, b] = apply(grey, RED);
        assert!((r - g).abs() < 1e-6 && (g - b).abs() < 1e-6);
        for other in [BLUE, [0.2; 3], [0.05, 0.4, 0.05]] {
            assert_eq!(apply(grey, other), other);
        }
        let turned = apply([point(RED, 50.0, 0.0, 0.0, 50.0), NONE, NONE, NONE], RED);
        assert!((colour_of(turned)[2] - colour_of(RED)[2] - 30.0).abs() < 0.1);
        let lighter = apply([point(RED, 0.0, 0.0, 50.0, 50.0), NONE, NONE, NONE], RED);
        assert!(colour_of(lighter)[0] > colour_of(RED)[0] + 0.05);
    }

    /// A wider range reaches a colour the default leaves.
    #[test]
    fn range_widens_what_a_point_reaches() {
        let orange = [0.55, 0.25, 0.03];
        let at = |range| {
            apply(
                [point(RED, 0.0, -100.0, 0.0, range), NONE, NONE, NONE],
                orange,
            )
        };
        assert_eq!(at(20.0), orange);
        assert_ne!(at(100.0), orange);
    }
}
