//! Rebuilding clipped highlights in the developed camera planes, before the camera matrix.
//!
//! A saturated sensor site develops to its white-balance gain, so a blown neutral reads
//! `(gR, 1, gB)`: magenta, since green has the smallest gain. Each colour stops at its own
//! ceiling, and the ones that have not still say how bright the scene was. [`Rebuild`] raises a
//! clipped channel towards what the other two support and leaves every other value alone:
//!
//! - A channel's weight `w` runs smoothly from 0 at [`START`] of its ceiling to 1 at [`END`].
//! - The level `A` is the mean of the channels that are not clipped. As the last of them clips,
//!   `A` becomes the largest ceiling, so a wholly blown pixel is neutral.
//! - A clipped channel is a lower bound, so what it supports is the larger of its value and `A`.
//!   The rebuilt value is the mean of what the other two channels support, and it only ever
//!   raises the channel. A warm lamp whose red and green are clipped therefore stays warm. The
//!   mean is of linear values: on real lamplit scenes a cube-root mean leaves warm light salmon
//!   and a quadratic one leaves it yellow.
//!
//! The rule reads one pixel and nothing else in the frame, so an unrelated bright area cannot
//! change it.

use crate::{RawError, RawSource, dng::DngCorrection, native_tiles};
use std::sync::atomic::{AtomicBool, Ordering};

/// Where a channel starts to count as clipped, as a fraction of its ceiling. The HDR merge gives
/// a sample at 0.95 of its ceiling no weight, so nothing it fuses has been rebuilt.
pub(crate) const START: f32 = 0.95;
/// Where a channel counts as wholly clipped: below 1 for sensor noise and demosaic rounding.
pub(crate) const END: f32 = 0.985;

/// Temporary diagnosis of the corpus run: develop without the rebuild.
pub static DIAG_PLAIN: AtomicBool = AtomicBool::new(false);

/// Rows in one job, as the normalization's.
const JOB_ROWS: usize = 16;

/// One development's ceilings.
pub(crate) struct Rebuild<'a> {
    /// Each channel's ceiling: sensor white at its white-balance gain.
    gains: [f32; 3],
    /// A DNG whose sensor stage multiplied the mosaic before the demosaic, which moves each
    /// site's ceiling by the same factor.
    lift: Option<(&'a DngCorrection, &'a RawSource)>,
}

impl<'a> Rebuild<'a> {
    /// The rebuild of a development whose sites all clip at sensor white.
    pub(crate) fn uniform(gains: [f32; 3]) -> Self {
        Self { gains, lift: None }
    }

    pub(crate) fn of(raw: &'a RawSource, gains: [f32; 3]) -> Self {
        Self {
            lift: raw
                .dng_correction
                .as_ref()
                .filter(|correction| correction.changes_normalization())
                .map(|correction| (correction, raw)),
            ..Self::uniform(gains)
        }
    }

    /// Divide one row of the three planes by `scale` and rebuild its clipped pixels.
    fn row(&self, y: usize, scale: f32, rows: [&mut [f32]; 3]) -> Result<(), RawError> {
        let [red, green, blue] = rows;
        // A sensor-stage gain below one lowers a ceiling; half is below any real map's.
        let start = if self.lift.is_some() { 0.5 } else { 1.0 } * START;
        let floor = self.gains.map(|gain| gain * start);
        for (x, ((r, g), b)) in red.iter_mut().zip(green).zip(blue).enumerate() {
            *r /= scale;
            *g /= scale;
            *b /= scale;
            if DIAG_PLAIN.load(Ordering::Relaxed) {
                continue;
            }
            if *r <= floor[0] && *g <= floor[1] && *b <= floor[2] {
                continue;
            }
            let mut ceiling = self.gains;
            if let Some((correction, raw)) = self.lift {
                for (c, ceiling) in ceiling.iter_mut().enumerate() {
                    *ceiling *= site_lift(correction, raw, x, y, c)?;
                }
            }
            [*r, *g, *b] = rebuilt([*r, *g, *b], ceiling);
        }
        Ok(())
    }
}

