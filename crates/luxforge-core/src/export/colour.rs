//! The colour space an export writes (`docs/design/export-settings.md`, "Colour space"): sRGB, or
//! Display P3 or Adobe RGB, which hold saturated colours of a RAW photograph that sRGB cuts off.
//!
//! The editor works in unbounded linear sRGB, so a colour outside sRGB is a value below zero or
//! above one until the terminal clamp. An export in another space evaluates one more colour unit
//! after the whole stack ([`output_unit`]), linear sRGB to that space's linear RGB. All three share
//! their white, so the clamp, the resampling and the encoding after it are the ones every export
//! has, and only the embedded profile ([`ColourSpace::profile`]) differs.
//!
//! Display P3 also has sRGB's tone curve. Adobe RGB's is a plain power, so its unit ends by moving
//! each channel to the value whose sRGB code is the Adobe RGB one: the encoding every export has
//! then writes Adobe RGB's codes. Those values stay within a few percent of linear light outside
//! deep shadow, which is what resampling between the two reads.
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
    AdobeRgb,
}

impl ColourSpace {
    pub const ALL: [Self; 3] = [Self::Srgb, Self::DisplayP3, Self::AdobeRgb];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Srgb => "srgb",
            Self::DisplayP3 => "display-p3",
            Self::AdobeRgb => "adobe-rgb",
        }
    }

    /// The name a person reads.
    pub fn label(self) -> &'static str {
        match self {
            Self::Srgb => "sRGB",
            Self::DisplayP3 => "Display P3",
            Self::AdobeRgb => "Adobe RGB",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|space| space.as_str() == value)
    }

    /// EXIF's ColorSpace: 1 for sRGB, and Uncalibrated for anything else, which its profile names.
    pub(crate) fn exif(self) -> u16 {
        match self {
            Self::Srgb => 1,
            Self::DisplayP3 | Self::AdobeRgb => 0xffff,
        }
    }

    /// The embedded ICC profile, each built once from `moxcms`'s own definition and dated
    /// [`PROFILE_DATE`], so the same pixels always export as the same bytes. The header carries no
    /// profile ID, so nothing else covers the date.
    pub(crate) fn profile(self) -> &'static [u8] {
        static SRGB: OnceLock<Vec<u8>> = OnceLock::new();
        static P3: OnceLock<Vec<u8>> = OnceLock::new();
        static ADOBE: OnceLock<Vec<u8>> = OnceLock::new();
        let (cell, build): (_, fn() -> moxcms::ColorProfile) = match self {
            Self::Srgb => (&SRGB, moxcms::ColorProfile::new_srgb),
            Self::DisplayP3 => (&P3, display_p3),
            Self::AdobeRgb => (&ADOBE, moxcms::ColorProfile::new_adobe_rgb),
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

/// Linear sRGB to linear Adobe RGB (1998), by rows, as `luxforge_reference::colour::srgb_to_adobe_rgb`
/// derives it.
const TO_ADOBE_RGB: [[f64; 3]; 3] = [
    [0.715_125_606_9, 0.284_874_393_1, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.041_161_948_5, 0.958_838_051_5],
];

/// The exponent Adobe RGB (1998) encodes linear light with, one over its specification's 2.19921875.
const ADOBE_RGB_ENCODE: f32 = 256.0 / 563.0;

/// The unit's GPU program (`colour.wgsl`).
pub(crate) static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_colour_space",
    source: include_str!("colour.wgsl"),
    kind: GpuProgramKind::Colour,
    words: 10,
    enabled: true,
};

/// The unit that ends a stack exported in `space`, or `None` for sRGB, which needs none.
pub(crate) fn output_unit(space: ColourSpace) -> Option<Arc<dyn PointwiseColor>> {
    let (matrix, power) = match space {
        ColourSpace::Srgb => return None,
        ColourSpace::DisplayP3 => (TO_DISPLAY_P3, 0.0),
        ColourSpace::AdobeRgb => (TO_ADOBE_RGB, ADOBE_RGB_ENCODE),
    };
    Some(Arc::new(OutputSpace {
        space,
        matrix: matrix.map(|row| row.map(|value| value as f32)),
        power,
    }))
}

#[derive(Debug)]
struct OutputSpace {
    space: ColourSpace,
    matrix: [[f32; 3]; 3],
    /// The exponent the space encodes with where it is not sRGB's curve, or 0.
    power: f32,
}

