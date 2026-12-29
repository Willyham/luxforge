//! Soft proofing (`docs/design/soft-proofing.md`): what a photograph will look like through a
//! printer's or press's ICC profile, shown on the canvas and never stored.
//!
//! A profile is read once into two colour tables, without and with the paper's white. A preview
//! evaluates its stack with the chosen table as one more colour unit after every other
//! ([`crate::Recipe::proof`]), so both renderers draw it as they draw any stack.
use crate::{
    Error,
    colour::srgb,
    modules::{Cube, table_operation},
};
use moxcms::{
    ColorProfile, DataColorSpace, InterpolationMethod, Layout, ParsingOptions, ProfileClass,
    RenderingIntent, TransformOptions,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// The most of a profile file read. A printer maker's largest are a few megabytes.
pub(crate) const MAX_PROFILE_BYTES: u64 = 16 * 1024 * 1024;
/// The points a side of the table a profile is read into.
const SIDE: usize = 33;
/// The darkest white and the lightest black a usable print has, as luminance: past either the file
/// does not describe a print.
const MIN_PAPER: f64 = 0.05;
const MAX_INK: f64 = 0.8;

/// A profile a client's canvas is proofed through, as its session reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofState {
    /// The profile's own description, or its file's name.
    pub name: String,
    /// Whether the paper's white and the ink's black are shown.
    pub paper: bool,
    /// The tables, which stay with the catalog owner.
    #[serde(skip)]
    pub(crate) tables: Option<Arc<ProofTables>>,
}

impl ProofState {
    /// What a preview is drawn through.
    pub(crate) fn proof(&self) -> Option<&Arc<Proof>> {
        let tables = self.tables.as_ref()?;
        Some(if self.paper {
            &tables.paper
        } else {
            &tables.plain
        })
    }
}

/// One profile's two tables.
#[derive(Debug, PartialEq)]
pub(crate) struct ProofTables {
    pub(crate) name: String,
    plain: Arc<Proof>,
    paper: Arc<Proof>,
}

/// One table a preview is drawn through.
#[derive(Debug)]
pub struct Proof {
    /// The digest of the profile, and which of its tables this is: what stands for the table.
    id: String,
    cube: Arc<Cube>,
}

