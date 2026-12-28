//! Texture: fine luminance detail, the residual of encoded luminance against one edge-preserving
//! smoother of a small fixed radius, scaled by the compressive gain and reapplied.
//!
//! ```text
//! E     = encode(luminance(rgb))
//! B     = guided_self(E, r, EPS_TEXTURE)
//! delta = soft_clip(gain_texture(amount) * (E - B), E, LIMIT_TEXTURE)
//! out   = reconstruct(rgb, L, decode(E + delta))
//! ```
//!
//! Frozen in `docs/design/presence-study.md` and transcribed in `f64` at
//! `crates/luxforge-reference/src/presence.rs`. Everything finer than the radius is in the
//! residual, down to the pixel; structure coarser than it is in the base; a strong edge drives the
//! filter's `a` toward 1, so the base reproduces it, which is what keeps the overshoot small.

use super::filters::{
    self, GUIDED_SELF_PLANES, Geometry, Plane, PlaneMut, Rect, Scratch, guided_self,
};
use crate::{
    Error,
    colour::{luma, srgb},
    modules::{Global, Parallelism, Planes, PlanesMut, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};

/// The guided-filter radius in pixels at the reference long side.
const R_TEXTURE_6000: f64 = 11.0;
/// The guided filter's regularization in squared encoded units: `a = 0.5` at a window standard
/// deviation of `sqrt(EPS_TEXTURE) = 0.1` encoded, about 26 of 255 codes.
pub(super) const EPS_TEXTURE: f32 = 1.0e-2;
/// The soft-clip limit on the encoded excursion, in encoded units.
pub(super) const LIMIT_TEXTURE: f32 = 0.10;
/// Fine detail is multiplied by `1 + GAIN_POS` at `+100` and by `1 - GAIN_NEG` at `-100`.
const GAIN_POS: f64 = 0.80;
const GAIN_NEG: f64 = 0.70;

/// Texture's radius in full-resolution pixels.
pub(super) fn radius(long_side: u32) -> i64 {
    filters::scaled_radius(R_TEXTURE_6000, long_side)
}

/// Texture's halo: the guided filter's two box passes, at full resolution.
pub(super) fn halo(long_side: u32) -> i64 {
    2 * radius(long_side)
}

/// Texture's amount-to-gain mapping: piecewise linear, continuous and strictly increasing through 0.
fn gain(amount: f64) -> f32 {
    (if amount >= 0.0 {
        amount / 100.0 * GAIN_POS
    } else {
        amount / 100.0 * GAIN_NEG
    }) as f32
}

/// The Texture unit of one compiled Presence operation.
///
/// `long_side` is the long side of the stage the operation was compiled against, which is the stage
/// it runs at: the host compiles a layer against its input stage and evaluates it at that same
/// stage. Holding it means the radius, the declared halo and the rectangles `apply` reads are all
/// derived from one number, so a unit can never disagree with the halo the host reserved for it.
#[derive(Debug)]
pub(super) struct Texture {
    amount: f64,
    long_side: u32,
    gain: f32,
    r: i64,
}

impl Texture {
    /// The unit for a non-zero amount at this stage long side. The module never constructs one at
    /// amount 0: an amount-0 unit is the exact identity, so omitting it changes nothing and saves
    /// its halo and its work.
    pub(super) fn new(amount: f64, long_side: u32) -> Self {
        Self {
            amount,
            long_side,
            gain: gain(amount),
            r: radius(long_side),
        }
    }

    /// The smoother's radius and the residual's gain, which the GPU description writes as its
    /// words.
    pub(super) fn radius(&self) -> i64 {
        self.r
    }

    pub(super) fn gain(&self) -> f32 {
        self.gain
    }
}

impl SpatialUnit for Texture {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "presence.texture",
            [
                self.amount.to_bits(),
                u64::from(self.long_side),
                u64::from(self.gain.to_bits()),
                self.r as u64,
            ],
        )
    }

    /// The halo is the stage's, fixed when the unit was compiled; the host evaluates the operation
    /// at that same stage.
    fn halo(&self, _: Stage) -> u32 {
        halo(self.long_side) as u32
    }

    /// The encoded plane, the smoothed plane and the guided filter's own planes, all over the
    /// input region: every rectangle this unit builds lies inside the region the host hands it.
    fn scratch_bytes(&self, region: Stage) -> u64 {
        let values = filters::region_values(region);
        filters::scratch_bytes(values.saturating_mul(2 + GUIDED_SELF_PLANES as u64))
    }

    fn apply(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        _: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        let stage = input.stage();
        let frame = Rect::frame(i64::from(stage.width), i64::from(stage.height));
        let out = Rect::of(output.region());
        if out.is_empty() {
            return Ok(());
        }
        let geometry = Geometry::new(frame.x1, frame.y1, out);
        let encoded_rect = out.expand(2 * self.r).clip(frame);

        let mut scratch = Scratch::new(scratch);
        let encoded_buffer = scratch.take(encoded_rect.pixels())?;
        let base_buffer = scratch.take(out.pixels())?;

        // Every pass below reads its input and planes as row slices: its columns lie inside the
        // stage, where no read clamps.
        let mut encoded = PlaneMut::over(encoded_buffer, geometry, encoded_rect)?;
        let columns = filters::input_columns(input, encoded_rect.x0, encoded_rect.x1);
        encoded.for_rows(parallelism, |y, row| {
            let [red, green, blue] = input.row(y).map(|plane| &plane[columns.clone()]);
            for (value, ((r, g), b)) in row.iter_mut().zip(red.iter().zip(green).zip(blue)) {
                *value = filters::encoded_luminance([*r, *g, *b]);
            }
        });
        let encoded: Plane<'_> = encoded.as_plane();

        let mut base = PlaneMut::over(base_buffer, geometry, out)?;
        guided_self(
            &encoded,
            self.r,
            EPS_TEXTURE,
            &mut base,
            &mut scratch,
            parallelism,
        )?;

        let base = base.as_plane();
        let columns = filters::input_columns(input, out.x0, out.x1);
        output.for_rows(parallelism, |y, red, green, blue| {
            let y = i64::from(y);
            // Every row cut to the output's width, so the loop indexes them with no bounds check.
            let width = red.len();
            let (green, blue) = (&mut green[..width], &mut blue[..width]);
            let [r, g, b] = input.row(y).map(|plane| &plane[columns.clone()][..width]);
            let encoded = &encoded.span(y, out.x0, out.x1)[..width];
            let base = &base.span(y, out.x0, out.x1)[..width];
            for column in 0..width {
                let rgb = [r[column], g[column], b[column]];
                let e = encoded[column];
                let residual = e - base[column];
                let delta = filters::soft_clip(self.gain * residual, e, LIMIT_TEXTURE);
                let value = if delta == 0.0 {
                    // An exact pass-through, with no encode/decode round trip to round it.
                    rgb
                } else {
                    luma::reconstruct(rgb, luma::rec709(rgb), srgb::decode_f32(e + delta))
                };
                [red[column], green[column], blue[column]] = value;
            }
        });
        Ok(())
    }

    fn gpu(&self) -> Option<GpuSpatialUnit> {
        Some(super::gpu::texture(self))
    }

    fn is_finite(&self) -> bool {
        self.amount.is_finite() && self.gain.is_finite()
    }

    fn describe(&self) -> String {
        format!(
            "presence texture(amount={:+}, long side {})",
            self.amount, self.long_side
        )
    }
}
