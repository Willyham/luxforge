//! An unaltered JPEG grid has at most 256 distinct channel levels, even after the
//! GPU rounds them to half. Evaluate a candidate's channel-wise first unit once on
//! the levels actually present in the sample. No knowledge of the renderer or the
//! unit's formula is required.
use super::{Cancel, Error, SampleGrid, encode};
use crate::PointwiseColor;

const MAX: usize = 256;
const SLOTS: usize = 2048;

/// The top seven mantissa bits and four exponent bits distinguish the sRGB levels.
/// This is only an index. A different bit pattern at the same index abandons the
/// optimisation for the entire grid.
fn slot(value: f32) -> usize {
    (value.to_bits() >> 16) as usize & (SLOTS - 1)
}

/// The index, input levels and one candidate's transformed levels.
pub(super) const BYTES: usize =
    SLOTS * size_of::<u16>() + 2 * MAX * size_of::<[f32; 3]>() + MAX * size_of::<[f64; 3]>();

pub(super) struct Levels {
    indices: [u16; SLOTS],
    levels: Vec<[f32; 3]>,
}

impl Levels {
    pub(super) fn of(sample: &SampleGrid, cancel: &Cancel) -> Result<Option<Self>, Error> {
        let mut indices = [u16::MAX; SLOTS];
        let mut levels = Vec::<[f32; 3]>::with_capacity(MAX);
        for chunk in sample.rgb.chunks(super::CHUNK) {
            cancel.check()?;
            for &value in chunk.as_flattened() {
                let index = &mut indices[slot(value)];
                if *index == u16::MAX {
                    if !value.is_finite() || levels.len() == MAX {
                        return Ok(None);
                    }
                    *index = levels.len() as u16;
                    levels.push([value; 3]);
                } else if levels[*index as usize][0].to_bits() != value.to_bits() {
                    return Ok(None);
                }
            }
        }
        Ok(Some(Self { indices, levels }))
    }

    pub(super) fn apply(&self, first: &dyn PointwiseColor) -> Option<Mapped<'_>> {
        if !first.channelwise() {
            return None;
        }
        let mut levels = self.levels.clone();
        first.apply_row(0, 0, &mut levels);
        Some(Mapped {
            indices: &self.indices,
            levels,
        })
    }

    /// Without further units, each transformed level also contributes a fixed
    /// amount to encoded luminance. Keep the same multiplications and order of
    /// addition as a full evaluation, including the clamp before encoding.
    pub(super) fn encoded(&self, mapped: Option<&Mapped<'_>>) -> Weights<'_> {
        let levels = mapped.map_or(&self.levels, |table| &table.levels);
        Weights {
            indices: &self.indices,
            values: levels
                .iter()
                .map(|rgb| {
                    let [r, g, b] = rgb.map(|c| encode(f64::from(c.clamp(0., 1.))));
                    [0.2126 * r, 0.7152 * g, 0.0722 * b]
                })
                .collect(),
        }
    }
}

pub(super) struct Mapped<'a> {
    indices: &'a [u16; SLOTS],
    levels: Vec<[f32; 3]>,
}

impl Mapped<'_> {
    /// Only called for points of the exact sample the table was made from.
    #[inline]
    pub(super) fn pixel(&self, rgb: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|c| self.levels[self.indices[slot(rgb[c])] as usize][c])
    }
}

pub(super) struct Weights<'a> {
    indices: &'a [u16; SLOTS],
    values: Vec<[f64; 3]>,
}

impl Weights<'_> {
    #[inline]
    pub(super) fn luminance(&self, [r, g, b]: [f32; 3]) -> f64 {
        let contribution =
            |value, channel: usize| self.values[self.indices[slot(value)] as usize][channel];
        contribution(r, 0) + contribution(g, 1) + contribution(b, 2)
    }
}
