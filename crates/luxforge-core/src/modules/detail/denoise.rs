use super::filters::{self, Geometry, Kernel};
use crate::{
    Cancel, Error,
    modules::{Global, Parallelism, Planes, PlanesMut, Region, SamplingScale, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};

/// A photograph's noise by level, the finest first, against that level's own: a demosaiced sensor's
/// noise is not white, and its chroma is blotches several pixels across.
const BAND_NOISE_LUMINANCE: [f64; 3] = [1.0, 0.40, 0.17];
const BAND_NOISE_CHROMA: [f64; 4] = [1.0, 0.80, 0.50, 0.22];
/// The finest level's threshold in Oklab units at strength 100, and the power of the strength.
const LUMINANCE_THRESHOLD: f64 = 0.055;
const LUMINANCE_POWER: f64 = 1.5;
const CHROMA_THRESHOLD: f64 = 0.04;
const CHROMA_POWER: f64 = 0.8;
/// Every threshold follows the lightness under it as a photograph's noise does: scaled by
/// `(TONE_PIVOT / L)^TONE_POWER`, held in a range, with `L` the first level's smoothed lightness.
pub(super) const TONE_PIVOT: f32 = 0.5;
pub(super) const TONE_POWER: f32 = 0.5;
pub(super) const TONE_RANGE: [f32; 2] = [0.7, 3.0];

/// How much every threshold is scaled by where the first level's smoothed lightness is `l`.
pub(super) fn tone(l: f32) -> f32 {
    if l <= 0.0 {
        return TONE_RANGE[1];
    }
    (TONE_PIVOT / l)
        .powf(TONE_POWER)
        .clamp(TONE_RANGE[0], TONE_RANGE[1])
}

#[derive(Debug)]
pub(super) struct Denoise {
    scale: SamplingScale,
    luminance: f64,
    colour: f64,
    luminance_detail: f32,
    colour_detail: f32,
    thresholds: Vec<[f32; 2]>,
    kernels: Vec<[Kernel; 2]>,
    halo: u32,
    /// Its GPU description holds the levels' bands across a drag's ticks ([`Self::every_level`]).
    held: bool,
}
impl Denoise {
    pub fn new(
        luminance: f64,
        luminance_detail: f64,
        colour: f64,
        colour_detail: f64,
        scale: SamplingScale,
    ) -> Self {
        let levels = if colour == 0.0 { 3 } else { 4 };
        Self::with_levels(
            luminance,
            luminance_detail,
            colour,
            colour_detail,
            scale,
            levels,
        )
    }

    /// The unit with every level it can hold, a level whose thresholds are zero changing nothing:
    /// its GPU shape (`CompileStage::gpu_shape`), whose passes do not change as Colour leaves or
    /// returns to zero, and which hold every level's band, so a tick that moves only a strength or
    /// a detail runs one pass ([`super::gpu::denoise_held`]). No CPU frame runs it; the CPU's own
    /// shape is [`Self::new`]'s.
    pub fn every_level(
        luminance: f64,
        luminance_detail: f64,
        colour: f64,
        colour_detail: f64,
        scale: SamplingScale,
    ) -> Self {
        Self {
            held: true,
            ..Self::with_levels(
                luminance,
                luminance_detail,
                colour,
                colour_detail,
                scale,
                BAND_NOISE_CHROMA.len(),
            )
        }
    }

    fn with_levels(
        luminance: f64,
        luminance_detail: f64,
        colour: f64,
        colour_detail: f64,
        scale: SamplingScale,
        levels: usize,
    ) -> Self {
        let mut kernels = filters::denoise_kernels(scale);
        kernels.truncate(levels);
        let halo = (0..2)
            .map(|axis| kernels.iter().map(|k| k[axis].radius).sum::<u32>() + 1)
            .max()
            .unwrap();
        debug_assert!(
            halo <= if scale.x == 1.0 && scale.y == 1.0 {
                filters::DENOISE_EXACT_HALO_MAX
            } else {
                filters::DENOISE_SAMPLED_HALO_MAX
            }
        );
        let strength =
            |value: f64, threshold: f64, power: f64| threshold * (value / 100.0).powf(power);
        let luminance_threshold = strength(luminance, LUMINANCE_THRESHOLD, LUMINANCE_POWER);
        let chroma_threshold = strength(colour, CHROMA_THRESHOLD, CHROMA_POWER);
        let thresholds = BAND_NOISE_CHROMA
            .iter()
            .enumerate()
            .take(levels)
            .map(|(j, chroma)| {
                let luminance = BAND_NOISE_LUMINANCE.get(j).unwrap_or(&0.0);
                [
                    (luminance_threshold * luminance) as f32,
                    (chroma_threshold * chroma) as f32,
                ]
            })
            .collect();
        Self {
            scale,
            luminance,
            colour,
            luminance_detail: (luminance_detail / 100.0) as f32,
            colour_detail: (colour_detail / 100.0) as f32,
            thresholds,
            kernels,
            halo,
            held: false,
        }
    }

    /// The planes level `level` smooths: lightness (0) while this or a later level has a lightness
    /// threshold, and a and b (1 and 2) while one has a chroma threshold. A kind whose thresholds
    /// from here on are all zero changes nothing more: lightness at the chroma-only fourth level,
    /// and a kind whose strength is zero or so small that its thresholds round to zero. The first
    /// level smooths lightness for either kind, whose thresholds follow it ([`tone`]).
    fn channels(&self, level: usize) -> std::ops::Range<usize> {
        let [luminance, chroma] =
            [0, 1].map(|kind| self.thresholds[level..].iter().any(|t| t[kind] != 0.0));
        let start = if luminance || (level == 0 && chroma) {
            0
        } else {
            1
        };
        let end = if chroma { 3 } else { 1 };
        start..end
    }
}
#[cfg(feature = "qualification")]
impl Denoise {
    /// The per-level thresholds `[luminance, chroma]` the unit holds.
    pub(super) fn thresholds(&self) -> &[[f32; 2]] {
        &self.thresholds
    }
}
impl SpatialUnit for Denoise {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "detail.denoise",
            [
                self.scale.x.to_bits(),
                self.scale.y.to_bits(),
                self.luminance.to_bits(),
                self.colour.to_bits(),
                u64::from(self.luminance_detail.to_bits()),
                u64::from(self.colour_detail.to_bits()),
                u64::from(self.halo),
            ],
        )
        .with_words(
            self.thresholds
                .iter()
                .flatten()
                .map(|v| u64::from(v.to_bits())),
        )
        .with_words(self.kernels.iter().flatten().flat_map(|k| {
            std::iter::once(u64::from(k.radius))
                .chain(std::iter::once(k.taps.len() as u64))
                .chain(
                    k.taps
                        .iter()
                        .flat_map(|&(at, w)| [at as u64, u64::from(w.to_bits())]),
                )
        }))
    }

    fn halo(&self, _: Stage) -> u32 {
        self.halo
    }
    fn scratch_bytes(&self, region: Stage) -> u64 {
        filters::scratch_bytes(region, 14)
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
        scratch: &mut [f32],
        parallelism: Parallelism,
        cancel: &Cancel,
    ) -> Result<(), Error> {
        cancel.check()?;
        let stage = input.stage();
        let out = output.region();
        if out.is_empty() {
            return Ok(());
        }
        let held = out.grown(self.halo, stage);
        let geometry = Geometry { stage, held };
        let len = held.pixels() as usize;
        let mut scratch = scratch;
        let lab = filters::take(&mut scratch, 3 * len)?;
        let mut coarse = filters::take(&mut scratch, 3 * len)?;
        let mut next = filters::take(&mut scratch, 3 * len)?;
        let temporary = filters::take(&mut scratch, len)?;
        let delta = filters::take(&mut scratch, 3 * len)?;
        let scales = filters::take(&mut scratch, len)?;
        filters::lab(input, lab, geometry, parallelism, cancel)?;
        let first = self.channels(0);
        coarse[first.start * len..first.end * len]
            .copy_from_slice(&lab[first.start * len..first.end * len]);
        delta.fill(0.0);
        let mut valid = held;
        for (level, (kernels, thresholds)) in self.kernels.iter().zip(&self.thresholds).enumerate()
        {
            cancel.check()?;
            let next_valid = valid.shrunk(kernels[0].radius.max(kernels[1].radius), stage);
            for c in self.channels(level) {
                filters::smooth_band(
                    &mut coarse[c * len..(c + 1) * len],
                    valid,
                    &mut next[c * len..(c + 1) * len],
                    temporary,
                    geometry,
                    next_valid,
                    kernels,
                    parallelism,
                    cancel,
                )?;
            }
            // The shrinkage reads the band only where this level wrote it.
            filters::guard(next_valid, out.grown(1, stage));
            if level == 0 {
                let smoothed = &next[..len];
                let first = (out.x0 - held.x0) as usize;
                filters::rows(scales, geometry, out, parallelism, cancel, |y, row| {
                    let l = geometry.span(smoothed, i64::from(y), first, row.len());
                    for (scale, &l) in row.iter_mut().zip(l) {
                        *scale = tone(l);
                    }
                })?;
            }
            shrink(
                coarse,
                scales,
                delta,
                geometry,
                out,
                *thresholds,
                [self.luminance_detail, self.colour_detail],
                parallelism,
                cancel,
            )?;
            // The next level smooths this level's smoothing, which `next` holds over `next_valid`:
            // the planes trade places rather than copy, because every later read of the level's
            // input lies inside `next_valid` (`smooth_band`'s guard), the band is not read again
            // and a plane this level did not smooth is not smoothed again.
            std::mem::swap(&mut coarse, &mut next);
            valid = next_valid;
            #[cfg(test)]
            filters::finished_level(cancel);
        }
        finish(input, output, lab, delta, geometry, parallelism, cancel)
    }
    fn gpu(&self) -> Option<GpuSpatialUnit> {
        let details = [self.luminance_detail, self.colour_detail];
        if self.held {
            super::gpu::denoise_held(&self.kernels, &self.thresholds, details)
        } else {
            super::gpu::denoise(&self.kernels, &self.thresholds, details)
        }
    }
    fn is_finite(&self) -> bool {
        self.thresholds.iter().flatten().all(|v| v.is_finite())
            && self.luminance_detail.is_finite()
            && self.colour_detail.is_finite()
    }
    fn describe(&self) -> String {
        format!(
            "detail denoise(luminance={}, detail={}, colour={}, detail={}, scale={:?}, halo={})",
            self.luminance,
            self.luminance_detail,
            self.colour,
            self.colour_detail,
            self.scale,
            self.halo
        )
    }
}

