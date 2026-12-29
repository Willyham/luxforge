//! The Colour mixer's camera calibration: one unit ahead of the mixer's own that moves the red,
//! green and blue primaries every colour is made of, and tints the shadows green or magenta
//! (`docs/design/calibration.md`). Greys stay grey under the primaries, whose matrix keeps white.
use crate::{
    modules::PointwiseColor,
    render::gpu::{GpuDescription, GpuProgram, GpuProgramKind},
};

/// The most a primary turns, at a hue of 100, in degrees around the grey axis.
const HUE_REACH_DEG: f64 = 25.0;
/// The share of a primary's distance from grey a saturation of 100 adds and of -100 removes.
const SATURATION_REACH: f64 = 0.5;
/// The luminance at which the shadow tint's root weight is a half.
const SHADOW_PIVOT: f64 = 0.1;
/// The stops a full shadow tint takes from green, and what it gives red and blue so that a grey
/// keeps its luminance to first order.
const TINT_GREEN: f64 = -0.15;
const TINT_OTHERS: f64 = 0.15 * LUMA[1] / (LUMA[0] + LUMA[2]);
const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];

/// The unit's GPU program (`calibration.wgsl`).
pub(crate) static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_mixer_calibration",
    source: include_str!("calibration.wgsl"),
    kind: GpuProgramKind::Colour,
    words: 11,
    enabled: true,
};

/// The calibration fields' values, -100 to 100 each: the shadow tint, and red, green and blue's
/// hues and saturations.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Values {
    pub shadow_tint: f64,
    pub hue: [f64; 3],
    pub saturation: [f64; 3],
}

