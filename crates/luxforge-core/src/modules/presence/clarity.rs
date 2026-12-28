//! Clarity: broad local contrast, the residual of encoded luminance against an edge-preserving base
//! computed on a 4x reduced grid, scaled by the compressive gain and reapplied.
//!
//! ```text
//! E      = encode(luminance(rgb))
//! E_red  = downsample(E, 4)
//! (a, b) = guided_self(E_red, r_red, eps(amount))'s smoothed coefficients
//! B      = upsample(a, 4) * E + upsample(b, 4)
//! delta  = soft_clip(gain_clarity(amount) * (E - B), E, LIMIT_CLARITY)
//! out    = reconstruct(rgb, L, decode(E + delta))
//! ```
//!
//! Frozen in `docs/design/presence-study.md`. The base is computed on the reduced grid because a
//! full-resolution guided filter at 1.6% of the long side would need 321 x 321 window sums per
//! pixel at 60 MP; the reduction cuts the work by sixteen and not the neighbourhood, so the halo is
//! still roughly twice the full-resolution radius. The filter's coefficients are upsampled rather
//! than its value, which enlarged would be a blur of both sides of every edge and leave a rim
//! along it.

use super::filters::{
    self, Geometry, Plane, PlaneMut, Rect, SELF_COEFFICIENT_PLANES, Scratch, downsample, full_rect,
    guided_self_coefficients, reduced_frame, reduced_rect, upsample_guided,
};
use crate::{
    Error,
    colour::{luma, srgb},
    modules::{Global, Parallelism, Planes, PlanesMut, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};

/// The integer reduction factor per axis the base is computed on.
pub(super) const REDUCTION: i64 = 4;
/// The base radius in full-resolution pixels at the reference long side: 1.6% of the long side, the
/// largest round value whose halo leaves margin inside the host's 512 px bound at 60 MP.
const R_CLARITY_6000: f64 = 96.0;
/// The guided filter's regularization in squared encoded units, by the amount's sign: `a = 0.5` at
/// a window standard deviation of `0.1` encoded, about 26 of 255 codes, for a positive amount. A
/// negative amount's base follows only much stronger edges, so softening reaches the texture of a
/// face or a landscape evenly instead of leaving its strongest detail behind.
pub(super) const EPS_POS: f32 = 1.0e-2;
pub(super) const EPS_NEG: f32 = 8.0e-2;
/// The soft-clip limit on the encoded excursion, in encoded units.
pub(super) const LIMIT_CLARITY: f32 = 0.15;
/// `+100` doubles the broad residual; `-100` removes 0.62 of it. The negative gain is well short of
/// 1: removing the residual entirely replaces the photograph with its own base, which is a fog
/// rather than the soft rendering a negative Clarity is reached for.
const GAIN_POS: f64 = 1.0;
pub(super) const GAIN_NEG: f64 = 0.62;

/// Clarity's guided-filter radius on its reduced grid.
pub(super) fn reduced_radius(long_side: u32) -> i64 {
    filters::reduced_radius(filters::scaled_radius(R_CLARITY_6000, long_side), REDUCTION)
}

/// Clarity's halo in full-resolution pixels: one guided filter on the reduced grid, so the reduced
/// reach is twice its reduced radius.
pub(super) fn halo(long_side: u32) -> i64 {
    filters::reduced_halo(2 * reduced_radius(long_side), REDUCTION)
}

fn gain(amount: f64) -> f32 {
    (if amount >= 0.0 {
        amount / 100.0 * GAIN_POS
    } else {
        amount / 100.0 * GAIN_NEG
    }) as f32
}

/// The Clarity unit of one compiled Presence operation. `long_side` is the compiled stage's, as in
/// [`super::texture::Texture`].
#[derive(Debug)]
pub(super) struct Clarity {
    amount: f64,
    long_side: u32,
    gain: f32,
    eps: f32,
    r_red: i64,
}

impl Clarity {
    pub(super) fn new(amount: f64, long_side: u32) -> Self {
        Self {
            amount,
            long_side,
            gain: gain(amount),
            eps: if amount >= 0.0 { EPS_POS } else { EPS_NEG },
            r_red: reduced_radius(long_side),
        }
    }

    /// The base smoother's radius on the reduced grid, its regularization and the residual's gain,
    /// which the GPU description writes as its words.
    pub(super) fn reduced_radius(&self) -> i64 {
        self.r_red
    }

    pub(super) fn eps(&self) -> f32 {
        self.eps
    }

    pub(super) fn gain(&self) -> f32 {
        self.gain
    }

    /// Every rectangle filling `output` of `stage` reads, as [`SpatialUnit::apply`] has always
    /// computed them.
    fn rects(&self, stage: Stage, output: crate::modules::Region) -> Rects {
        let frame = Rect::frame(i64::from(stage.width), i64::from(stage.height));
        let out = Rect::of(output);
        let (reduced_width, reduced_height) = reduced_frame(frame.x1, frame.y1, REDUCTION);
        let reduced_frame_rect = Rect::frame(reduced_width, reduced_height);
        // The bilinear upsample reaches one reduced index beyond the output's own blocks, and the
        // guided filter reaches 2*r_red beyond that. The declared halo is exactly this reach.
        let base_rect = reduced_rect(out, REDUCTION)
            .expand(1)
            .clip(reduced_frame_rect);
        let reduced_source = base_rect.expand(2 * self.r_red).clip(reduced_frame_rect);
        let encoded_rect = full_rect(reduced_source, REDUCTION).clip(frame);
        Rects {
            frame,
            out,
            reduced_frame: reduced_frame_rect,
            base_rect,
            reduced_source,
            encoded_rect,
        }
    }

    /// [`SpatialUnit::apply`], with the reduced source computed.
    fn run(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        scratch: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        let rects = self.rects(input.stage(), output.region());
        let Rects {
            frame,
            out,
            reduced_frame,
            base_rect,
            reduced_source,
            encoded_rect,
        } = rects;
        if out.is_empty() {
            return Ok(());
        }
        let geometry = Geometry::new(frame.x1, frame.y1, out);
        let reduced_geometry = Geometry::new(reduced_frame.x1, reduced_frame.y1, reduced_frame);

        let mut scratch = Scratch::new(scratch);
        let encoded_buffer = scratch.take(encoded_rect.pixels())?;
        let base_buffer = scratch.take(out.pixels())?;
        let reduced_buffer = scratch.take(reduced_source.pixels())?;
        let coefficient_buffers = [
            scratch.take(base_rect.pixels())?,
            scratch.take(base_rect.pixels())?,
        ];

        let mut encoded = PlaneMut::over(encoded_buffer, geometry, encoded_rect)?;
        filters::encode(input, &mut encoded, parallelism);
        let encoded: Plane<'_> = encoded.as_plane();

        let mut encoded_reduced = PlaneMut::over(reduced_buffer, reduced_geometry, reduced_source)?;
        downsample(&encoded, REDUCTION, &mut encoded_reduced, parallelism);
        let [mean_a, mean_b] = coefficient_buffers;
        let mut mean_a = PlaneMut::over(mean_a, reduced_geometry, base_rect)?;
        let mut mean_b = PlaneMut::over(mean_b, reduced_geometry, base_rect)?;
        guided_self_coefficients(
            &encoded_reduced.as_plane(),
            self.r_red,
            self.eps,
            (&mut mean_a, &mut mean_b),
            &mut scratch,
            parallelism,
        )?;
        self.finish(
            input,
            output,
            &encoded,
            [&mean_a.as_plane(), &mean_b.as_plane()],
            PlaneMut::over(base_buffer, geometry, out)?,
            parallelism,
        )
    }

    /// The base's coefficients upsampled and applied to the encoded values into `base`, then the
    /// residual's compressive gain reapplied over the output: `encoded` holds at least the
    /// output's encoded values, `coefficients` the smoother's on the reduced grid around it.
    fn finish(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        encoded: &Plane<'_>,
        coefficients: [&Plane<'_>; 2],
        mut base: PlaneMut<'_>,
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        let out = Rect::of(output.region());
        base.for_rows(parallelism, |y, row| {
            row.copy_from_slice(encoded.span(y, out.x0, out.x1));
        });
        upsample_guided(coefficients, REDUCTION, &mut base, parallelism);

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
                let delta = filters::soft_clip(self.gain * residual, e, LIMIT_CLARITY);
                let value = if delta == 0.0 {
                    rgb
                } else {
                    luma::reconstruct(rgb, luma::rec709(rgb), srgb::decode_f32(e + delta))
                };
                [red[column], green[column], blue[column]] = value;
            }
        });
        Ok(())
    }
}

