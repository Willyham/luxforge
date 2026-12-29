//! Lens vignetting: the light a lens loses toward the picture's corners, given back
//! (`docs/design/lens-vignetting.md`). A gain on linear light that grows with the distance from the
//! centre, ahead of every other Detail unit but the lateral one's resampling, so noise reduction
//! and sharpening see the light evened out.
use crate::{
    Cancel, Error,
    modules::{Global, Parallelism, Planes, PlanesMut, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};

/// What an Amount of 100 brightens the corners by, in stops.
const STOPS: f64 = 2.0;
/// The power of the distance the gain grows by at Midpoint 50, and how far 50 more or less scales
/// it: 1.5 at 0, which reaches far in, to 6 at 100, which keeps to the corners.
const POWER: f64 = 3.0;

#[derive(Debug)]
pub(super) struct Falloff {
    amount: f64,
    midpoint: f64,
    stage: Stage,
    centre: [f32; 2],
    /// One over the squared half-diagonal.
    inverse: f32,
    /// The corner's gain as a natural logarithm, and half the power, which the squared distance is
    /// raised to.
    corner: f32,
    power: f32,
}

impl Falloff {
    pub fn new(amount: f64, midpoint: f64, stage: Stage) -> Self {
        let (width, height) = (f64::from(stage.width), f64::from(stage.height));
        Self {
            amount,
            midpoint,
            stage,
            centre: [(width / 2.0) as f32, (height / 2.0) as f32],
            inverse: (4.0 / (width * width + height * height)) as f32,
            corner: (amount / 100.0 * STOPS * std::f64::consts::LN_2) as f32,
            power: (POWER / 2.0 * ((midpoint - 50.0) / 50.0).exp2()) as f32,
        }
    }

    /// The words the GPU's apply reads, in its order.
    fn words(&self) -> [f32; 5] {
        [
            self.centre[0],
            self.centre[1],
            self.inverse,
            self.corner,
            self.power,
        ]
    }
}

impl SpatialUnit for Falloff {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "detail.falloff",
            [self.amount, self.midpoint].map(f64::to_bits),
        )
        .with_words(self.words().map(|word| u64::from(word.to_bits())))
    }

    fn halo(&self, _: Stage) -> u32 {
        0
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
        let out = output.region();
        let first = (out.x0 - input.region().x0) as usize;
        output.for_rows(parallelism, |y, red, green, blue| {
            if cancel.is_cancelled() {
                return;
            }
            let given = input.row(i64::from(y)).map(|row| &row[first..]);
            let down = y as f32 + 0.5 - self.centre[1];
            for column in 0..red.len() {
                let across = (out.x0 + column as u32) as f32 + 0.5 - self.centre[0];
                let squared = (across * across + down * down) * self.inverse;
                let gain = (self.corner * squared.powf(self.power)).exp();
                red[column] = given[0][column] * gain;
                green[column] = given[1][column] * gain;
                blue[column] = given[2][column] * gain;
            }
        });
        cancel.check()
    }

    fn gpu(&self) -> Option<GpuSpatialUnit> {
        super::gpu::falloff(&self.words())
    }

    fn is_finite(&self) -> bool {
        self.words().iter().all(|word| word.is_finite())
    }

    fn describe(&self) -> String {
        format!(
            "detail falloff(amount={}, midpoint={}, stage={:?})",
            self.amount, self.midpoint, self.stage
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::Region;

    const STAGE: Stage = Stage {
        width: 90,
        height: 60,
    };

    fn run(amount: f64, midpoint: f64, out: Region) -> Vec<f32> {
        let count = out.pixels() as usize;
        let mut output = vec![0.0; 3 * count];
        Falloff::new(amount, midpoint, STAGE)
            .apply(
                &Planes::new(STAGE, out, &vec![0.25; 3 * count]).unwrap(),
                &mut PlanesMut::new(STAGE, out, &mut output).unwrap(),
                None,
                &mut [],
                Parallelism::Serial,
            )
            .unwrap();
        output
    }

    /// The equation as the design writes it, at the pixel `(x, y)`.
    fn expected(amount: f64, midpoint: f64, x: u32, y: u32) -> f64 {
        let across = f64::from(x) + 0.5 - 45.0;
        let down = f64::from(y) + 0.5 - 30.0;
        let rho = across.hypot(down) / 45f64.hypot(30.0);
        let power = 3.0 * 2f64.powf((midpoint - 50.0) / 50.0);
        0.25 * 2f64.powf(amount / 50.0 * rho.powf(power))
    }

    #[test]
    fn the_gain_follows_the_equation_whole_and_in_a_tile() {
        for (amount, midpoint) in [(100.0, 50.0), (-60.0, 0.0), (35.0, 100.0)] {
            for (x0, y0, width, height) in [(0, 0, 90, 60), (71, 40, 19, 20)] {
                let found = run(
                    amount,
                    midpoint,
                    Region {
                        x0,
                        y0,
                        width,
                        height,
                    },
                );
                for y in 0..height {
                    for x in 0..width {
                        let found = f64::from(found[(y * width + x) as usize]);
                        let expected = expected(amount, midpoint, x0 + x, y0 + y);
                        assert!(
                            (found - expected).abs() < 1e-6,
                            "{amount} {midpoint} at ({x}, {y}): {found} against {expected}"
                        );
                    }
                }
            }
        }
    }
}