/// The camera value `v` of a pixel whose channels clip at `ceiling`, its clipped ones raised.
fn rebuilt(v: [f32; 3], ceiling: [f32; 3]) -> [f32; 3] {
    let w: [f32; 3] = std::array::from_fn(|c| {
        let t = ((v[c] / ceiling[c] - START) / (END - START)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    });
    if w == [0.0; 3] {
        return v;
    }
    let blown = w[0] * w[1] * w[2];
    let (mut sum, mut weight) = (blown * ceiling[0].max(ceiling[1]).max(ceiling[2]), blown);
    for c in 0..3 {
        sum += (1.0 - w[c]) * v[c].max(0.0);
        weight += 1.0 - w[c];
    }
    let level = sum / weight;
    let support: [f32; 3] =
        std::array::from_fn(|c| v[c].max(0.0) + w[c] * (level - v[c].max(0.0)).max(0.0));
    std::array::from_fn(|c| {
        let mean = 0.5 * (support[(c + 1) % 3] + support[(c + 2) % 3]);
        v[c] + w[c] * (mean - v[c]).max(0.0)
    })
}

/// The sensor-stage gain of the site of colour `channel` nearest `(x, y)`, within one site.
fn site_lift(
    correction: &DngCorrection,
    raw: &RawSource,
    x: usize,
    y: usize,
    channel: usize,
) -> Result<f32, RawError> {
    const NEAREST: [(isize, isize); 9] = [
        (0, 0),
        (-1, 0),
        (1, 0),
        (0, -1),
        (0, 1),
        (-1, -1),
        (1, -1),
        (-1, 1),
        (1, 1),
    ];
    let metadata = &raw.metadata;
    let (cfa_width, cfa_height) = (
        usize::from(metadata.cfa_width),
        usize::from(metadata.cfa_height),
    );
    for (dx, dy) in NEAREST {
        let (Some(x), Some(y)) = (x.checked_add_signed(dx), y.checked_add_signed(dy)) else {
            continue;
        };
        if usize::from(metadata.cfa[(y % cfa_height) * cfa_width + x % cfa_width]) != channel {
            continue;
        }
        if let Some(lift) = correction.sensor_lift(x, y)? {
            return Ok(lift as f32);
        }
    }
    Ok(1.0)
}

/// Divide three contiguous developed planes, whole rows of `width` values, by `scale` in place
/// and rebuild their clipped highlights, in [`JOB_ROWS`]-row jobs on the development executor
/// with `lanes` at once. The first cancellation stops the queue.
pub(crate) fn finish_planes(
    planes: &mut [f32],
    width: usize,
    scale: f32,
    rebuild: &Rebuild<'_>,
    lanes: usize,
    cancel: &AtomicBool,
) -> Result<(), RawError> {
    let width = width.max(1);
    let rows = width * JOB_ROWS;
    let (red, rest) = planes.split_at_mut(planes.len() / 3);
    let (green, blue) = rest.split_at_mut(red.len());
    let jobs = red
        .chunks_mut(rows)
        .zip(green.chunks_mut(rows))
        .zip(blue.chunks_mut(rows))
        .enumerate();
    native_tiles::refill_each(lanes, jobs, |(job, ((red, green), blue))| {
        let rows = red
            .chunks_mut(width)
            .zip(green.chunks_mut(width))
            .zip(blue.chunks_mut(width));
        for (index, ((red, green), blue)) in rows.enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(RawError::Cancelled);
            }
            rebuild.row(job * JOB_ROWS + index, scale, [red, green, blue])?;
        }
        Ok(())
    })?;
    if cancel.load(Ordering::Relaxed) {
        return Err(RawError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAINS: [f32; 3] = [2.0, 1.0, 1.5];

    fn rebuild() -> Rebuild<'static> {
        Rebuild::uniform(GAINS)
    }

    /// What the sensor records of `scene`, rebuilt.
    fn recorded(scene: [f32; 3]) -> [f32; 3] {
        let clipped = std::array::from_fn(|c| scene[c].min(GAINS[c]));
        rebuilt(clipped, GAINS)
    }

    /// A neutral stays neutral at every brightness: exact while a channel still measures it, and
    /// at the largest ceiling once none does.
    #[test]
    fn a_neutral_stays_neutral_through_every_ceiling() {
        for step in 1..400 {
            let level = step as f32 * 0.01;
            for value in recorded([level; 3]) {
                assert!(
                    (value - level.min(2.0)).abs() < 0.02 * level.min(2.0),
                    "{level}: {value}"
                );
            }
        }
    }

    /// Values below the start of clipping keep their bits, and no value is ever lowered.
    #[test]
    fn unclipped_values_are_untouched_and_none_is_lowered() {
        let unclipped = [1.9, 0.2, -0.01];
        assert_eq!(recorded(unclipped), unclipped);
        for r in 0..24 {
            for g in 0..24 {
                for b in 0..24 {
                    let scene = [r, g, b].map(|v| v as f32 * 0.1);
                    let out = recorded(scene);
                    for c in 0..3 {
                        assert!(out[c] >= scene[c].min(GAINS[c]), "{scene:?}: {out:?}");
                        assert!(out[c] <= 2.0 + 1e-5, "{scene:?}: {out:?}");
                    }
                }
            }
        }
    }

    /// A clipped colour keeps its own order: a warm lamp past red's and green's ceilings stays
    /// red over green over blue, and a saturated red is not pulled towards grey.
    #[test]
    fn a_clipped_colour_keeps_its_hue_order() {
        let [r, g, b] = recorded([4.0, 2.4, 0.8]);
        assert!(r > g && g > 1.0 && g > b && b == 0.8, "{r} {g} {b}");
        assert_eq!(recorded([3.0, 0.1, 0.05]), [2.0, 0.1, 0.05]);
    }

    /// The planes are divided and rebuilt the same at any lane count, and cancellation stops it.
    #[test]
    fn planes_are_scaled_and_rebuilt_in_jobs() {
        let (width, height) = (40, 70);
        let n = width * height;
        let make = || -> Vec<f32> {
            (0..3 * n)
                .map(|i| {
                    let ramp = (i % n) as f32 / n as f32 * 3.0;
                    ramp.min(GAINS[i / n]) * 10.0
                })
                .collect()
        };
        let never = AtomicBool::new(false);
        let (mut one, mut four) = (make(), make());
        finish_planes(&mut one, width, 10.0, &rebuild(), 1, &never).unwrap();
        finish_planes(&mut four, width, 10.0, &rebuild(), 4, &never).unwrap();
        assert_eq!(one, four);
        assert!((one[n / 6] - 0.5).abs() < 1e-3);
        for plane in 0..3 {
            assert!((one[plane * n + n - 1] - 2.0).abs() < 1e-5);
        }
        assert_eq!(
            finish_planes(&mut one, width, 10.0, &rebuild(), 4, &AtomicBool::new(true)),
            Err(RawError::Cancelled)
        );
    }
}
