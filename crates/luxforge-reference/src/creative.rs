//! The creative profile's reference (`docs/design/creative-profiles.md`), written from its
//! equations and not from the production unit.
use crate::srgb;

/// A cube of `size` points a side over `low..=high`, red fastest.
#[derive(Clone, Copy, Debug)]
pub struct Table<'a> {
    pub size: usize,
    pub low: [f64; 3],
    pub high: [f64; 3],
    pub colours: &'a [[f64; 3]],
}

/// Tetrahedral interpolation as a weighted sum of the four corners: with the fractions sorted
/// `f0 >= f1 >= f2`, the weights are `1 - f0`, `f0 - f1`, `f1 - f2` and `f2`.
pub fn lookup(table: &Table<'_>, encoded: [f64; 3]) -> [f64; 3] {
    let last = (table.size - 1) as f64;
    let at: [f64; 3] = std::array::from_fn(|c| {
        ((encoded[c] - table.low[c]) / (table.high[c] - table.low[c])).clamp(0.0, 1.0) * last
    });
    let cell = at.map(|value| value.floor().min(last - 1.0));
    let mut axes = [0, 1, 2];
    let part = |axis: usize| at[axis] - cell[axis];
    axes.sort_by(|a, b| part(*b).total_cmp(&part(*a)));
    let mut corner = cell.map(|value| value as usize);
    let colour = |corner: [usize; 3]| {
        table.colours[corner[0] + table.size * (corner[1] + table.size * corner[2])]
    };
    let weights = [
        1.0 - part(axes[0]),
        part(axes[0]) - part(axes[1]),
        part(axes[1]) - part(axes[2]),
        part(axes[2]),
    ];
    let mut sum = [0.0; 3];
    for (step, weight) in weights.into_iter().enumerate() {
        if step > 0 {
            corner[axes[step - 1]] += 1;
        }
        let value = colour(corner);
        for c in 0..3 {
            sum[c] += weight * value[c];
        }
    }
    sum
}

/// One linear pixel through the table at `amount`, `0..=200`.
pub fn apply(rgb: [f64; 3], table: &Table<'_>, amount: f64) -> [f64; 3] {
    let amount = amount / 100.0;
    let clamped = rgb.map(|value| value.clamp(0.0, 1.0));
    let encoded = clamped.map(srgb::encode_extended);
    let looked = lookup(table, encoded);
    std::array::from_fn(|c| {
        let mixed = (1.0 - amount) * encoded[c] + amount * looked[c];
        srgb::decode_encoded(mixed.max(0.0)) + (1.0 - amount).max(0.0) * (rgb[c] - clamped[c])
    })
}