/// The unit's last pass: each pixel of `output` reconstructed from its input, its Oklab `lab` and
/// the levels' change `delta`, both planar L, a and b over `geometry.held`. A pixel's
/// reconstruction reads its own place alone, which lies inside the stage, so it reads row slices
/// of the planes and the input with no clamp, the columns checked once.
pub(super) fn finish(
    input: &Planes<'_>,
    output: &mut PlanesMut<'_>,
    lab: &[f32],
    delta: &[f32],
    geometry: Geometry,
    parallelism: Parallelism,
    cancel: &Cancel,
) -> Result<(), Error> {
    let out = output.region();
    if out.is_empty() {
        return cancel.check();
    }
    filters::guard(geometry.held, out);
    let first = (out.x0 - geometry.held.x0) as usize;
    let columns = filters::input_columns(input, out.x0, out.x1());
    let len = geometry.held.pixels() as usize;
    let lab: [&[f32]; 3] = std::array::from_fn(|c| &lab[c * len..(c + 1) * len]);
    let delta: [&[f32]; 3] = std::array::from_fn(|c| &delta[c * len..(c + 1) * len]);
    output.for_rows(parallelism, |y, red, green, blue| {
        if cancel.is_cancelled() {
            return;
        }
        let (n, y) = (red.len(), i64::from(y));
        let l = geometry.span(lab[0], y, first, n);
        let a = geometry.span(lab[1], y, first, n);
        let b = geometry.span(lab[2], y, first, n);
        let dl = geometry.span(delta[0], y, first, n);
        let da = geometry.span(delta[1], y, first, n);
        let db = geometry.span(delta[2], y, first, n);
        let rgb = filters::input_row(input, y, &columns, n);
        let (green, blue) = (&mut green[..n], &mut blue[..n]);
        for column in 0..n {
            let value = filters::reconstruct(
                [rgb[0][column], rgb[1][column], rgb[2][column]],
                [l[column], a[column], b[column]],
                [dl[column], da[column], db[column]],
            );
            [red[column], green[column], blue[column]] = value;
        }
    });
    cancel.check()
}

