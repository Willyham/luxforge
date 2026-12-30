//! Copy a mapped tile straight to its columns of an export or preview band.
//! Padding belongs to the device copy alone. Keep the caller's existing band
//! as the only CPU allocation, including when the last tile is narrow.
use super::{ReadAs, TileEnd};

/// A stream's entire band of interleaved RGBA codes, without row padding.
pub enum CodeBand<'a> {
    Eight(&'a mut [u8]),
    Sixteen(&'a mut [u16]),
}

impl CodeBand<'_> {
    /// Reject a wrong shape or depth before writing even the first row.
    pub(super) fn place(self, width: u32, x0: u32, columns: u32, tile: Mapped<'_>) -> bool {
        let (target, bytes): (&mut [u8], usize) = match (self, tile.end) {
            (Self::Eight(band), ReadAs::End(TileEnd::Codes)) => (band, 4),
            (Self::Sixteen(band), ReadAs::Codes16) => (bytemuck::cast_slice_mut(band), 8),
            _ => return false,
        };
        let Some(stride) = (width as usize).checked_mul(bytes) else {
            return false;
        };
        let height = tile.size.1 as usize;
        if columns == 0
            || height == 0
            || columns != tile.size.0
            || x0 > width
            || columns > width - x0
            || stride.checked_mul(height) != Some(target.len())
            || tile.padded < columns as usize * bytes
            || tile
                .padded
                .checked_mul(height)
                .is_none_or(|n| n > tile.bytes.len())
        {
            return false;
        }
        let start = x0 as usize * bytes;
        for (destination, source) in target.chunks_exact_mut(stride).zip(tile.rows()) {
            let out = &mut destination[start..][..source.len()];
            out.copy_from_slice(source);
            // The GPU packs 16-bit codes least significant byte first.
            if cfg!(target_endian = "big") && bytes == 8 {
                for pair in out.chunks_exact_mut(2) {
                    pair.swap(0, 1);
                }
            }
        }
        true
    }
}

/// The device's read-only mapping, which cannot outlive a finish call.
#[derive(Clone, Copy)]
pub(super) struct Mapped<'a> {
    pub bytes: &'a [u8],
    pub size: (u32, u32),
    pub padded: usize,
    pub end: ReadAs,
}

impl<'a> Mapped<'a> {
    pub(super) fn rows(self) -> impl Iterator<Item = &'a [u8]> {
        let row = self.size.0 as usize * self.end.texel_bytes() as usize;
        self.bytes
            .chunks_exact(self.padded)
            .take(self.size.1 as usize)
            .map(move |line| &line[..row])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_codes_land_only_in_the_named_columns_without_padding() {
        let bytes: Vec<u8> = (0..64).collect();
        let mut band = [255; 4 * 5 * 2];
        let tile = Mapped {
            bytes: &bytes,
            size: (2, 2),
            padded: 32,
            end: ReadAs::End(TileEnd::Codes),
        };
        assert!(CodeBand::Eight(&mut band).place(5, 3, 2, tile));
        assert_eq!(&band[..12], &[255; 12]);
        assert_eq!(&band[12..20], &bytes[..8]);
        assert_eq!(&band[20..32], &[255; 12]);
        assert_eq!(&band[32..], &bytes[32..40]);
        let mut wide = [u16::MAX; 4 * 5 * 2];
        let tile = Mapped {
            end: ReadAs::Codes16,
            ..tile
        };
        assert!(CodeBand::Sixteen(&mut wide).place(5, 1, 2, tile));
        for (y, row) in wide.chunks_exact(20).enumerate() {
            for (index, &code) in row.iter().enumerate() {
                let expected = if (4..12).contains(&index) {
                    let offset = y * 32 + (index - 4) * 2;
                    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
                } else {
                    u16::MAX
                };
                assert_eq!(code, expected);
            }
        }
    }

    #[test]
    fn an_invalid_tile_or_band_writes_nothing() {
        let bytes = [0; 32];
        let mut band = [255; 32];
        let tile = Mapped {
            bytes: &bytes,
            size: (2, 2),
            padded: 16,
            end: ReadAs::End(TileEnd::Codes),
        };
        for (width, x, columns) in [
            (4, 3, 2),
            (4, u32::MAX, 2),
            (4, 0, 3),
            (0, 0, 2),
            (3, 0, 2),
            (6, 0, 2),
        ] {
            assert!(!CodeBand::Eight(&mut band).place(width, x, columns, tile));
        }
        for invalid in [
            Mapped {
                end: ReadAs::Codes16,
                ..tile
            },
            Mapped {
                end: ReadAs::End(TileEnd::Linear),
                ..tile
            },
            Mapped { padded: 7, ..tile },
            Mapped {
                bytes: &bytes[..25],
                ..tile
            },
        ] {
            assert!(!CodeBand::Eight(&mut band).place(4, 1, 2, invalid));
        }
        assert_eq!(band, [255; 32]);
    }
}
