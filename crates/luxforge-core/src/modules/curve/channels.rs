//! The Tone curve module's channel curves: one unit that maps each encoded red, green and blue value
//! through its own curve (`docs/design/tone-curve.md`, "Channel curves"). It runs after the
//! luminance curve and, unlike it, colours greys, which is what a channel curve is for.
use super::unit::ToneCurve;
use crate::{
    colour::srgb::{decode_f32, encode_f32},
    modules::PointwiseColor,
    render::gpu::{GpuDescription, GpuProgram, GpuProgramKind},
};
use std::sync::Arc;

/// Each channel's words: its knot count, its curve's ends and where its knots start in the block.
const CHANNEL_WORDS: usize = 4;

/// The unit's GPU program (`channels.wgsl`).
pub(crate) static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_curve_channels",
    source: include_str!("channels.wgsl"),
    kind: GpuProgramKind::Colour,
    words: 3 * CHANNEL_WORDS,
    enabled: true,
};

/// The red, green and blue curves; `None` where a channel's curve is the identity, whose values
/// pass untouched.
#[derive(Debug)]
pub(super) struct ChannelCurves {
    channels: [Option<ToneCurve>; 3],
}

impl ChannelCurves {
    pub(super) fn new(channels: [Option<ToneCurve>; 3]) -> Self {
        Self { channels }
    }
}

impl PointwiseColor for ChannelCurves {
    fn identity(&self) -> crate::OperationIdentity {
        let present = |channel: &Option<ToneCurve>| u64::from(channel.is_some());
        self.channels.iter().flatten().fold(
            crate::OperationIdentity::new("channel-curves", self.channels.each_ref().map(present)),
            |identity, curve| {
                let words = curve.point_words();
                identity.with_words([words.len() as u64]).with_words(words)
            },
        )
    }

    fn apply_row(&self, _y: u32, _x0: u32, rgb: &mut [[f32; 3]]) {
        for (index, curve) in self.channels.iter().enumerate() {
            let Some(curve) = curve else { continue };
            for pixel in rgb.iter_mut() {
                pixel[index] = decode_f32(curve.curve(encode_f32(pixel[index])));
            }
        }
    }

    fn is_finite(&self) -> bool {
        self.channels
            .iter()
            .flatten()
            .all(|curve| curve.is_finite())
    }

    fn describe(&self) -> String {
        let channels: Vec<String> = ["red", "green", "blue"]
            .iter()
            .zip(&self.channels)
            .filter_map(|(name, curve)| Some(format!("{name}: {}", curve.as_ref()?.describe())))
            .collect();
        format!("channel-curves({})", channels.join(", "))
    }

    /// Four words a channel, an identity channel's zero, and the present curves' knots, inverse
    /// widths and coefficients one after another in the block.
    fn gpu(&self) -> Option<GpuDescription> {
        let mut words = Vec::with_capacity(PROGRAM.words);
        let mut block: Vec<u32> = Vec::new();
        for curve in &self.channels {
            match curve {
                Some(curve) => {
                    let [knots, first, last, _] = curve.words();
                    words.extend([knots, first, last, block.len() as u32]);
                    block.extend(curve.block());
                }
                None => words.extend([0; CHANNEL_WORDS]),
            }
        }
        let description = GpuDescription::new(&PROGRAM, words);
        Some(if block.is_empty() {
            description
        } else {
            description.with_block(Arc::from(block))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::unit::Interpolant;
    use super::*;
    use luxforge_reference::{curve as reference, srgb};

    /// Each channel follows its own curve in the reference's encoded domain, a channel with no
    /// curve is untouched bit for bit, and the GPU words hold what the CPU reads.
    #[test]
    fn each_channel_follows_its_own_curve() {
        let red = [[0.0, 0.1], [0.4, 0.55], [1.0, 0.95]];
        let blue = [[0.05, 0.0], [0.5, 0.4], [1.0, 1.0]];
        let build = |points: &[[f64; 2]]| Some(ToneCurve::new(&Interpolant::new(points)));
        let unit = ChannelCurves::new([build(&red), None, build(&blue)]);
        for step in -20..=60 {
            let value = f64::from(step) / 40.0;
            let input = [value as f32; 3];
            let mut row = [input];
            unit.apply_row(0, 0, &mut row);
            assert_eq!(row[0][1].to_bits(), input[1].to_bits());
            for (channel, points) in [(0, &red), (2, &blue)] {
                let curve = reference::CurvePoints::new(points);
                let expected =
                    srgb::decode_encoded(reference::curve(&curve, srgb::encode_extended(value)));
                let actual = f64::from(row[0][channel]);
                assert!(
                    (actual - expected).abs() <= 1e-5 + 1e-5 * expected.abs(),
                    "channel {channel} at {value}: {actual} against {expected}"
                );
            }
        }
        let gpu = unit.gpu().unwrap();
        assert_eq!(gpu.words.len(), PROGRAM.words);
        assert_eq!(gpu.words[4..8], [0; 4]);
        assert_eq!((gpu.words[0], gpu.words[3]), (3, 0));
        // Three knots, two inverse widths and two segments of four coefficients come first.
        assert_eq!((gpu.words[8], gpu.words[11]), (3, 13));
        assert_ne!(
            unit.identity(),
            ChannelCurves::new([None, build(&red), build(&blue)]).identity()
        );
    }
}
