//! The colour space an export writes (`docs/design/export-settings.md`, "Colour space"): sRGB, or
//! Display P3, which holds the saturated colours of a RAW photograph that sRGB cuts off.
//!
//! The editor works in unbounded linear sRGB, so a colour outside sRGB is a value below zero or
//! above one until the terminal clamp. A Display P3 export evaluates one more colour unit after
//! the whole stack ([`output_unit`]), linear sRGB to linear Display P3. The two spaces share their
//! white and their tone curve, so the clamp, the resampling and the encoding after it are the ones
//! every export has, and only the embedded profile ([`ColourSpace::profile`]) differs.
use crate::{
    modules::PointwiseColor,
    render::gpu::{GpuDescription, GpuProgram, GpuProgramKind},
};
use std::sync::{Arc, OnceLock};

/// A colour space an export writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColourSpace {
    #[default]
    Srgb,
    DisplayP3,
}

impl ColourSpace {
    pub const ALL: [Self; 2] = [Self::Srgb, Self::DisplayP3];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::DisplayP3 => "display-p3",
        }
    }

    /// The name a person reads.
    pub fn label(self) -> &'static str {
        match self {
            Self::Srgb => "sRGB",
            Self::DisplayP3 => "Display P3",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|space| space.as_str() == value)
    }

    /// EXIF's ColorSpace: 1 for sRGB, and Uncalibrated for anything else, which its profile names.
    pub(crate) fn exif(self) -> u16 {
        match self {
            Self::Srgb => 1,
            Self::DisplayP3 => 0xffff,
        }
    }

    /// The embedded ICC profile, each built once from `moxcms`'s own definition and dated
    /// [`PROFILE_DATE`], so the same pixels always export as the same bytes. The header carries no
    /// profile ID, so nothing else covers the date.
    pub(crate) fn profile(self) -> &'static [u8] {
        static SRGB: OnceLock<Vec<u8>> = OnceLock::new();
        static P3: OnceLock<Vec<u8>> = OnceLock::new();
        let (cell, build): (_, fn() -> moxcms::ColorProfile) = match self {
            Self::Srgb => (&SRGB, moxcms::ColorProfile::new_srgb),
            Self::DisplayP3 => (&P3, display_p3),
        };
        cell.get_or_init(|| {
            let mut profile = build()
                .encode()
                .expect("a built-in colour profile always encodes");
            for (field, value) in profile[24..36].chunks_exact_mut(2).zip(PROFILE_DATE) {
                field.copy_from_slice(&value.to_be_bytes());
            }
            profile
        })
    }
}

/// `moxcms`'s Display P3 without its CICP tag, which names DCI-P3's primaries (11) rather than
/// Display P3's (12): a reader that trusts the tag over the matrix would shift every colour.
fn display_p3() -> moxcms::ColorProfile {
    let mut profile = moxcms::ColorProfile::new_display_p3();
    profile.cicp = None;
    profile
}

/// The embedded profile header's creation date and time (ICC.1 header bytes 24 to 35: year, month,
/// day, hours, minutes and seconds, each a big-endian `u16`). `moxcms` stamps the moment it encodes,
/// so without a fixed date the same picture exported by two launches differs in those bytes.
pub(super) const PROFILE_DATE: [u16; 6] = [2000, 1, 1, 0, 0, 0];

/// Linear sRGB to linear Display P3, by rows, both with a D65 white: from the two spaces'
/// chromaticities, as `luxforge_reference::colour::srgb_to_display_p3` derives it.
const TO_DISPLAY_P3: [[f64; 3]; 3] = [
    [0.822_461_968_7, 0.177_538_031_3, 0.0],
    [0.033_194_198_9, 0.966_805_801_1, 0.0],
    [0.017_082_630_7, 0.072_397_440_7, 0.910_519_928_6],
];

/// The unit's GPU program (`colour.wgsl`).
pub(crate) static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_output_space",
    source: include_str!("colour.wgsl"),
    kind: GpuProgramKind::Colour,
    words: 9,
    enabled: true,
};

/// The unit that ends a stack exported in `space`, or `None` for sRGB, which needs none.
pub(crate) fn output_unit(space: ColourSpace) -> Option<Arc<dyn PointwiseColor>> {
    match space {
        ColourSpace::Srgb => None,
        ColourSpace::DisplayP3 => Some(Arc::new(OutputSpace {
            matrix: TO_DISPLAY_P3.map(|row| row.map(|value| value as f32)),
        })),
    }
}

#[derive(Debug)]
struct OutputSpace {
    matrix: [[f32; 3]; 3],
}

impl PointwiseColor for OutputSpace {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new("output-space", []).with_words(
            self.matrix
                .iter()
                .flatten()
                .map(|value| u64::from(value.to_bits())),
        )
    }

    fn apply_row(&self, _y: u32, _x0: u32, rgb: &mut [[f32; 3]]) {
        for pixel in rgb.iter_mut() {
            let [r, g, b] = *pixel;
            *pixel = self.matrix.map(|row| row[0] * r + row[1] * g + row[2] * b);
        }
    }

    fn is_finite(&self) -> bool {
        self.matrix.iter().flatten().all(|value| value.is_finite())
    }

    fn describe(&self) -> String {
        "output-space(display-p3)".into()
    }

    fn gpu(&self) -> Option<GpuDescription> {
        let words: Vec<u32> = self
            .matrix
            .iter()
            .flatten()
            .map(|value| value.to_bits())
            .collect();
        Some(GpuDescription::new(&PROGRAM, words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The unit is the matrix the two spaces' chromaticities give, and keeps white and greys.
    #[test]
    fn the_unit_matches_the_reference_and_keeps_greys() {
        let unit = output_unit(ColourSpace::DisplayP3).unwrap();
        let reference = luxforge_reference::colour::srgb_to_display_p3();
        for pixel in [
            [1.0, 1.0, 1.0],
            [0.18, 0.18, 0.18],
            [1.2, -0.1, 0.05],
            [0.0, 1.0, -0.2],
            [0.3, 0.02, 0.9],
        ] {
            let mut row = [pixel];
            unit.apply_row(0, 0, &mut row);
            for (channel, line) in row[0].iter().zip(reference) {
                let expected: f64 = line.iter().zip(pixel).map(|(a, b)| a * f64::from(b)).sum();
                assert!((f64::from(*channel) - expected).abs() < 1e-6, "{pixel:?}");
            }
        }
        assert!(output_unit(ColourSpace::Srgb).is_none());
    }

    /// The embedded profile is Display P3's: its reader's own matrix back to sRGB undoes the unit.
    #[test]
    fn the_embedded_profile_undoes_the_unit() {
        let read =
            crate::profile::RgbProfile::of(Some(ColourSpace::DisplayP3.profile()), 3).unwrap();
        for (row, line) in read.to_srgb.iter().enumerate() {
            let product = [0, 1, 2].map(|column| -> f64 {
                std::iter::zip(line, TO_DISPLAY_P3)
                    .map(|(back, there)| back * there[column])
                    .sum()
            });
            for (column, value) in product.into_iter().enumerate() {
                let identity = f64::from(u8::from(row == column));
                assert!((value - identity).abs() < 1e-3, "{row} {column} {value}");
            }
        }
        for code in [0, 10, 128, 255] {
            let srgb = crate::colour::srgb::decode_table()[code];
            assert!((read.linear[0][code] - srgb).abs() < 1e-4);
        }
    }
}
