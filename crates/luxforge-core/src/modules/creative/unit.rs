//! The creative profile's one pointwise unit (`docs/design/creative-profiles.md`): a pixel, clamped
//! to what the output shows and encoded as sRGB, looked up in the table and mixed by the amount.
use super::cube::Cube;
use crate::{
    colour::srgb,
    modules::PointwiseColor,
    render::gpu::{GpuDescription, GpuProgram, GpuProgramKind},
};
use std::sync::Arc;

const WORDS: usize = 8;

pub(crate) static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_creative_profile",
    source: include_str!("unit.wgsl"),
    kind: GpuProgramKind::Colour,
    words: WORDS,
    enabled: true,
};

#[derive(Debug)]
pub(super) struct Profile {
    /// The artifact's identity, which stands for the whole table.
    id: String,
    cube: Arc<Cube>,
    /// `amount / 100`.
    amount: f32,
    /// Encoded values to table steps, per channel: `(value - low) * scale`.
    scale: [f32; 3],
}

impl Profile {
    pub(super) fn new(id: &str, cube: Arc<Cube>, amount: f64) -> Self {
        let steps = (cube.size - 1) as f32;
        Self {
            id: id.to_owned(),
            amount: (amount / 100.0) as f32,
            scale: std::array::from_fn(|c| steps / (cube.high[c] - cube.low[c])),
            cube,
        }
    }

    fn point(&self, index: usize) -> [f32; 3] {
        std::array::from_fn(|c| f32::from_bits(self.cube.table[3 * index + c]))
    }

    /// The table at an encoded colour, by tetrahedral interpolation: the cell's near corner, then
    /// one step along each side in the order of the fractions, largest first.
    fn lookup(&self, encoded: [f32; 3]) -> [f32; 3] {
        let size = self.cube.size;
        let last = (size - 1) as f32;
        let mut index = 0;
        let mut steps = [(0.0_f32, 0_usize); 3];
        for (c, stride) in [1, size, size * size].into_iter().enumerate() {
            let at = ((encoded[c] - self.cube.low[c]) * self.scale[c]).clamp(0.0, last);
            let cell = at.floor().min(last - 1.0);
            index += cell as usize * stride;
            steps[c] = (at - cell, stride);
        }
        // Three exchanges, as the program does them; equal fractions meet on one line.
        for (a, b) in [(0, 1), (1, 2), (0, 1)] {
            if steps[a].0 < steps[b].0 {
                steps.swap(a, b);
            }
        }
        let mut near = self.point(index);
        let mut sum = near;
        for (fraction, stride) in steps {
            index += stride;
            let far = self.point(index);
            for c in 0..3 {
                sum[c] += fraction * (far[c] - near[c]);
            }
            near = far;
        }
        sum
    }

    fn pixel(&self, rgb: [f32; 3]) -> [f32; 3] {
        let clamped = rgb.map(|value| value.clamp(0.0, 1.0));
        let encoded = clamped.map(srgb::encode_f32);
        let table = self.lookup(encoded);
        let kept = (1.0 - self.amount).max(0.0);
        std::array::from_fn(|c| {
            let mixed = (encoded[c] + self.amount * (table[c] - encoded[c])).max(0.0);
            srgb::decode_f32(mixed) + kept * (rgb[c] - clamped[c])
        })
    }
}

impl PointwiseColor for Profile {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new("creative-profile", [u64::from(self.amount.to_bits())])
            .with_words(self.id.bytes().map(u64::from))
    }

    fn apply_row(&self, _y: u32, _x0: u32, rgb: &mut [[f32; 3]]) {
        for pixel in rgb {
            *pixel = self.pixel(*pixel);
        }
    }

    /// The table was checked as it was read.
    fn is_finite(&self) -> bool {
        self.amount.is_finite()
    }

    fn describe(&self) -> String {
        format!(
            "{}({}, amount {})",
            super::CREATIVE_EFFECT,
            self.id,
            self.amount
        )
    }

    fn gpu(&self) -> Option<GpuDescription> {
        let words = [self.cube.size as u32, self.amount.to_bits()]
            .into_iter()
            .chain(self.cube.low.iter().chain(&self.scale).map(|v| v.to_bits()))
            .collect();
        Some(GpuDescription::new(&PROGRAM, words).with_block(self.cube.table.clone()))
    }
}
