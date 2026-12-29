//! Developing a mosaic through a cleaned frame: the camera planes a noise-reduction model made of
//! the same mosaic, in place of the demosaic's (`docs/design/ai-denoise.md`).
//!
//! A cleaned frame is camera RGB before white balance, over the whole sensor, with sensor white at
//! one. White balance multiplies it afterwards, so one frame serves every white balance. The
//! highlight rebuild, the DNG corrections and the camera matrix follow exactly as they do after the
//! demosaic.

use crate::{PlanarRgb, RawError, RawLayout, RawSource, develop, highlights, native_tiles};
use std::sync::atomic::{AtomicBool, Ordering};

/// Rows in one job, as the normalization's.
const JOB_ROWS: usize = 16;

/// Which filter array a mosaic has, for a model that takes one kind or the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MosaicKind {
    /// A 2 × 2 array with this offset, in sites, from the sensor's origin to its first red site.
    Bayer {
        red: (usize, usize),
    },
    XTrans,
}

impl RawSource {
    /// The filter array of a mosaic a cleaned frame can stand in for; `None` for a monochrome or
    /// already demosaiced original and for any other array.
    pub fn mosaic_kind(&self) -> Option<MosaicKind> {
        let metadata = &self.metadata;
        if metadata.layout != RawLayout::Mosaic {
            return None;
        }
        match (metadata.cfa_width, metadata.cfa_height, &metadata.cfa[..]) {
            (2, 2, cfa) => {
                let red = cfa.iter().position(|&channel| channel == 0)?;
                (cfa[3 - red] == 2).then_some(MosaicKind::Bayer {
                    red: (red % 2, red / 2),
                })
            }
            (6, 6, _) => Some(MosaicKind::XTrans),
            _ => None,
        }
    }

    /// The colour, 0 to 2, of the sensor site at `(x, y)` of a mosaic.
    pub fn site_colour(&self, x: usize, y: usize) -> usize {
        let (width, height) = (
            usize::from(self.metadata.cfa_width),
            usize::from(self.metadata.cfa_height),
        );
        usize::from(self.metadata.cfa[(y % height) * width + x % width])
    }

    /// The mosaic as a model reads it: black subtracted, sensor white at one, no white balance and
    /// nothing clamped, with a DNG's sensor-stage corrections applied.
    pub fn normalized_mosaic(&self, cancel: &AtomicBool) -> Result<Vec<f32>, RawError> {
        if self.mosaic_kind().is_none() {
            return Err(RawError::UnsupportedCfa);
        }
        let mut mosaic = develop::float_mosaic(self, [1.0; 3], cancel)?;
        let lanes = develop::development_lanes(mosaic.len(), 0, true);
        native_tiles::refill_each(lanes, mosaic.chunks_mut(1 << 16), |values| {
            for value in values {
                *value /= crate::normalize::SENSOR_SCALE;
            }
            Ok::<(), RawError>(())
        })?;
        Ok(mosaic)
    }

    /// The demosaiced camera planes at `gains`, with sensor white at the gain and no highlight
    /// rebuilt: what a cleaned frame stands in for.
    pub fn demosaiced(&self, gains: [f32; 3], cancel: &AtomicBool) -> Result<PlanarRgb, RawError> {
        if self.mosaic_kind().is_none() {
            return Err(RawError::UnsupportedCfa);
        }
        let mut image = develop::demosaic_with(self, gains, cancel, Default::default())?;
        let lanes = develop::development_lanes(image.plane_len(), 0, true);
        native_tiles::refill_each(lanes, image.data.chunks_mut(1 << 16), |values| {
            for value in values {
                *value /= crate::normalize::SENSOR_SCALE;
            }
            Ok::<(), RawError>(())
        })?;
        Ok(image)
    }

    /// Develop this mosaic at `gains` as [`Self::develop`] does, with `amount`, over 0 to 1, of the
    /// `cleaned` camera planes in place of the demosaic's.
    pub fn develop_cleaned(
        &self,
        gains: [f32; 3],
        cleaned: PlanarRgb,
        amount: f32,
        cancel: &AtomicBool,
    ) -> Result<PlanarRgb, RawError> {
        let metadata = &self.metadata;
        let mut image = cleaned;
        if self.mosaic_kind().is_none() {
            return Err(RawError::UnsupportedCfa);
        }
        if (image.width, image.height) != (metadata.sensor_width, metadata.sensor_height)
            || image.data.len() != image.plane_len() * 3
        {
            return Err(RawError::InvalidInput("cleaned frame size"));
        }
        if !(amount > 0.0 && amount <= 1.0) {
            return Err(RawError::InvalidInput("cleaned frame amount"));
        }
        develop::check_gains(gains)?;
        let demosaiced = if amount < 1.0 {
            Some(self.demosaiced(gains, cancel)?)
        } else {
            None
        };
        let n = image.plane_len();
        let width = image.width as usize;
        let lanes = develop::development_lanes(n, 0, true);
        for (channel, gain) in gains.into_iter().enumerate() {
            let rows = image.data[channel * n..(channel + 1) * n].chunks_mut(width * JOB_ROWS);
            native_tiles::refill_each(lanes, rows.enumerate(), |(job, rows)| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(RawError::Cancelled);
                }
                match &demosaiced {
                    None => rows.iter_mut().for_each(|value| *value *= gain),
                    Some(demosaiced) => {
                        let start = channel * n + job * JOB_ROWS * width;
                        for (value, original) in rows.iter_mut().zip(&demosaiced.data[start..]) {
                            *value = original + (*value * gain - original) * amount;
                        }
                    }
                }
                Ok(())
            })?;
        }
        drop(demosaiced);
        highlights::finish_planes(
            &mut image.data,
            width,
            1.0,
            &highlights::Rebuild::of(self, gains),
            lanes,
            cancel,
        )?;
        if let Some(correction) = &self.dng_correction {
            correction.apply(&mut image, cancel)?;
        }
        Ok(image)
    }
}