impl Values {
    pub(super) fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

/// The compiled unit: the primaries' matrix by rows, and the shadow tint's exponents.
#[derive(Debug)]
pub(super) struct Calibration {
    values: Values,
    matrix: [[f32; 3]; 3],
    green: f32,
    others: f32,
}

impl Calibration {
    pub(super) fn new(values: Values) -> Self {
        let tint = values.shadow_tint / 100.0;
        Self {
            values,
            matrix: matrix(&values).map(|row| row.map(|value| value as f32)),
            green: (TINT_GREEN * tint) as f32,
            others: (TINT_OTHERS * tint) as f32,
        }
    }
}

/// The matrix of the moved primaries, white kept. Each primary's offset from grey is turned around
/// the grey axis and scaled; the primaries' strengths are then the ones that still add up to white.
fn matrix(values: &Values) -> [[f64; 3]; 3] {
    if values.hue == [0.0; 3] && values.saturation == [0.0; 3] {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let third = 1.0 / 3.0;
    let primaries: [[f64; 3]; 3] = std::array::from_fn(|index| {
        let angle = (values.hue[index] / 100.0 * HUE_REACH_DEG).to_radians();
        let scale = 1.0 + values.saturation[index] / 100.0 * SATURATION_REACH;
        // A turn around (1, 1, 1) of an offset that is orthogonal to it.
        let (sin, cos) = angle.sin_cos();
        let along = 2.0 * third * cos;
        let mut primary = [0.0; 3];
        primary[index] = third + scale * along;
        let side = sin / 3.0_f64.sqrt();
        primary[(index + 1) % 3] = third + scale * (side - third * cos);
        primary[(index + 2) % 3] = third + scale * (-side - third * cos);
        primary
    });
    let determinant = |columns: [[f64; 3]; 3]| {
        let [a, b, c] = columns;
        a[0] * (b[1] * c[2] - b[2] * c[1]) - b[0] * (a[1] * c[2] - a[2] * c[1])
            + c[0] * (a[1] * b[2] - a[2] * b[1])
    };
    let whole = determinant(primaries);
    let strengths: [f64; 3] = std::array::from_fn(|index| {
        let mut columns = primaries;
        columns[index] = [1.0; 3];
        determinant(columns) / whole
    });
    std::array::from_fn(|row| {
        std::array::from_fn(|column| primaries[column][row] * strengths[column])
    })
}

impl PointwiseColor for Calibration {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new("mixer-calibration", []).with_words(
            self.matrix
                .iter()
                .flatten()
                .chain([&self.green, &self.others])
                .map(|value| u64::from(value.to_bits())),
        )
    }

    fn apply_row(&self, _y: u32, _x0: u32, rgb: &mut [[f32; 3]]) {
        let [r0, r1, r2] = self.matrix;
        let tinted = self.green != 0.0;
        for pixel in rgb.iter_mut() {
            let [r, g, b] = *pixel;
            let mut out = [
                r0[0] * r + r0[1] * g + r0[2] * b,
                r1[0] * r + r1[1] * g + r1[2] * b,
                r2[0] * r + r2[1] * g + r2[2] * b,
            ];
            if tinted {
                let luminance =
                    LUMA[0] as f32 * out[0] + LUMA[1] as f32 * out[1] + LUMA[2] as f32 * out[2];
                let root = SHADOW_PIVOT as f32 / (SHADOW_PIVOT as f32 + luminance.max(0.0));
                let weight = root * root;
                let others = (self.others * weight).exp2();
                out = [
                    out[0] * others,
                    out[1] * (self.green * weight).exp2(),
                    out[2] * others,
                ];
            }
            *pixel = out;
        }
    }

    fn is_finite(&self) -> bool {
        self.matrix
            .iter()
            .flatten()
            .chain([&self.green, &self.others])
            .all(|value| value.is_finite())
    }

    fn describe(&self) -> String {
        let mut fields = Vec::new();
        let mut push = |name: &str, value: f64| {
            if value != 0.0 {
                fields.push(format!("{name}:{value:+}"));
            }
        };
        push("shadow-tint", self.values.shadow_tint);
        for (index, name) in ["red", "green", "blue"].iter().enumerate() {
            push(&format!("{name}-hue"), self.values.hue[index]);
            push(&format!("{name}-saturation"), self.values.saturation[index]);
        }
        if fields.is_empty() {
            fields.push("neutral".to_owned());
        }
        format!("mixer-calibration({})", fields.join(", "))
    }

    fn gpu(&self) -> Option<GpuDescription> {
        let words = self
            .matrix
            .iter()
            .flatten()
            .chain([&self.green, &self.others])
            .map(|value| value.to_bits())
            .collect::<Vec<u32>>();
        Some(GpuDescription::new(&PROGRAM, words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_reference::mixer as reference;

    fn apply(values: Values, pixel: [f32; 3]) -> [f32; 3] {
        let mut row = [pixel];
        Calibration::new(values).apply_row(0, 0, &mut row);
        row[0]
    }

    /// The unit agrees with the reference over the sliders' range, in and out of gamut.
    #[test]
    fn calibration_matches_the_reference() {
        let settings = [
            Values::default(),
            Values {
                shadow_tint: 100.0,
                ..Values::default()
            },
            Values {
                shadow_tint: -40.0,
                hue: [100.0, -60.0, -100.0],
                saturation: [30.0, -100.0, 100.0],
            },
            Values {
                hue: [-100.0; 3],
                saturation: [100.0; 3],
                ..Values::default()
            },
        ];
        for values in settings {
            for pixel in [
                [0.0, 0.0, 0.0],
                [0.18, 0.18, 0.18],
                [0.6, 0.1, 0.02],
                [0.01, 0.05, 0.09],
                [-0.05, 0.4, 1.7],
            ] {
                let expected = reference::calibrate(
                    pixel.map(f64::from),
                    values.shadow_tint,
                    values.hue,
                    values.saturation,
                );
                let actual = apply(values, pixel);
                for channel in 0..3 {
                    assert!(
                        (f64::from(actual[channel]) - expected[channel]).abs() <= 2e-6,
                        "{values:?} {pixel:?}: {actual:?} against {expected:?}"
                    );
                }
            }
        }
    }

    /// The primaries keep every grey, a positive red hue turns red toward yellow as Lightroom's
    /// does, and a positive shadow tint is magenta in the shadows and all but gone in the lights.
    #[test]
    fn each_control_moves_the_way_its_name_says() {
        let moved = Values {
            hue: [70.0, -50.0, 30.0],
            saturation: [-80.0, 60.0, 100.0],
            ..Values::default()
        };
        for channel in apply(moved, [0.3; 3]) {
            assert!((channel - 0.3).abs() < 1e-6);
        }
        let red = apply(
            Values {
                hue: [100.0, 0.0, 0.0],
                ..Values::default()
            },
            [0.6, 0.05, 0.05],
        );
        assert!(red[1] > red[2], "{red:?}");
        let faded = apply(
            Values {
                saturation: [0.0, 0.0, -100.0],
                ..Values::default()
            },
            [0.05, 0.05, 0.6],
        );
        assert!(faded[2] - faded[0] < 0.45, "{faded:?}");
        let tint = Values {
            shadow_tint: 100.0,
            ..Values::default()
        };
        let dark = apply(tint, [0.02; 3]);
        assert!(dark[0] > 1.2 * dark[1] && dark[0] == dark[2], "{dark:?}");
        let light = apply(tint, [0.9; 3]);
        assert!(light[0] < 1.01 * light[1], "{light:?}");
    }
}