impl OutputSpace {
    /// The unit's ten parameters: the matrix by rows, then the power.
    fn words(&self) -> impl Iterator<Item = u32> {
        self.matrix
            .iter()
            .flatten()
            .chain([&self.power])
            .map(|value| value.to_bits())
    }

    /// The value whose sRGB code is `linear`'s code in a space that encodes with `power`, odd about
    /// zero so that a value the clamp will cut stays on its side of it.
    fn recoded(&self, linear: f32) -> f32 {
        crate::colour::srgb::decode_f32(linear.abs().powf(self.power)).copysign(linear)
    }
}

impl PointwiseColor for OutputSpace {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new("output-space", []).with_words(self.words().map(u64::from))
    }

    fn apply_row(&self, _y: u32, _x0: u32, rgb: &mut [[f32; 3]]) {
        for pixel in rgb.iter_mut() {
            let [r, g, b] = *pixel;
            *pixel = self.matrix.map(|row| row[0] * r + row[1] * g + row[2] * b);
            if self.power != 0.0 {
                *pixel = pixel.map(|value| self.recoded(value));
            }
        }
    }

    fn is_finite(&self) -> bool {
        self.matrix.iter().flatten().all(|value| value.is_finite())
    }

    fn describe(&self) -> String {
        format!("output-space({})", self.space.as_str())
    }

    fn gpu(&self) -> Option<GpuDescription> {
        Some(GpuDescription::new(&PROGRAM, self.words().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The linear RGB of `space`, and its code, that the reference gives a linear sRGB colour.
    fn reference(space: ColourSpace, pixel: [f64; 3]) -> [f64; 3] {
        use luxforge_reference::{colour, srgb};
        let (matrix, power) = match space {
            ColourSpace::Srgb => return pixel.map(srgb::encode_clamped),
            ColourSpace::DisplayP3 => (colour::srgb_to_display_p3(), None),
            ColourSpace::AdobeRgb => (colour::srgb_to_adobe_rgb(), Some(256.0 / 563.0)),
        };
        matrix.map(|row| {
            let linear: f64 = (0..3).map(|k| row[k] * pixel[k]).sum();
            match power {
                Some(power) => linear.clamp(0.0, 1.0).powf(power),
                None => srgb::encode_clamped(linear),
            }
        })
    }

    /// Every export encodes what the unit leaves with sRGB's curve: the code that writes is the one
    /// the space's own chromaticities and curve give, greys stay grey, and what lies outside the
    /// space stays outside it for the clamp.
    #[test]
    fn the_unit_leaves_what_encodes_to_the_spaces_own_codes() {
        for space in ColourSpace::ALL {
            let Some(unit) = output_unit(space) else {
                assert_eq!(space, ColourSpace::Srgb);
                continue;
            };
            for pixel in [
                [0.0, 0.0, 0.0],
                [1.0, 1.0, 1.0],
                [0.18, 0.18, 0.18],
                [0.0005, 0.0005, 0.0005],
                [1.2, -0.1, 0.05],
                [0.0, 1.0, -0.2],
                [0.3, 0.02, 0.9],
            ] {
                let mut row = [pixel];
                unit.apply_row(0, 0, &mut row);
                let expected = reference(space, pixel.map(f64::from));
                for (left, code) in row[0].iter().zip(expected) {
                    let written = luxforge_reference::srgb::encode_clamped(f64::from(*left));
                    assert!(
                        (written - code).abs() < 1e-5,
                        "{space:?} {pixel:?} {written} {code}"
                    );
                }
            }
        }
    }

    /// Each space's embedded profile reads its codes back as the colour they were written from.
    #[test]
    fn each_embedded_profile_reads_its_own_codes_back() {
        for space in [ColourSpace::DisplayP3, ColourSpace::AdobeRgb] {
            let read = crate::profile::RgbProfile::of(Some(space.profile()), 3).unwrap();
            for pixel in [[0.5, 0.5, 0.5], [0.6, 0.1, 0.3], [0.05, 0.7, 0.2]] {
                let codes = reference(space, pixel).map(|code| (code * 255.0).round() as usize);
                let linear: [f64; 3] = std::array::from_fn(|k| f64::from(read.linear[k][codes[k]]));
                for (row, value) in read.to_srgb.iter().zip(pixel) {
                    let back: f64 = row.iter().zip(linear).map(|(a, b)| a * b).sum();
                    assert!((back - value).abs() < 0.01, "{space:?} {pixel:?} {back}");
                }
            }
        }
    }
}
