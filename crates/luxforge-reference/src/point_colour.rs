//! Point colour's reference (`docs/design/point-colour.md`), written from its equations and not
//! from the production unit.
use super::colour::{self, Oklab};

/// One point: its colour as Oklab lightness, chroma and hue in degrees; its hue, saturation and
/// luminance shifts, `-100..=100`; and its range, `0..=100`.
#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub colour: [f64; 3],
    pub shifts: [f64; 3],
    pub range: f64,
}

fn smooth(x: f64) -> f64 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The share of `point`'s shifts a colour takes: all of it within a fifth of the point's reach.
pub fn weight(lab: Oklab, point: &Point) -> f64 {
    let [lightness, chroma, hue] = point.colour;
    let own = lab.a.hypot(lab.b);
    if chroma == 0.0 || own == 0.0 {
        return 0.0;
    }
    let reach = 4f64.powf((point.range - 50.0) / 50.0);
    let turn = (lab.b.atan2(lab.a).to_degrees() - hue + 540.0).rem_euclid(360.0) - 180.0;
    let distance = [
        (lab.l - lightness) / (0.5 * reach),
        (own - chroma) / ((0.08 + 0.8 * chroma) * reach),
        turn / (30.0 * reach),
    ]
    .iter()
    .map(|part| part * part)
    .sum::<f64>()
    .sqrt();
    smooth(own / 0.02) * smooth(1.25 * (1.0 - distance))
}

pub fn apply(rgb_linear: [f64; 3], points: &[Point]) -> [f64; 3] {
    let lab = colour::to_oklab(rgb_linear);
    let mut shift = [0.0; 3];
    for point in points {
        let weight = weight(lab, point);
        for (total, value) in shift.iter_mut().zip(point.shifts) {
            *total += weight * value / 100.0;
        }
    }
    if shift == [0.0; 3] {
        return rgb_linear;
    }
    let hue = lab.b.atan2(lab.a) + (60.0 * shift[0]).to_radians();
    let chroma = lab.a.hypot(lab.b) * (1.0 + shift[1]).max(0.0);
    let core = lab.l.clamp(0.0, 1.0);
    super::mixer::reconstruct(Oklab {
        l: core.powf((-shift[2]).exp2()) + lab.l - core,
        a: chroma * hue.cos(),
        b: chroma * hue.sin(),
    })
}
