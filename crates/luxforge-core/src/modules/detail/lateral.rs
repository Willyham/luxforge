//! Lateral colour fringes: the red and blue planes resampled along the radius, so that they land
//! on the green one (`docs/design/lateral-fringes.md`). It runs first in Detail, on the planes as
//! near the lens's own as the layer receives them.
use crate::{
    Cancel, Error,
    modules::{Global, Parallelism, Planes, PlanesMut, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};

/// The largest shift a slider sets, in ten-thousandths of the half-diagonal: 11 pixels at 24 MP.
pub(super) const SHIFT_MAX: f64 = 30.0;
const UNIT: f64 = 1e-4;

/// One plane's outward displacement: `shift` at the corner, and `curve` how far it leaves a
/// straight line on the way there, both in ten-thousandths of the half-diagonal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shift {
    pub shift: f64,
    pub curve: f64,
}

impl Shift {
    fn is_zero(self) -> bool {
        self.shift == 0.0 && self.curve == 0.0
    }

    /// The displacement over the radius, as `[constant, squared-radius]` terms: a point `ρ`
    /// half-diagonals out moves by `ρ · (constant + squared · ρ²)`.
    fn terms(self) -> [f32; 2] {
        [
            ((self.shift - self.curve) * UNIT) as f32,
            (self.curve * UNIT) as f32,
        ]
    }

    /// The displacement at radius `rho`, in half-diagonals.
    pub(super) fn at(self, rho: f64) -> f64 {
        UNIT * rho * (self.shift + self.curve * (rho * rho - 1.0))
    }
}

#[derive(Debug)]
pub(super) struct Lateral {
    shifts: [Shift; 2],
    stage: Stage,
    centre: [f32; 2],
    /// One over the squared half-diagonal.
    inverse: f32,
    terms: [[f32; 2]; 2],
    halo: u32,
}

/// The Catmull-Rom weights of the four samples around a point `t` past the second.
#[inline(always)]
fn weights(t: f32) -> [f32; 4] {
    [
        t * (t * (1.0 - 0.5 * t) - 0.5),
        1.0 + t * t * (1.5 * t - 2.5),
        t * (0.5 + t * (2.0 - 1.5 * t)),
        t * t * (0.5 * t - 0.5),
    ]
}

impl Lateral {
    pub fn new(red: Shift, blue: Shift, stage: Stage) -> Self {
        let (width, height) = (f64::from(stage.width), f64::from(stage.height));
        let half = width.hypot(height) / 2.0;
        let most = [red, blue]
            .iter()
            .flat_map(|shift| (0..=64).map(|at| shift.at(f64::from(at) / 64.0).abs()))
            .fold(0.0, f64::max);
        Self {
            shifts: [red, blue],
            stage,
            centre: [(width / 2.0) as f32, (height / 2.0) as f32],
            inverse: (1.0 / (half * half)) as f32,
            terms: [red.terms(), blue.terms()],
            // The cubic reads two samples past the point, and the sampled bound may fall a little
            // short of the greatest displacement.
            halo: (most * half + 0.01).ceil() as u32 + 2,
        }
    }

    /// The words the GPU's pass reads, in its order.
    fn words(&self) -> [f32; 7] {
        let [red, blue] = self.terms;
        [
            self.centre[0],
            self.centre[1],
            self.inverse,
            red[0],
            red[1],
            blue[0],
            blue[1],
        ]
    }
}

impl SpatialUnit for Lateral {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "detail.lateral",
            self.shifts
                .iter()
                .flat_map(|shift| [shift.shift, shift.curve])
                .map(f64::to_bits),
        )
        .with_words(self.words().map(|word| u64::from(word.to_bits())))
    }

    fn halo(&self, _: Stage) -> u32 {
        self.halo
    }

    fn scratch_bytes(&self, _: Stage) -> u64 {
        0
    }

    fn apply(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        _: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        self.apply_cancellable(input, output, None, scratch, parallelism, &Cancel::never())
    }

    fn apply_cancellable(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        _: Option<&Global>,
        _: &mut [f32],
        parallelism: Parallelism,
        cancel: &Cancel,
    ) -> Result<(), Error> {
        cancel.check()?;
        let (stage, given, out) = (input.stage(), input.region(), output.region());
        let last = i64::from(stage.width) - 1;
        let reach = i64::from(self.halo);
        output.for_rows(parallelism, |y, red, green, blue| {
            if cancel.is_cancelled() {
                return;
            }
            let rows: Vec<[&[f32]; 3]> = (-reach..=reach)
                .map(|offset| input.row(i64::from(y) + offset))
                .collect();
            let here = rows[reach as usize];
            let first = (out.x0 - given.x0) as usize;
            green.copy_from_slice(&here[1][first..first + green.len()]);
            let down = y as f32 + 0.5 - self.centre[1];
            for (channel, row, terms) in [(0, red, self.terms[0]), (2, blue, self.terms[1])] {
                if terms == [0.0; 2] {
                    row.copy_from_slice(&here[channel][first..first + row.len()]);
                    continue;
                }
                for (column, value) in row.iter_mut().enumerate() {
                    let x = out.x0 + column as u32;
                    let across = x as f32 + 0.5 - self.centre[0];
                    let gain =
                        terms[0] + terms[1] * ((across * across + down * down) * self.inverse);
                    let (dx, dy) = (across * gain, down * gain);
                    let (left, top) = (dx.floor(), dy.floor());
                    let (wx, wy) = (weights(dx - left), weights(dy - top));
                    let columns: [usize; 4] = std::array::from_fn(|i| {
                        let at = i64::from(x) + left as i64 + i as i64 - 1;
                        (at.clamp(0, last) - i64::from(given.x0)) as usize
                    });
                    let mut sum = 0.0;
                    for (j, weight) in wy.iter().enumerate() {
                        let row = rows[(reach + top as i64 + j as i64 - 1) as usize][channel];
                        sum += weight
                            * (wx[0] * row[columns[0]]
                                + wx[1] * row[columns[1]]
                                + wx[2] * row[columns[2]]
                                + wx[3] * row[columns[3]]);
                    }
                    *value = sum;
                }
            }
        });
        cancel.check()
    }

    fn gpu(&self) -> Option<GpuSpatialUnit> {
        super::gpu::lateral(&self.words())
    }

    fn is_finite(&self) -> bool {
        self.words().iter().all(|word| word.is_finite())
    }

    fn describe(&self) -> String {
        format!(
            "detail lateral(red={:?}, blue={:?}, stage={:?}, halo={})",
            self.shifts[0], self.shifts[1], self.stage, self.halo
        )
    }
}

