//! Dehaze: the haze model `E = t*J + (1 - t)*a` of a veil laid over the picture as it is seen,
//! inverted for a positive amount and run forward for a negative one, on encoded RGB.
//!
//! ```text
//! d(p)          = min over channels of clamp(encode(I_red_c(p)) / encode(A_c), 0, 1)
//! dark(p)       = max over the (2*r_dark+1)^2 window of min over the (2*r_dark+1)^2 window of d
//! (base, slope) = (1, OMEGA_MAX * s) for amount > 0, (1 - VEIL_MAX * s, VEIL_SLOPE * s) for
//!                 amount < 0                                    s = |amount| / 100
//! t_raw         = base - slope * dark^DARK_EXPONENT
//! (a, b)        = guided_filter(encode(luminance(I_red)), t_raw, r_guide, EPS_DEHAZE)'s smoothed
//!                 coefficients
//! t             = clamp(upsample(a, 4) * encode(luminance(I)) + upsample(b, 4), base - slope, base)
//! light_c       = encode(A_c) drawn AIRLIGHT_NEUTRAL of the way to the channels' mean
//!
//! amount > 0 :  out_c = decode((encode(I_c) - light_c) / t + light_c)
//! amount < 0 :  out_c = decode((encode(I_c) - light_c) * t + light_c)
//! ```
//!
//! Frozen in `docs/design/presence-study.md`. The veil is judged and removed in encoded values
//! because its contrast is seen there; in linear light the same inverse drives a clear sky to
//! saturated false colour. The minimum followed by the maximum is a morphological opening, which
//! gives the haze its extent back up to a dark object's outline; the minimum alone leaves a light
//! band of untouched haze round it. The clamps are part of the estimator, not a gamut clamp on
//! pixel values: `d` in `[0, 1]` keeps a pixel brighter than `A` from reading as opaque haze, and
//! `t` is held to the raw map's own range because the guided refinement can overshoot it beside a
//! transition. The inverse branch itself is not clamped, so a recovered value may leave `[0, 1]`
//! and is preserved. The refinement's coefficients are upsampled and applied under the
//! full-resolution pixel's own luminance: the refined map enlarged instead would run haze's
//! transmission a few pixels into a dark object beside it, which the inverse branch divides by into
//! a black outline.

