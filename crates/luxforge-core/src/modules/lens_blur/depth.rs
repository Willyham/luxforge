//! The depth map a photo's lens blur reads (`docs/design/lens-blur.md`, "Module and storage").
use crate::{Error, artifacts::PreparedArtifact};
use std::sync::Arc;

pub(super) const DEPTH_KIND: &str = "depth-map";
/// The longest side a map has.
pub(super) const MAX_SIDE: u32 = 1036;
/// The most the values either side of the subject are stretched to fill the range.
const MAX_STRETCH: f32 = 1.25;

/// Nearness per cell, row-major: 0 the farthest, 65535 the nearest, 32768 the subject found.
#[derive(Debug)]
pub(super) struct DepthMap {
    pub width: u32,
    pub height: u32,
    /// Two cells a word, the earlier in the low half: the GPU's block.
    pub words: Arc<[u32]>,
}

impl DepthMap {
    /// The map a prepared artifact holds, read once and kept with it.
    pub fn of(artifact: &PreparedArtifact) -> Result<Arc<Self>, Error> {
        let read = artifact.derived(|artifact| Self::read(artifact).map(Arc::new));
        (*read).clone().ok_or_else(|| {
            Error::validation(format!("artifact {} is not a depth map", artifact.id))
        })
    }

    /// The artifact's bytes: the cells, little-endian.
    fn read(artifact: &PreparedArtifact) -> Option<Self> {
        let (width, height) = (artifact.width?, artifact.height?);
        let bytes = &artifact.bytes;
        let sides = 1..=MAX_SIDE;
        if artifact.kind != DEPTH_KIND
            || !sides.contains(&width)
            || !sides.contains(&height)
            || bytes.len() as u64 != u64::from(width) * u64::from(height) * 2
        {
            return None;
        }
        let words = bytes
            .chunks(4)
            .map(|cells| {
                let mut word = [0; 4];
                word[..cells.len()].copy_from_slice(cells);
                u32::from_le_bytes(word)
            })
            .collect();
        Some(Self {
            width,
            height,
            words,
        })
    }

    fn cell(&self, x: u32, y: u32) -> f32 {
        let at = y * self.width + x;
        let word = self.words[(at / 2) as usize];
        ((word >> (16 * (at % 2))) & 0xffff) as f32 / 65535.0
    }

    /// The nearness at `(u, v)`, the photo's own width and height being 1, bilinearly.
    pub fn at(&self, u: f32, v: f32) -> f32 {
        let axis = |t: f32, size: u32| {
            let last = (size - 1) as f32;
            let at = (t * size as f32 - 0.5).clamp(0.0, last);
            let low = at.floor();
            (low as u32, (low as u32 + 1).min(size - 1), at - low)
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (axis(u, self.width), axis(v, self.height));
        let top = self.cell(x0, y0) * (1.0 - fx) + self.cell(x1, y0) * fx;
        let bottom = self.cell(x0, y1) * (1.0 - fx) + self.cell(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    }
}

/// The cells of a model's inverse depth, `values` over `width`: the subject, taken as the median of
/// the middle third of the frame, at one half, and what is nearer and farther stretched towards the
/// ends. A flat estimate is refused.
pub(super) fn cells(values: &[f32], width: usize) -> Result<Vec<u8>, Error> {
    let height = values.len() / width;
    let (least, most) = values
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), &v| {
            (a.min(v), b.max(v))
        });
    if !(most - least).is_finite() || most - least < 1e-6 {
        return Err(Error::validation(
            "no depth was found in this photo, so there is nothing to blur by distance",
        ));
    }
    let of = |v: f32| (v - least) / (most - least);
    let middle = |n: usize| n / 3..(n - n / 3).max(n / 3 + 1);
    let mut centre: Vec<f32> = middle(height)
        .flat_map(|y| middle(width).map(move |x| values[y * width + x]))
        .map(of)
        .collect();
    let half = centre.len() / 2;
    let subject = *centre.select_nth_unstable_by(half, f32::total_cmp).1;
    let far = (0.5 / subject.max(1e-3)).min(MAX_STRETCH);
    let near = (0.5 / (1.0 - subject).max(1e-3)).min(MAX_STRETCH);
    Ok(values
        .iter()
        .flat_map(|&v| {
            let from = of(v) - subject;
            let at = 0.5 + from * if from < 0.0 { far } else { near };
            ((at.clamp(0.0, 1.0) * 65535.0).round() as u16).to_le_bytes()
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_subject_is_at_one_half_and_order_is_kept() {
        // A 6 x 3 frame: far on the left, the subject in the middle, near on the right.
        let row = [0.0, 1.0, 6.0, 6.0, 8.0, 10.0];
        let values: Vec<f32> = row.iter().copied().cycle().take(18).collect();
        let cells = cells(&values, 6).unwrap();
        let at = |x: usize| u16::from_le_bytes([cells[2 * x], cells[2 * x + 1]]);
        assert_eq!((at(0), at(2), at(5)), (0, 32768, 65535));
        assert!(at(0) < at(1) && at(1) < at(2) && at(3) < at(4) && at(4) < at(5));
        assert!(super::cells(&[2.0; 9], 3).is_err(), "a flat estimate");
    }
}