/// The unit for these shifts, or `None` when neither plane moves.
pub(super) fn unit(red: Shift, blue: Shift, stage: Stage) -> Option<Lateral> {
    (!red.is_zero() || !blue.is_zero()).then(|| Lateral::new(red, blue, stage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::Region;
    use luxforge_reference::detail::lateral as reference;

    const STAGE: Stage = Stage {
        width: 60,
        height: 40,
    };
    /// The half-diagonal is 36 pixels, so these move the corner by about a tenth of one and less;
    /// the tests ask for more than a slider does.
    const RED: Shift = Shift {
        shift: 600.0,
        curve: 200.0,
    };
    const BLUE: Shift = Shift {
        shift: -300.0,
        curve: 0.0,
    };

    fn run(unit: &Lateral, pixels: &[[f32; 3]], out: Region) -> Vec<[f32; 3]> {
        let held = out.grown(unit.halo(STAGE), STAGE);
        let input: Vec<f32> = (0..3)
            .flat_map(|c| {
                (held.y0..held.y1()).flat_map(move |y| {
                    (held.x0..held.x1()).map(move |x| pixels[(y * STAGE.width + x) as usize][c])
                })
            })
            .collect();
        let count = out.pixels() as usize;
        let mut output = vec![0.0; 3 * count];
        unit.apply(
            &Planes::new(STAGE, held, &input).unwrap(),
            &mut PlanesMut::new(STAGE, out, &mut output).unwrap(),
            None,
            &mut [],
            Parallelism::Serial,
        )
        .unwrap();
        (0..count)
            .map(|i| [output[i], output[count + i], output[2 * count + i]])
            .collect()
    }

    fn whole() -> Region {
        Region {
            x0: 0,
            y0: 0,
            width: STAGE.width,
            height: STAGE.height,
        }
    }

    fn picture() -> Vec<[f32; 3]> {
        (0..STAGE.height)
            .flat_map(|y| (0..STAGE.width).map(move |x| (x as f32, y as f32)))
            .map(|(x, y)| {
                let wave = 0.4 + 0.3 * (0.5 * x).sin() * (0.4 * y).cos();
                [wave, 0.8 * wave, 0.6 - 0.5 * wave]
            })
            .collect()
    }

    #[test]
    fn the_planes_move_as_the_reference_moves_them() {
        let pixels = picture();
        let wide: Vec<[f64; 3]> = pixels.iter().map(|p| p.map(f64::from)).collect();
        let found = run(&Lateral::new(RED, BLUE, STAGE), &pixels, whole());
        let expected = reference(&wide, 60, [RED.shift, RED.curve], [BLUE.shift, BLUE.curve]);
        for (at, (found, expected)) in found.iter().zip(&expected).enumerate() {
            for c in 0..3 {
                assert!(
                    (f64::from(found[c]) - expected[c]).abs() < 2e-6,
                    "pixel {at}: {found:?} against {expected:?}"
                );
            }
        }
    }

    #[test]
    fn a_plane_without_a_shift_and_the_green_one_are_kept_to_the_bit() {
        let pixels = picture();
        let still = Shift {
            shift: 0.0,
            curve: 0.0,
        };
        for (found, given) in run(&Lateral::new(RED, still, STAGE), &pixels, whole())
            .iter()
            .zip(&pixels)
        {
            assert_eq!(found[1..], given[1..]);
        }
        assert!(unit(still, still, STAGE).is_none());
    }

    #[test]
    fn a_tile_is_the_whole_frames_own_pixels() {
        let pixels = picture();
        let unit = Lateral::new(RED, BLUE, STAGE);
        let frame = run(&unit, &pixels, whole());
        for (x0, y0) in [(13, 7), (0, 0), (40, 25)] {
            let out = Region {
                x0,
                y0,
                width: 20,
                height: 15,
            };
            let tile = run(&unit, &pixels, out);
            for y in 0..out.height {
                for x in 0..out.width {
                    assert_eq!(
                        tile[(y * out.width + x) as usize],
                        frame[((y + y0) * STAGE.width + x + x0) as usize]
                    );
                }
            }
        }
    }
}