/// One level's soft shrinkage over `out`, added to `delta`: for each channel kind with a threshold,
/// the non-negative garrote of the level's detail `band`, its threshold lowered where the band's
/// mean energy over the 3 x 3 neighbourhood is high and scaled by the pixel's own [`tone`] in
/// `scales`. `band` and `delta` are planar L, a and b over `geometry.held`, `scales` one plane of it. One pass over the rows computes each kind's energy and factor once per pixel,
/// and chroma's factor scales a and b alike.
#[allow(clippy::too_many_arguments)]
pub(super) fn shrink(
    band: &[f32],
    scales: &[f32],
    delta: &mut [f32],
    geometry: Geometry,
    out: Region,
    thresholds: [f32; 2],
    details: [f32; 2],
    parallelism: Parallelism,
    cancel: &Cancel,
) -> Result<(), Error> {
    let [luminance, chroma] = thresholds;
    if luminance == 0.0 && chroma == 0.0 {
        return Ok(());
    }
    if !out.is_empty() {
        filters::guard(geometry.held, out.grown(1, geometry.stage));
    }
    let len = geometry.held.pixels() as usize;
    let (l, ab) = band.split_at(len);
    let (a, b) = ab.split_at(len);
    let (delta_l, delta_ab) = delta.split_at_mut(len);
    let (delta_a, delta_b) = delta_ab.split_at_mut(len);
    // Only the first and last stage columns clamp a neighbour. Each is a run of one over its three
    // taps gathered; the columns between are one run over the held rows themselves.
    let width = i64::from(geometry.stage.width);
    let held = i64::from(geometry.held.x0);
    let (x0, x1) = (i64::from(out.x0), i64::from(out.x1()));
    let start = 1.clamp(x0, x1);
    let end = (width - 1).clamp(start, x1);
    let clamped = |x: i64| (x.clamp(0, width - 1) - held) as usize;
    let edges: Vec<(usize, [usize; 3])> = (x0..start)
        .chain(end..x1)
        .map(|x| ((x - x0) as usize, [x - 1, x, x + 1].map(clamped)))
        .collect();
    let interior = (start < end).then(|| {
        let taps = (start - 1 - held) as usize..(end + 1 - held) as usize;
        (taps, (start - x0) as usize..(end - x0) as usize)
    });
    let gather = |rows: [&[f32]; 3], taps: [usize; 3]| rows.map(|row| taps.map(|i| row[i]));
    filters::rows_of(
        [delta_l, delta_a, delta_b],
        geometry,
        out,
        parallelism,
        cancel,
        |y, [delta_l, delta_a, delta_b]| {
            let scales = geometry.span(
                scales,
                i64::from(y),
                (out.x0 - geometry.held.x0) as usize,
                (x1 - x0) as usize,
            );
            if luminance != 0.0 {
                let l = around(l, geometry, y);
                for &(i, taps) in &edges {
                    let l = gather(l, taps);
                    let l = l.each_ref().map(|taps| &taps[..]);
                    lightness(
                        l,
                        &scales[i..=i],
                        &mut delta_l[i..=i],
                        luminance,
                        details[0],
                    );
                }
                if let Some((taps, run)) = interior.clone() {
                    let l = l.map(|row| &row[taps.clone()]);
                    lightness(
                        l,
                        &scales[run.clone()],
                        &mut delta_l[run],
                        luminance,
                        details[0],
                    );
                }
            }
            if chroma != 0.0 {
                let (a, b) = (around(a, geometry, y), around(b, geometry, y));
                for &(i, taps) in &edges {
                    let (a, b) = (gather(a, taps), gather(b, taps));
                    let (a, b) = (a.each_ref().map(|t| &t[..]), b.each_ref().map(|t| &t[..]));
                    let (delta_a, delta_b) = (&mut delta_a[i..=i], &mut delta_b[i..=i]);
                    colour(a, b, &scales[i..=i], delta_a, delta_b, chroma, details[1]);
                }
                if let Some((taps, run)) = interior.clone() {
                    let (a, b) = (
                        a.map(|row| &row[taps.clone()]),
                        b.map(|row| &row[taps.clone()]),
                    );
                    let scales = &scales[run.clone()];
                    let (delta_a, delta_b) = (&mut delta_a[run.clone()], &mut delta_b[run]);
                    colour(a, b, scales, delta_a, delta_b, chroma, details[1]);
                }
            }
        },
    )
}

