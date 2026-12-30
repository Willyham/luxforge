//! Place decoded RGBA rows in their EXIF orientation. A whole picture, a tier and
//! a decoder's strip use the same four-byte pixel moves, with no colour conversion.
use super::{UPRIGHT_STRIP_ROWS, upright_position};
use crate::render::parallel::{self, RenderPass};
use rayon::prelude::*;

/// Orientations which leave the two axes in place need only the decoder's frame.
pub(super) fn flip(frame: &mut [u8], width: usize, orientation: u8) {
    let pixels = frame.as_chunks_mut::<4>().0;
    match orientation {
        2 => pixels.chunks_exact_mut(width).for_each(|row| row.reverse()),
        3 => pixels.reverse(),
        4 => {
            let half = pixels.len() / width / 2;
            let (top, bottom) = pixels.split_at_mut(half * width);
            for (a, b) in top
                .chunks_exact_mut(width)
                .zip(bottom.rchunks_exact_mut(width))
            {
                a.swap_with_slice(b);
            }
        }
        _ => {}
    }
}

/// Turn a whole stored picture, or copy a borrowed preview tier. A quarter
/// turn assigns disjoint bands of upright rows to the pool, like the renderer's
/// exact transform. Each band reads a short run from every stored row.
pub(crate) fn turned(input: &[u8], width: usize, height: usize, orientation: u8) -> Vec<u8> {
    let mut out = vec![0; input.len()];
    if orientation >= 5 && parallel::pooled(RenderPass::Transform, (input.len() / 4) as u64) {
        const ROWS: usize = 32;
        out.par_chunks_mut(ROWS * height * 4)
            .enumerate()
            .for_each(|(i, band)| {
                transpose(input, (width, height), orientation, 0, i * ROWS, band);
            });
    } else {
        place_rows(input, (width, height), orientation, 0, &mut out);
    }
    out
}

/// Place consecutive stored rows from `first` into the whole output. A JPEG
/// decoder can release its strip immediately, even when the last one is short.
pub(crate) fn place_rows(
    input: &[u8],
    size: (usize, usize),
    orientation: u8,
    first: usize,
    out: &mut [u8],
) {
    if orientation >= 5 {
        transpose(input, size, orientation, first, 0, out);
        return;
    }
    let (width, height) = size;
    let output = out.as_chunks_mut::<4>().0;
    for (i, row) in input.as_chunks::<4>().0.chunks_exact(width).enumerate() {
        let (x, y) = upright_position(orientation, width, height, 0, first + i);
        let target = &mut output[y * width..][..width];
        if x == 0 {
            target.copy_from_slice(row);
        } else {
            for (dst, src) in target.iter_mut().rev().zip(row) {
                *dst = *src;
            }
        }
    }
}

/// Copy the intersection of a strip of stored rows and a band of upright rows.
/// One column of a strip goes to one contiguous run of an upright row. Work
/// on at most 16 stored rows together so adjacent columns reuse cache lines.
fn transpose(
    input: &[u8],
    (width, height): (usize, usize),
    orientation: u8,
    first: usize,
    band_start: usize,
    out: &mut [u8],
) {
    let output = out.as_chunks_mut::<4>().0;
    let reverse = matches!(orientation, 6 | 7);
    for (i, strip) in input
        .as_chunks::<4>()
        .0
        .chunks(UPRIGHT_STRIP_ROWS * width)
        .enumerate()
    {
        let rows = strip.len() / width;
        let y = first + i * UPRIGHT_STRIP_ROWS;
        let start = if reverse { height - y - rows } else { y };
        for (row, target) in output.chunks_exact_mut(height).enumerate() {
            let column = band_start + row;
            let x = if orientation >= 7 {
                width - 1 - column
            } else {
                column
            };
            let dest = &mut target[start..][..rows];
            // The common full strip has a fixed trip count on both axes.
            if rows == UPRIGHT_STRIP_ROWS {
                for j in 0..UPRIGHT_STRIP_ROWS {
                    dest[if reverse {
                        UPRIGHT_STRIP_ROWS - 1 - j
                    } else {
                        j
                    }] = strip[j * width + x];
                }
            } else {
                for j in 0..rows {
                    dest[if reverse { rows - 1 - j } else { j }] = strip[j * width + x];
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_orientation_matches_pixel_positions_for_bands_and_partial_strips() {
        for (width, height) in [(1, 1), (1, 35), (33, 1), (16, 16), (79, 51), (64, 32)] {
            let stored: Vec<u8> = (0..(width * height) as u32)
                .flat_map(u32::to_le_bytes)
                .collect();
            for orientation in 1..=8 {
                let stride = if orientation >= 5 { height } else { width };
                let mut want = vec![0; stored.len()];
                for (i, pixel) in stored.chunks_exact(4).enumerate() {
                    let (x, y) = upright_position(orientation, width, height, i % width, i / width);
                    want[(y * stride + x) * 4..][..4].copy_from_slice(pixel);
                }
                for pooled in [false, true] {
                    let old = parallel::force(Some(pooled));
                    let actual = turned(&stored, width, height, orientation);
                    parallel::force(old);
                    assert_eq!(actual, want, "orientation {orientation}, pooled {pooled}");
                }
                let mut placed = vec![0; stored.len()];
                for (i, rows) in stored.chunks(width * 4 * UPRIGHT_STRIP_ROWS).enumerate() {
                    place_rows(
                        rows,
                        (width, height),
                        orientation,
                        i * UPRIGHT_STRIP_ROWS,
                        &mut placed,
                    );
                }
                assert_eq!(placed, want, "orientation {orientation}, streamed");
                if orientation <= 4 {
                    let mut owned = stored.clone();
                    flip(&mut owned, width, orientation);
                    assert_eq!(owned, want, "orientation {orientation}, in place");
                }
            }
        }
    }
}