use super::filters::{
    self, GUIDED_COEFFICIENT_PLANES, Geometry, Plane, PlaneMut, Rect, Scratch, box_max, box_min,
    guided_coefficients, reduced_frame, reduced_rect, upsample_guided,
};
use crate::{
    Error,
    colour::srgb,
    modules::{Global, Parallelism, Planes, PlanesMut, Reduction, Region, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};
use std::borrow::Cow;

/// The integer reduction factor per axis the transmission map is computed on.
pub(super) const REDUCTION: i64 = 4;
/// The dark-channel min and max filters' radius in full-resolution pixels at the reference long side (0.2%).
const R_DARK_6000: f64 = 12.0;
/// The guided-filter refinement radius in full-resolution pixels at the reference long side (0.4%).
const R_GUIDE_6000: f64 = 24.0;
/// The transmission guided filter's regularization, in squared encoded units.
pub(super) const EPS_DEHAZE: f32 = 1.0e-4;
/// The exponent the opened dark channel is raised to before it is read as a veil.
pub(super) const DARK_EXPONENT: f32 = 0.75;
/// The veil fraction `+100` removes where the photograph is all haze, which bounds the recovery
/// gain at `1 / (1 - OMEGA_MAX)`. Well short of 1: the last of a veil holds little but noise and
/// the airlight's own tint, which a full inverse blows up into false colour.
const OMEGA_MAX: f64 = 0.48;
/// The veil `-100` adds everywhere, haze-free or not, and the further veil it adds where the
/// photograph is all haze.
pub(super) const VEIL_MAX: f64 = 0.24;
pub(super) const VEIL_SLOPE: f64 = 0.68;
/// How far the encoded airlight is drawn toward its own grey: a sky's own blue would otherwise be
/// read wholly as haze and leave its complement behind.
pub(super) const AIRLIGHT_NEUTRAL: f32 = 0.5;
/// The floor on each channel of the atmospheric light, so `I / A` is always finite.
pub(super) const A_FLOOR: f64 = 1.0e-3;
/// The fraction of the host reduction's brightest dark-channel pixels averaged for `A`.
const ATMOSPHERE_FRACTION: f64 = 0.001;
/// The minimum number of reduction pixels averaged for `A`.
pub(super) const ATMOSPHERE_MIN_COUNT: usize = 16;
/// [`ATMOSPHERE_FRACTION`] as the divisor it is: the CPU's `ceil(fraction * n)` is `ceil(n /
/// divisor)` exactly for every reduction the host builds, which the GPU computes in integers.
pub(super) const ATMOSPHERE_DIVISOR: u32 = 1000;

/// Dehaze's dark-channel filters' radius on its reduced grid.
pub(super) fn dark_radius(long_side: u32) -> i64 {
    filters::reduced_radius(filters::scaled_radius(R_DARK_6000, long_side), REDUCTION)
}

/// Dehaze's transmission guided-filter radius on its reduced grid.
pub(super) fn guide_radius(long_side: u32) -> i64 {
    filters::reduced_radius(filters::scaled_radius(R_GUIDE_6000, long_side), REDUCTION)
}

/// Dehaze's halo in full-resolution pixels: the dark channel's min and max filters and the
/// guided filter are sequential on the reduced grid, so their reduced reaches add.
pub(super) fn halo(long_side: u32) -> i64 {
    filters::reduced_halo(
        2 * dark_radius(long_side) + 2 * guide_radius(long_side),
        REDUCTION,
    )
}

/// The Dehaze unit of one compiled Presence operation. `long_side` is the compiled stage's, as in
/// [`super::texture::Texture`].
#[derive(Debug)]
pub(super) struct Dehaze {
    amount: f64,
    long_side: u32,
    base: f32,
    slope: f32,
    r_dark: i64,
    r_guide: i64,
}

impl Dehaze {
    pub(super) fn new(amount: f64, long_side: u32) -> Self {
        let strength = amount.abs() / 100.0;
        let (base, slope) = if amount >= 0.0 {
            (1.0, OMEGA_MAX * strength)
        } else {
            (1.0 - VEIL_MAX * strength, VEIL_SLOPE * strength)
        };
        Self {
            amount,
            long_side,
            base: base as f32,
            slope: slope as f32,
            r_dark: dark_radius(long_side),
            r_guide: guide_radius(long_side),
        }
    }

    /// The coefficients the GPU description writes as its words.
    pub(super) fn dark_radius(&self) -> i64 {
        self.r_dark
    }

    pub(super) fn guide_radius(&self) -> i64 {
        self.r_guide
    }

    pub(super) fn base(&self) -> f32 {
        self.base
    }

    pub(super) fn slope(&self) -> f32 {
        self.slope
    }

    /// Whether the unit removes the veil, which is the inverse branch, or deepens it.
    pub(super) fn positive(&self) -> bool {
        self.amount > 0.0
    }

    /// Whether the amount is 0: a unit only the GPU shape holds, which changes nothing.
    pub(super) fn neutral(&self) -> bool {
        self.amount == 0.0
    }

    /// Every rectangle filling `output` of `stage` reads, as [`SpatialUnit::apply`] has always
    /// computed them.
    fn rects(&self, stage: Stage, output: Region) -> Rects {
        let frame = Rect::frame(i64::from(stage.width), i64::from(stage.height));
        let out = Rect::of(output);
        let (reduced_width, reduced_height) = reduced_frame(frame.x1, frame.y1, REDUCTION);
        let reduced_frame_rect = Rect::frame(reduced_width, reduced_height);
        let refined = reduced_rect(out, REDUCTION)
            .expand(1)
            .clip(reduced_frame_rect);
        let raw = refined.expand(2 * self.r_guide).clip(reduced_frame_rect);
        let opened = raw.expand(self.r_dark).clip(reduced_frame_rect);
        let dark_source = opened.expand(self.r_dark).clip(reduced_frame_rect);
        Rects {
            frame,
            out,
            reduced_frame: reduced_frame_rect,
            refined,
            raw,
            opened,
            dark_source,
        }
    }

    /// [`SpatialUnit::apply`], with the guide and the dark channel's input computed from the
    /// block means.
    fn run(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        global: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        // A missing estimate is never silently treated as neutral: the effect would be omitted from
        // the render without saying so.
        let values = global
            .map(Global::values)
            .filter(|values| values.len() == 3);
        let Some(values) = values else {
            return Err(Error::internal(
                "dehaze was evaluated without its atmospheric light",
            ));
        };
        let atmosphere =
            [values[0], values[1], values[2]].map(|value| srgb::encode_f32(value as f32));

        let Rects {
            frame,
            out,
            reduced_frame: reduced_frame_rect,
            refined: refined_rect,
            raw: raw_rect,
            opened: opened_rect,
            dark_source: dark_source_rect,
        } = self.rects(input.stage(), output.region());
        if out.is_empty() {
            return Ok(());
        }
        let geometry = Geometry::new(frame.x1, frame.y1, out);
        let reduced_geometry = Geometry::new(
            reduced_frame_rect.x1,
            reduced_frame_rect.y1,
            reduced_frame_rect,
        );

        let mut scratch = Scratch::new(scratch);
        let transmission_buffer = scratch.take(out.pixels())?;
        let red_buffer = scratch.take(dark_source_rect.pixels())?;
        let green_buffer = scratch.take(dark_source_rect.pixels())?;
        let blue_buffer = scratch.take(dark_source_rect.pixels())?;
        let normalized_buffer = scratch.take(dark_source_rect.pixels())?;
        let eroded_buffer = scratch.take(opened_rect.pixels())?;
        let dark_buffer = scratch.take(raw_rect.pixels())?;
        let raw_buffer = scratch.take(raw_rect.pixels())?;
        let guide_buffer = scratch.take(raw_rect.pixels())?;
        let coefficient_buffers = [
            scratch.take(refined_rect.pixels())?,
            scratch.take(refined_rect.pixels())?,
        ];

        // The 4x reduction of the operation's own input, block-averaged on the grid anchored at the
        // stage origin exactly as the host's own reduction is.
        let mut reduced_planes = [
            PlaneMut::over(red_buffer, reduced_geometry, dark_source_rect)?,
            PlaneMut::over(green_buffer, reduced_geometry, dark_source_rect)?,
            PlaneMut::over(blue_buffer, reduced_geometry, dark_source_rect)?,
        ];
        let mut normalized = PlaneMut::over(normalized_buffer, reduced_geometry, dark_source_rect)?;
        let [red, green, blue] = &mut reduced_planes;
        // The blocks' columns, all inside the stage (the last block stops at its edge), so the
        // block sums read the input's rows as slices, as do the output's reads below.
        let blocks_x0 = dark_source_rect.x0 * REDUCTION;
        let columns = filters::input_columns(
            input,
            blocks_x0,
            (dark_source_rect.x1 * REDUCTION).min(frame.x1),
        );
        filters::for_rows_of(
            parallelism,
            [red, green, blue, &mut normalized],
            |j, rows| {
                let y0 = j * REDUCTION;
                let y1 = ((j + 1) * REDUCTION).min(frame.y1);
                let lines: [[&[f32]; 3]; REDUCTION as usize] = std::array::from_fn(|line| {
                    let y = (y0 + line as i64).min(y1 - 1);
                    input.row(y).map(|plane| &plane[columns.clone()])
                });
                let lines = &lines[..(y1 - y0) as usize];
                for i in dark_source_rect.x0..dark_source_rect.x1 {
                    let x0 = (i * REDUCTION - blocks_x0) as usize;
                    let x1 = (((i + 1) * REDUCTION).min(frame.x1) - blocks_x0) as usize;
                    let mut sums = [0.0_f64; 3];
                    let mut count = 0.0_f64;
                    for line in lines {
                        let [r, g, b] = line.map(|plane| &plane[x0..x1]);
                        for ((r, g), b) in r.iter().zip(g).zip(b) {
                            sums[0] += f64::from(*r);
                            sums[1] += f64::from(*g);
                            sums[2] += f64::from(*b);
                            count += 1.0;
                        }
                    }
                    let column = (i - dark_source_rect.x0) as usize;
                    let mut smallest = f32::INFINITY;
                    for (channel, sum) in sums.iter().enumerate() {
                        let mean = (sum / count) as f32;
                        rows[channel][column] = mean;
                        let ratio = srgb::encode_f32(mean) / atmosphere[channel];
                        smallest = smallest.min(ratio.clamp(0.0, 1.0));
                    }
                    rows[3][column] = smallest;
                }
            },
        );

        let mut dark = PlaneMut::over(dark_buffer, reduced_geometry, raw_rect)?;
        self.dark_channel(
            &normalized.as_plane(),
            PlaneMut::over(eroded_buffer, reduced_geometry, opened_rect)?,
            &mut dark,
            &mut scratch,
            reduced_frame_rect,
            parallelism,
        )?;

        let mut raw = PlaneMut::over(raw_buffer, reduced_geometry, raw_rect)?;
        let mut guide = PlaneMut::over(guide_buffer, reduced_geometry, raw_rect)?;
        let dark = dark.as_plane();
        let means = reduced_planes.each_ref().map(|plane| plane.as_plane());
        filters::for_rows_of(parallelism, [&mut raw, &mut guide], |j, rows| {
            for i in raw_rect.x0..raw_rect.x1 {
                let column = (i - raw_rect.x0) as usize;
                rows[0][column] = self.base - self.slope * dark.get(i, j).powf(DARK_EXPONENT);
                let pixel = [means[0].get(i, j), means[1].get(i, j), means[2].get(i, j)];
                rows[1][column] = filters::encoded_luminance(pixel);
            }
        });
        let [mean_a, mean_b] = coefficient_buffers;
        self.finish(
            input,
            output,
            atmosphere,
            &guide.as_plane(),
            &raw.as_plane(),
            [
                PlaneMut::over(mean_a, reduced_geometry, refined_rect)?,
                PlaneMut::over(mean_b, reduced_geometry, refined_rect)?,
            ],
            PlaneMut::over(transmission_buffer, geometry, out)?,
            &mut scratch,
            parallelism,
        )
    }

    /// The dark channel over `dark`'s rectangle: the normalized means opened by the dark-channel
    /// window, their minimum over it into `eroded` and that one's maximum.
    fn dark_channel(
        &self,
        normalized: &Plane<'_>,
        mut eroded: PlaneMut<'_>,
        dark: &mut PlaneMut<'_>,
        scratch: &mut Scratch<'_>,
        reduced_frame: Rect,
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        let mut temp = scratch.branch();
        let temp_buffer = temp.take(
            eroded
                .rect()
                .expand_y(self.r_dark)
                .clip(reduced_frame)
                .pixels(),
        )?;
        box_min(
            normalized,
            self.r_dark,
            &mut eroded,
            temp_buffer,
            parallelism,
        )?;
        box_max(
            &eroded.as_plane(),
            self.r_dark,
            dark,
            temp_buffer,
            parallelism,
        )
    }

    /// The transmission refined under the guide, its coefficients upsampled and applied to the
    /// output's own encoded luminance into `transmission`, then the model inverted or run forward
    /// over the output.
    #[allow(clippy::too_many_arguments)]
    fn finish(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        atmosphere: [f32; 3],
        guide: &Plane<'_>,
        raw: &Plane<'_>,
        [mut mean_a, mut mean_b]: [PlaneMut<'_>; 2],
        mut transmission: PlaneMut<'_>,
        scratch: &mut Scratch<'_>,
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        let out = Rect::of(output.region());
        guided_coefficients(
            guide,
            raw,
            self.r_guide,
            EPS_DEHAZE,
            (&mut mean_a, &mut mean_b),
            scratch,
            parallelism,
        )?;
        filters::encode(input, &mut transmission, parallelism);
        upsample_guided(
            [&mean_a.as_plane(), &mean_b.as_plane()],
            REDUCTION,
            &mut transmission,
            parallelism,
        );
        let grey = (atmosphere[0] + atmosphere[1] + atmosphere[2]) / 3.0;
        let light = atmosphere.map(|value| value + AIRLIGHT_NEUTRAL * (grey - value));
        let (least, most) = (self.base - self.slope, self.base);
        let positive = self.amount > 0.0;
        let transmission = transmission.as_plane();
        let columns = filters::input_columns(input, out.x0, out.x1);
        output.for_rows(parallelism, |y, red, green, blue| {
            let y = i64::from(y);
            // Every row cut to the output's width, so the loop indexes them with no bounds check.
            let width = red.len();
            let (green, blue) = (&mut green[..width], &mut blue[..width]);
            let [r, g, b] = input.row(y).map(|plane| &plane[columns.clone()][..width]);
            let transmission = &transmission.span(y, out.x0, out.x1)[..width];
            for column in 0..width {
                let pixel = [r[column], g[column], b[column]];
                let t = transmission[column].clamp(least, most);
                let gain = if positive { 1.0 / t } else { t };
                let value: [f32; 3] = std::array::from_fn(|channel| {
                    let from = srgb::encode_f32(pixel[channel]) - light[channel];
                    srgb::decode_f32(from * gain + light[channel])
                });
                [red[column], green[column], blue[column]] = value;
            }
        });
        Ok(())
    }
}

/// The rectangles one output rectangle of Dehaze reads ([`Dehaze::rects`]), on the reduced grid
/// but for the frame and the output.
#[derive(Clone, Copy)]
struct Rects {
    frame: Rect,
    out: Rect,
    reduced_frame: Rect,
    /// The refinement's coefficients: the output's blocks and one more for the upsample.
    refined: Rect,
    /// The raw transmission and the guide the guided filter reads around it.
    raw: Rect,
    /// The minima the opening's maximum reads around the raw transmission.
    opened: Rect,
    /// The block means the opening's minimum reads around those: the unit's reach in the grid.
    dark_source: Rect,
}

impl SpatialUnit for Dehaze {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "presence.dehaze",
            [
                self.amount.to_bits(),
                u64::from(self.long_side),
                u64::from(self.base.to_bits()),
                u64::from(self.slope.to_bits()),
                self.r_dark as u64,
                self.r_guide as u64,
            ],
        )
    }

    fn halo(&self, _: Stage) -> u32 {
        halo(self.long_side) as u32
    }

    /// The full-resolution transmission over the input region, the reduced grid's three colour
    /// planes, its seven estimator planes and the guided filter's own.
    fn scratch_bytes(&self, region: Stage) -> u64 {
        let full = filters::region_values(region);
        let reduced = filters::reduced_values(region, REDUCTION as u32)
            .saturating_mul(10 + GUIDED_COEFFICIENT_PLANES as u64);
        filters::scratch_bytes(full.saturating_add(reduced))
    }

    /// The atmospheric light reads the reduction and nothing of this unit, so its identity is the
    /// estimator alone: every Dehaze amount over the same stage prepares from one stored estimate,
    /// and a new amount reduces nothing.
    fn estimate_key(&self) -> Option<Cow<'static, str>> {
        Some(Cow::Borrowed("presence dehaze atmospheric light"))
    }

    /// The atmospheric light: the pointwise channel minimum of the host's 1/16-per-side reduction,
    /// the brightest [`ATMOSPHERE_FRACTION`] of those pixels (at least [`ATMOSPHERE_MIN_COUNT`]),
    /// their per-channel mean, floored at [`A_FLOOR`]. Three `f64`, 24 bytes.
    ///
    /// The ordering is total — value first, then the smaller row-major index — so the selection is
    /// deterministic for any input, including a constant frame.
    fn prepare(&self, reduction: &Reduction) -> Option<Global> {
        let width = reduction.width();
        let height = reduction.height();
        let pixels = (u64::from(width) * u64::from(height)) as usize;
        if pixels == 0 {
            return None;
        }
        let mut dark: Vec<(f64, u32)> = Vec::with_capacity(pixels);
        for y in 0..height {
            for x in 0..width {
                let pixel = reduction.pixel(x, y)?;
                let value = f64::from(pixel[0])
                    .min(f64::from(pixel[1]))
                    .min(f64::from(pixel[2]));
                dark.push((value, y * width + x));
            }
        }
        let count = ATMOSPHERE_MIN_COUNT
            .max((ATMOSPHERE_FRACTION * pixels as f64).ceil() as usize)
            .clamp(1, pixels);
        // Descending by dark value, ties broken by the smaller index: the same total order the
        // reference sorts by, so the selected set is the same. Selecting rather than sorting is
        // linear and the average below does not depend on the order within the set.
        let order = |left: &(f64, u32), right: &(f64, u32)| {
            right.0.total_cmp(&left.0).then(left.1.cmp(&right.1))
        };
        if count < pixels {
            dark.select_nth_unstable_by(count - 1, order);
        }
        let mut sums = [0.0_f64; 3];
        for (_, index) in dark.iter().take(count) {
            let x = index % width;
            let y = index / width;
            let pixel = reduction.pixel(x, y)?;
            for (channel, sum) in sums.iter_mut().enumerate() {
                *sum += f64::from(pixel[channel]);
            }
        }
        let atmosphere: Vec<f64> = sums
            .iter()
            .map(|sum| (sum / count as f64).max(A_FLOOR))
            .collect();
        Global::new(atmosphere).ok()
    }

    fn apply(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        global: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        self.run(input, output, global, scratch, parallelism)
    }

    /// Dehaze reading its atmospheric light from the plane its light link writes.
    fn gpu(&self) -> Option<GpuSpatialUnit> {
        Some(super::gpu::dehaze(self))
    }

    /// The atmospheric light from the whole input stage at full resolution: the 16-pixel block
    /// means and the selection [`Self::prepare`] makes from them. It reads no amount.
    fn gpu_light(&self, stage: Stage) -> Option<crate::render::gpu::GpuLightPasses> {
        Some(super::gpu::dehaze_light(stage))
    }

    fn is_finite(&self) -> bool {
        self.amount.is_finite() && self.base.is_finite() && self.slope.is_finite()
    }

    fn describe(&self) -> String {
        format!(
            "presence dehaze(amount={:+}, long side {})",
            self.amount, self.long_side
        )
    }
}