/// The held rows `y - 1`, `y` and `y + 1` of `plane`, clamped to the stage.
fn around(plane: &[f32], geometry: Geometry, y: u32) -> [&[f32]; 3] {
    [-1, 0, 1].map(|dy| geometry.row(plane, i64::from(y) + dy))
}

/// The shrinkage of lightness over a run of pixels: `rows` holds the band's rows above, at and
/// below the run from the column left of its first pixel, so pixel `j` reads `j..j + 3` of each,
/// `scales` the run's threshold scales and `delta` its change. The 3 x 3 energy adds the taps' squares from zero, row by row and
/// left to right.
fn lightness(rows: [&[f32]; 3], scales: &[f32], delta: &mut [f32], threshold: f32, detail: f32) {
    let n = delta.len();
    let scales = &scales[..n];
    let rows = rows.map(|row| &row[..n + 2]);
    for j in 0..n {
        let mut energy = 0.0;
        for row in rows {
            for k in 0..3 {
                energy += row[j + k] * row[j + k];
            }
        }
        delta[j] -= rows[1][j + 1] * share(energy, threshold * scales[j], detail);
    }
}

/// How many pixels [`colour`] takes the shares of at a time, held on the stack.
const COLOUR_RUN: usize = 128;

/// The shrinkage of chroma over a run of pixels, as [`lightness`] lays it out: a tap's energy is
/// its a squared plus its b squared, and one share of the pixel's a and b alike goes. The shares
/// of up to [`COLOUR_RUN`] pixels are taken first and then applied: the compiler vectorizes these
/// two loops and leaves one loop doing both scalar, which took 2.2 to 2.4 times as long on the M4.
fn colour(
    a: [&[f32]; 3],
    b: [&[f32]; 3],
    scales: &[f32],
    delta_a: &mut [f32],
    delta_b: &mut [f32],
    threshold: f32,
    detail: f32,
) {
    let n = delta_a.len();
    let mut shares = [0.0; COLOUR_RUN];
    for first in (0..n).step_by(COLOUR_RUN) {
        let m = COLOUR_RUN.min(n - first);
        let [a0, a1, a2] = a.map(|row| &row[first..first + m + 2]);
        let [b0, b1, b2] = b.map(|row| &row[first..first + m + 2]);
        let scales = &scales[first..first + m];
        let shares = &mut shares[..m];
        for j in 0..m {
            let mut energy = 0.0;
            for (a, b) in [(a0, b0), (a1, b1), (a2, b2)] {
                for k in 0..3 {
                    energy += a[j + k] * a[j + k] + b[j + k] * b[j + k];
                }
            }
            shares[j] = share(energy, threshold * scales[j], detail);
        }
        let (a, b) = (&a1[1..m + 1], &b1[1..m + 1]);
        let delta_a = &mut delta_a[first..first + m];
        let delta_b = &mut delta_b[first..first + m];
        for j in 0..m {
            delta_a[j] -= a[j] * shares[j];
            delta_b[j] -= b[j] * shares[j];
        }
    }
}