/// The rectangles one output rectangle of Clarity reads ([`Clarity::rects`]).
#[derive(Clone, Copy)]
struct Rects {
    frame: Rect,
    out: Rect,
    reduced_frame: Rect,
    /// The base's coefficients on the reduced grid: the output's blocks and one more for the
    /// upsample.
    base_rect: Rect,
    /// The reduced source the guided filter reads around the base: the unit's reach in the grid.
    reduced_source: Rect,
    /// The full-resolution encoded values the reduced source is the block means of.
    encoded_rect: Rect,
}

impl SpatialUnit for Clarity {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "presence.clarity",
            [
                self.amount.to_bits(),
                u64::from(self.long_side),
                u64::from(self.gain.to_bits()),
                u64::from(self.eps.to_bits()),
                self.r_red as u64,
            ],
        )
    }

    fn halo(&self, _: Stage) -> u32 {
        halo(self.long_side) as u32
    }

    /// The encoded plane and the base over the input region, and the reduced grid's own planes:
    /// the reduced source, the base's two coefficients and the guided filter's.
    fn scratch_bytes(&self, region: Stage) -> u64 {
        let full = filters::region_values(region).saturating_mul(2);
        let reduced = filters::reduced_values(region, REDUCTION as u32)
            .saturating_mul(3 + SELF_COEFFICIENT_PLANES as u64);
        filters::scratch_bytes(full.saturating_add(reduced))
    }

    fn apply(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        _: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        self.run(input, output, scratch, parallelism)
    }

    fn gpu(&self) -> Option<GpuSpatialUnit> {
        Some(super::gpu::clarity(self))
    }

    fn is_finite(&self) -> bool {
        self.amount.is_finite() && self.gain.is_finite()
    }

    fn describe(&self) -> String {
        format!(
            "presence clarity(amount={:+}, long side {})",
            self.amount, self.long_side
        )
    }
}
