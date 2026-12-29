//! Reading a `.cube` file and the table an artifact holds (`docs/design/creative-profiles.md`).
use crate::{Error, artifacts::PreparedArtifact};
use std::sync::Arc;

/// The artifact kind of a creative profile's table.
pub(crate) const PROFILE_KIND: &str = "creative-lut";
/// The most points along each side: a 65-point table is 3.3 MB.
const MAX_SIZE: usize = 65;
/// The most of a file read: a 65-point table spelled with ten decimals fits with room.
pub(crate) const MAX_CUBE_BYTES: u64 = 32 * 1024 * 1024;
/// How far outside 0 to 1 a table's value may be; past it the file is not an image's table.
const MAX_VALUE: f32 = 16.0;
const HEADER: usize = 7;

/// A three-dimensional table: red runs fastest, then green, then blue, as the file lists it.
#[derive(Debug, PartialEq)]
pub(crate) struct Cube {
    pub(super) size: usize,
    /// The input values the first and last point of each side stand for.
    pub(super) low: [f32; 3],
    pub(super) high: [f32; 3],
    /// `size³` colours, as the words both renderers read.
    pub(super) table: Arc<[u32]>,
}

fn refused(detail: impl std::fmt::Display) -> Error {
    Error::unsupported_input(format!("cannot use this .cube file: {detail}"))
}

impl Cube {
    /// Read a `.cube` file's text: `LUT_3D_SIZE`, an optional domain and the table. A
    /// one-dimensional table, alone or ahead of a cube, is refused rather than ignored.
    pub(crate) fn parse(text: &str) -> Result<Self, Error> {
        let mut size = None;
        let (mut low, mut high) = ([0.0_f32; 3], [1.0_f32; 3]);
        let mut table: Vec<u32> = Vec::new();
        for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let number = index + 1;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut words = line.split_ascii_whitespace();
            let first = words.next().unwrap_or_default();
            let floats = |words: &mut dyn Iterator<Item = &str>, count: usize| {
                let values = words
                    .map(|word| word.parse::<f32>().ok().filter(|value| value.is_finite()))
                    .collect::<Option<Vec<f32>>>()
                    .filter(|values| values.len() == count);
                values.ok_or_else(|| refused(format!("line {number} is not {count} numbers")))
            };
            if first.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) {
                let Some(size) = size else {
                    return Err(refused("its table starts before LUT_3D_SIZE"));
                };
                let rgb = floats(&mut line.split_ascii_whitespace(), 3)?;
                if rgb.iter().any(|value| value.abs() > MAX_VALUE) {
                    return Err(refused(format!("line {number} is far outside 0 to 1")));
                }
                if table.len() == points(size) {
                    return Err(refused(format!("it holds more than {size}³ colours")));
                }
                table.extend(rgb.iter().map(|value| value.to_bits()));
                continue;
            }
            match first {
                "LUT_3D_SIZE" => {
                    let side = words
                        .next()
                        .and_then(|word| word.parse::<usize>().ok())
                        .filter(|side| (2..=MAX_SIZE).contains(side))
                        .ok_or_else(|| refused(format!("LUT_3D_SIZE must be 2 to {MAX_SIZE}")))?;
                    if size.replace(side).is_some() {
                        return Err(refused("it names LUT_3D_SIZE twice"));
                    }
                    table.reserve_exact(points(side));
                }
                "LUT_1D_SIZE" => {
                    return Err(refused(
                        "it holds a one-dimensional table; export a 3D LUT instead",
                    ));
                }
                "DOMAIN_MIN" => low.copy_from_slice(&floats(&mut words, 3)?),
                "DOMAIN_MAX" => high.copy_from_slice(&floats(&mut words, 3)?),
                "LUT_3D_INPUT_RANGE" => {
                    let range = floats(&mut words, 2)?;
                    (low, high) = ([range[0]; 3], [range[1]; 3]);
                }
                // TITLE, and what other programs add for themselves.
                _ => {}
            }
        }
        let size = size.ok_or_else(|| refused("it has no LUT_3D_SIZE"))?;
        if table.len() != points(size) {
            return Err(refused(format!(
                "it holds {} colours where {size}³ is {}",
                table.len() / 3,
                points(size) / 3
            )));
        }
        let cube = Self {
            size,
            low,
            high,
            table: table.into(),
        };
        cube.check_domain()?;
        Ok(cube)
    }

    fn check_domain(&self) -> Result<(), Error> {
        let ordered = (0..3).all(|channel| {
            let (low, high) = (self.low[channel], self.high[channel]);
            low.is_finite() && high.is_finite() && high - low >= 1e-3
        });
        ordered
            .then_some(())
            .ok_or_else(|| refused("its domain is empty"))
    }

    /// A table over 0 to 1 of `size` points a side, `size³` finite sRGB colours, red fastest.
    pub(crate) fn display(size: usize, colours: Vec<f32>) -> Self {
        debug_assert_eq!(colours.len(), points(size));
        Self {
            size,
            low: [0.0; 3],
            high: [1.0; 3],
            table: colours.into_iter().map(f32::to_bits).collect(),
        }
    }

    /// The artifact's bytes: the size, the domain and the table, little-endian.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let header = [self.size as u32]
            .into_iter()
            .chain(self.low.iter().chain(&self.high).map(|v| v.to_bits()));
        header
            .chain(self.table.iter().copied())
            .flat_map(u32::to_le_bytes)
            .collect()
    }

    /// The table a prepared artifact holds, read once and kept with it.
    pub(super) fn of(artifact: &PreparedArtifact) -> Result<Arc<Self>, Error> {
        if artifact.kind != PROFILE_KIND {
            return Err(Error::validation(format!(
                "artifact {} is a {}, not a creative profile",
                artifact.id, artifact.kind
            )));
        }
        let read = artifact.derived(|artifact| Self::from_bytes(&artifact.bytes).map(Arc::new));
        (*read).clone().ok_or_else(|| {
            Error::validation(format!("artifact {} is not a colour table", artifact.id))
        })
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (words, rest) = bytes.as_chunks::<4>();
        if !rest.is_empty() || words.len() < HEADER {
            return None;
        }
        let word = |index: usize| u32::from_le_bytes(words[index]);
        let float = |index: usize| f32::from_bits(word(index));
        let size = word(0) as usize;
        if !(2..=MAX_SIZE).contains(&size) || words.len() != HEADER + points(size) {
            return None;
        }
        let cube = Self {
            size,
            low: [float(1), float(2), float(3)],
            high: [float(4), float(5), float(6)],
            table: words[HEADER..]
                .iter()
                .map(|word| u32::from_le_bytes(*word))
                .collect(),
        };
        let finite = cube
            .table
            .iter()
            .all(|word| f32::from_bits(*word).is_finite());
        (finite && cube.check_domain().is_ok()).then_some(cube)
    }
}

/// The values a table of `size` points a side holds.
fn points(size: usize) -> usize {
    3 * size.pow(3)
}