impl PartialEq for Proof {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Proof {
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// The unit that ends a proofed stack.
    pub(crate) fn operation(&self) -> crate::ColorOperation {
        table_operation(&self.id, &self.cube)
    }
}

fn refused(detail: impl std::fmt::Display) -> Error {
    Error::unsupported_input(format!("cannot proof with this profile: {detail}"))
}

impl ProofTables {
    /// Read an ICC profile of a printer, a press or an RGB space. `fallback` names one whose own
    /// description is empty.
    pub(crate) fn read(bytes: &[u8], fallback: &str) -> Result<Self, Error> {
        let profile = ColorProfile::new_from_slice_with_options(
            bytes,
            ParsingOptions {
                max_profile_size: MAX_PROFILE_BYTES as usize + 1,
                ..ParsingOptions::default()
            },
        )
        .map_err(|_| refused("it is not an ICC profile Luxforge can read"))?;
        if !matches!(
            profile.profile_class,
            ProfileClass::OutputDevice | ProfileClass::DisplayDevice | ProfileClass::ColorSpace
        ) {
            return Err(refused(
                "it does not describe a printer, a press or a screen",
            ));
        }
        let (layout, channels) = match profile.color_space {
            DataColorSpace::Rgb => (Layout::Rgb, 3),
            DataColorSpace::Cmyk => (Layout::Rgba, 4),
            _ => return Err(refused("only RGB and CMYK profiles are supported")),
        };
        let print = Print::of(&profile, layout, channels)?;
        let digest = format!("{:x}", Sha256::digest(bytes));
        let table = |paper: bool| -> Result<Arc<Proof>, Error> {
            Ok(Arc::new(Proof {
                id: format!("{digest}-{}", if paper { "paper" } else { "plain" }),
                cube: Arc::new(Cube::display(SIDE, print.table(paper))),
            }))
        };
        Ok(Self {
            name: described(&profile).unwrap_or_else(|| fallback.to_owned()),
            plain: table(false)?,
            paper: table(true)?,
        })
    }
}

/// The profile's own description, trimmed, when it has one a person can read.
fn described(profile: &ColorProfile) -> Option<String> {
    use moxcms::ProfileText;
    let text = match profile.description.as_ref()? {
        ProfileText::PlainString(text) => text.clone(),
        ProfileText::Localizable(all) => all.first()?.value.clone(),
        ProfileText::Description(text) => text.ascii_string.clone(),
    };
    let text: String = text
        .chars()
        .filter(|character| !character.is_control())
        .take(80)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// What the print makes of every point of the table, in linear sRGB and relative to its paper.
struct Print {
    colours: Vec<[f64; 3]>,
    /// The luminance of the darkest ink, relative to the paper.
    black: f64,
    /// Linear sRGB under the paper's white, by rows.
    paper: [[f64; 3]; 3],
}

impl Print {
    /// Every colour goes to the print by relative colorimetric intent with black point
    /// compensation, and is read back through the profile as the print shows it. Compensation
    /// moves the darkest colours up to the ink's black first: a scale towards white in linear
    /// light, which is one factor for every channel because both ends are taken as neutral.
    fn of(profile: &ColorProfile, layout: Layout, channels: usize) -> Result<Self, Error> {
        let screen = ColorProfile::new_srgb();
        let options = TransformOptions {
            rendering_intent: RenderingIntent::RelativeColorimetric,
            prefer_fixed_point: false,
            allow_use_cicp_transfer: false,
            interpolation_method: InterpolationMethod::Linear,
            ..TransformOptions::default()
        };
        let unusable = |_| refused("it has no conversion both to and from the print");
        let there = screen
            .create_transform_f32(Layout::Rgb, profile, layout, options)
            .map_err(unusable)?;
        let back = profile
            .create_transform_f32(layout, &screen, Layout::Rgb, options)
            .map_err(unusable)?;
        let printed = |encoded: &[f32]| -> Result<Vec<[f64; 3]>, Error> {
            let points = encoded.len() / 3;
            let mut inks = vec![0.0_f32; points * channels];
            let mut shown = vec![0.0_f32; encoded.len()];
            there.transform(encoded, &mut inks).map_err(unusable)?;
            back.transform(&inks, &mut shown).map_err(unusable)?;
            if shown.iter().any(|value| !value.is_finite()) {
                return Err(refused("it gives colours that are not numbers"));
            }
            Ok(shown
                .chunks_exact(3)
                .map(|rgb| {
                    [rgb[0], rgb[1], rgb[2]]
                        .map(|value| srgb::decode(f64::from(value.clamp(0.0, 1.0))))
                })
                .collect())
        };
        let ends = printed(&[0.0, 0.0, 0.0, 1.0, 1.0, 1.0])?;
        let luminance = |rgb: [f64; 3]| crate::colour::luma::rec709_f64(rgb);
        let black = luminance(ends[0]);
        if black > MAX_INK || luminance(ends[1]) <= black {
            return Err(refused("its black is not darker than its paper"));
        }
        let step = |index: usize| {
            let linear = srgb::decode(index as f64 / (SIDE - 1) as f64);
            srgb::encode(black + (1.0 - black) * linear) as f32
        };
        let points: Vec<f32> = (0..SIDE.pow(3))
            .flat_map(|index| [index % SIDE, index / SIDE % SIDE, index / (SIDE * SIDE)])
            .map(step)
            .collect();
        Ok(Self {
            colours: printed(&points)?,
            black,
            paper: paper_white(profile, &screen)?,
        })
    }

    /// The table's sRGB codes. Without `paper` the ink's black is put back at the screen's, as the
    /// eye adapts to it; with it, colours are what the paper reflects.
    fn table(&self, paper: bool) -> Vec<f32> {
        self.colours
            .iter()
            .flat_map(|colour| {
                let linear = if paper {
                    self.paper
                        .map(|row| (0..3).map(|k| row[k] * colour[k]).sum::<f64>())
                } else {
                    colour.map(|value| (value - self.black) / (1.0 - self.black))
                };
                linear.map(|value| srgb::encode(value.clamp(0.0, 1.0)) as f32)
            })
            .collect()
    }
}

/// The matrix that gives linear sRGB the white of the profile's paper: its media white over the
/// white every profile's colours are relative to, in XYZ. Only a print's profile has a paper.
fn paper_white(profile: &ColorProfile, screen: &ColorProfile) -> Result<[[f64; 3]; 3], Error> {
    use crate::colour::mat3;
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let (Some(white), ProfileClass::OutputDevice) =
        (profile.media_white_point, profile.profile_class)
    else {
        return Ok(identity);
    };
    if !(MIN_PAPER..=1.2).contains(&white.y) {
        return Err(refused("its paper has no usable white"));
    }
    let relative = profile.white_point;
    let to_xyz = screen.rgb_to_xyz_matrix().v;
    let ratio = [
        [white.x / relative.x, 0.0, 0.0],
        [0.0, white.y / relative.y, 0.0],
        [0.0, 0.0, white.z / relative.z],
    ];
    let matrix = mat3::mul(
        &mat3::inverse_and_determinant(&to_xyz).0,
        &mat3::mul(&ratio, &to_xyz),
    );
    if matrix.iter().flatten().any(|value| !value.is_finite()) {
        return Err(refused("its paper has no usable white"));
    }
    Ok(matrix)
}

#[cfg(test)]
pub(crate) mod tests;