/// The share of a band taken off at a pixel whose 3 x 3 energy sums to `energy`: nearly all where
/// the mean energy is under the threshold squared and little where it is far over, the threshold
/// lowered where the mean is high against three thresholds squared. The pixel's own value does not
/// decide, so noise's stray peaks go with the grain around them rather than staying as specks.
#[inline(always)]
fn share(energy: f32, threshold: f32, detail: f32) -> f32 {
    let bound = (3.0 * threshold) * (3.0 * threshold);
    let energy = energy / 9.0;
    let protection = energy / (energy + bound);
    let effective = threshold * (1.0 - detail * protection);
    let effective = effective * effective;
    let whole = energy + effective;
    if whole > 0.0 { effective / whole } else { 0.0 }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    fn identity_keeps_exact_scale_and_the_gpu_shapes_extra_band() {
        let scale = SamplingScale { x: 1., y: 1. };
        let unit = Denoise::new(50., 50., 0., 50., scale);
        let shape = Denoise::every_level(50., 50., 0., 50., scale);
        assert_ne!(unit.identity(), shape.identity());
        let changed = Denoise::new(
            50.,
            50.,
            0.,
            50.,
            SamplingScale {
                x: f64::from_bits(1f64.to_bits() - 1),
                ..scale
            },
        );
        assert_ne!(unit.identity(), changed.identity());
        assert_eq!(
            unit.identity(),
            Denoise::new(50., 50., 0., 50., scale).identity()
        );
    }
}
