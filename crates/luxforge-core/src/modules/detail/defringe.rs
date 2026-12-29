//! Defringe: purple and green fringes beside strong edges, faded towards grey
//! (`docs/design/defringe.md`). It runs before noise reduction and sharpening, so neither spreads
//! nor sharpens a fringe.
use super::filters::{self, Geometry};
use crate::{
    Cancel, Error,
    colour::oklab,
    modules::{Global, Parallelism, Planes, PlanesMut, SamplingScale, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};

/// The Amount of either colour that takes a whole fringe to grey, as Lightroom's slider ends.
pub(super) const AMOUNT_MAX: f64 = 20.0;
/// How far a fringe reaches from its edge, in full-resolution pixels.
const REACH: f64 = 3.0;
/// The Oklab hues, in degrees, the two sliders are centred on.
const PURPLE_HUE: f64 = 305.0;
const GREEN_HUE: f64 = 145.0;
/// A hue within the first of a centre is wholly a fringe's, and past the second not one's.
const HUE_SPAN: [f64; 2] = [25.0, 45.0];
/// The range of lightness within reach at which an edge starts to count, and counts wholly.
const EDGE: [f64; 2] = [0.10, 0.30];

#[derive(Debug)]
pub(super) struct Defringe {
    amounts: [f64; 2],
    scale: SamplingScale,
    /// The share of a purple and of a green fringe's chroma taken off.
    strengths: [f32; 2],
    /// Each centre's direction in the `(a, b)` plane.
    centres: [[f32; 2]; 2],
    /// The cosine of the outer hue span, and one over the cosines' distance between the spans.
    hue: [f32; 2],
    /// Where an edge starts to count, and one over how much further it counts wholly.
    edge: [f32; 2],
    radius: [u32; 2],
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Defringe {
    pub fn new(purple: f64, green: f64, scale: SamplingScale) -> Self {
        let strength = |amount: f64| (1.0 - (1.0 - amount / AMOUNT_MAX).powi(2)) as f32;
        let centre = |hue: f64| {
            let (sin, cos) = hue.to_radians().sin_cos();
            [cos as f32, sin as f32]
        };
        let [inner, outer] = HUE_SPAN.map(|span| span.to_radians().cos());
        let radius = |scale: f64| (REACH * scale).ceil().max(1.0) as u32;
        Self {
            amounts: [purple, green],
            scale,
            strengths: [strength(purple), strength(green)],
            centres: [centre(PURPLE_HUE), centre(GREEN_HUE)],
            hue: [outer as f32, (1.0 / (inner - outer)) as f32],
            edge: [EDGE[0] as f32, (1.0 / (EDGE[1] - EDGE[0])) as f32],
            radius: [radius(scale.x), radius(scale.y)],
        }
    }

    /// The change of a pixel's chroma `(a, b)` whose lightness ranges by `range` within reach.
    #[inline(always)]
    pub(super) fn change(&self, a: f32, b: f32, range: f32) -> [f32; 2] {
        let chroma = (a * a + b * b).sqrt();
        if chroma == 0.0 {
            return [0.0; 2];
        }
        let weight = |centre: [f32; 2]| {
            let cosine = (a * centre[0] + b * centre[1]) / chroma;
            smoothstep((cosine - self.hue[0]) * self.hue[1])
        };
        let share = (self.strengths[0] * weight(self.centres[0])
            + self.strengths[1] * weight(self.centres[1]))
            * smoothstep((range - self.edge[0]) * self.edge[1]);
        [-share * a, -share * b]
    }

    fn halo_of(&self) -> u32 {
        self.radius[0].max(self.radius[1])
    }

    /// The words the GPU's apply reads, in its order.
    fn words(&self) -> [f32; 10] {
        let [purple, green] = self.centres;
        [
            self.strengths[0],
            self.strengths[1],
            purple[0],
            purple[1],
            green[0],
            green[1],
            self.hue[0],
            self.hue[1],
            self.edge[0],
            self.edge[1],
        ]
    }
}

impl SpatialUnit for Defringe {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "detail.defringe",
            [
                self.scale.x,
                self.scale.y,
                self.amounts[0],
                self.amounts[1],
            ]
            .map(f64::to_bits),
        )
        .with_words(self.words().map(|word| u64::from(word.to_bits())))
        .with_words(self.radius.map(u64::from))
    }

    fn halo(&self, _: Stage) -> u32 {
        self.halo_of()
    }

    fn scratch_bytes(&self, region: Stage) -> u64 {
        filters::scratch_bytes(region, 5)
    }

    fn apply(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        _: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        self.apply_cancellable(input, output, None, scratch, parallelism, &Cancel::never())
    }

    fn apply_cancellable(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        _: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
        cancel: &Cancel,
    ) -> Result<(), Error> {
        cancel.check()?;
        let stage = input.stage();
        let out = output.region();
        if out.is_empty() {
            return Ok(());
        }
        let held = out.grown(self.halo_of(), stage);
        let geometry = Geometry { stage, held };
        let len = held.pixels() as usize;
        let mut scratch = scratch;
        let lab = filters::take(&mut scratch, 3 * len)?;
        let least = filters::take(&mut scratch, len)?;
        let most = filters::take(&mut scratch, len)?;
        filters::lab(input, lab, geometry, parallelism, cancel)?;
        let (l, ab) = lab.split_at(len);
        let (a, b) = ab.split_at(len);
        // Each row's least and greatest lightness within reach along it, clamped to the stage. A
        // column whose reach leaves the held rectangle inside the stage is no column of `out`, so
        // clamping to the held rectangle reads the same for every column the last pass takes.
        let reach = self.radius[0] as usize;
        filters::rows_of(
            [least, most],
            geometry,
            held,
            parallelism,
            cancel,
            |y, [least, most]| {
                let row = geometry.row(l, i64::from(y));
                let last = row.len() - 1;
                for x in 0..row.len() {
                    let (mut low, mut high) = (row[x], row[x]);
                    for &value in &row[x.saturating_sub(reach)..=(x + reach).min(last)] {
                        low = low.min(value);
                        high = high.max(value);
                    }
                    (least[x], most[x]) = (low, high);
                }
            },
        )?;
        let (least, most) = (&*least, &*most);
        let first = (out.x0 - held.x0) as usize;
        let columns = filters::input_columns(input, out.x0, out.x1());
        let down = i64::from(self.radius[1]);
        output.for_rows(parallelism, |y, red, green, blue| {
            if cancel.is_cancelled() {
                return;
            }
            let (n, y) = (red.len(), i64::from(y));
            let span = |plane| geometry.span(plane, y, first, n);
            let (l, a, b) = (span(l), span(a), span(b));
            // The row's extent over the rows within reach, held in the output until the pixels are
            // reconstructed.
            let (green, blue) = (&mut green[..n], &mut blue[..n]);
            green.copy_from_slice(span(least));
            blue.copy_from_slice(span(most));
            for offset in (-down..=down).filter(|offset| *offset != 0) {
                let low = geometry.span(least, y + offset, first, n);
                let high = geometry.span(most, y + offset, first, n);
                for column in 0..n {
                    green[column] = green[column].min(low[column]);
                    blue[column] = blue[column].max(high[column]);
                }
            }
            let rgb = filters::input_row(input, y, &columns, n);
            for column in 0..n {
                let [da, db] = self.change(a[column], b[column], blue[column] - green[column]);
                [red[column], green[column], blue[column]] = filters::reconstruct(
                    [rgb[0][column], rgb[1][column], rgb[2][column]],
                    [l[column], a[column], b[column]],
                    [0.0, da, db],
                );
            }
        });
        cancel.check()
    }

    fn gpu(&self) -> Option<GpuSpatialUnit> {
        super::gpu::defringe(self.radius, &self.words())
    }

    fn is_finite(&self) -> bool {
        self.words().iter().all(|word| word.is_finite())
    }

    fn describe(&self) -> String {
        format!(
            "detail defringe(purple={}, green={}, scale={:?}, halo={})",
            self.amounts[0],
            self.amounts[1],
            self.scale,
            self.halo_of()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::Region;
    use luxforge_reference::detail::defringe as reference;

    const WIDTH: u32 = 40;
    const HEIGHT: u32 = 24;

    fn run(purple: f64, green: f64, pixels: &[[f32; 3]], out: Region) -> Vec<[f32; 3]> {
        let stage = Stage {
            width: WIDTH,
            height: HEIGHT,
        };
        let unit = Defringe::new(purple, green, SamplingScale { x: 1.0, y: 1.0 });
        let held = out.grown(unit.halo(stage), stage);
        let input: Vec<f32> = (0..3)
            .flat_map(|c| {
                (held.y0..held.y1()).flat_map(move |y| {
                    (held.x0..held.x1()).map(move |x| pixels[(y * WIDTH + x) as usize][c])
                })
            })
            .collect();
        let count = out.pixels() as usize;
        let mut output = vec![0.0; 3 * count];
        let size = Stage {
            width: held.width,
            height: held.height,
        };
        let mut scratch = vec![0.0; (unit.scratch_bytes(size) / 4) as usize];
        unit.apply(
            &Planes::new(stage, held, &input).unwrap(),
            &mut PlanesMut::new(stage, out, &mut output).unwrap(),
            None,
            &mut scratch,
            Parallelism::Serial,
        )
        .unwrap();
        (0..count)
            .map(|i| [output[i], output[count + i], output[2 * count + i]])
            .collect()
    }

    fn whole() -> Region {
        Region {
            x0: 0,
            y0: 0,
            width: WIDTH,
            height: HEIGHT,
        }
    }

    /// A bright sky beside a dark branch: a purple line on the branch's left edge, a green one on
    /// its right, and a flat purple patch no edge is near.
    fn picture() -> Vec<[f32; 3]> {
        (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
            .map(|(x, y)| match x {
                0..=5 if y < 8 => [0.42, 0.30, 0.62],
                0..=15 => [0.45; 3],
                16 | 17 => [0.35, 0.12, 0.60],
                18..=22 => [0.01; 3],
                23 | 24 => [0.12, 0.40, 0.14],
                _ => [0.45; 3],
            })
            .collect()
    }

    #[test]
    fn defringe_matches_the_reference_at_every_amount() {
        let pixels = picture();
        let wide: Vec<[f64; 3]> = pixels.iter().map(|p| p.map(f64::from)).collect();
        for (purple, green) in [(20.0, 20.0), (7.0, 0.0), (0.0, 4.0), (1.0, 13.0)] {
            let expected = reference(&wide, WIDTH as usize, purple, green);
            let found = run(purple, green, &pixels, whole());
            for (at, (found, expected)) in found.iter().zip(&expected).enumerate() {
                for c in 0..3 {
                    assert!(
                        (f64::from(found[c]) - expected[c]).abs() < 2e-5,
                        "purple {purple} green {green}, pixel {at}: {found:?} against {expected:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_fringe_fades_and_colour_away_from_an_edge_is_untouched() {
        let pixels = picture();
        let at = |x: u32, y: u32| (y * WIDTH + x) as usize;
        let purple = run(20.0, 0.0, &pixels, whole());
        let [r, g, b] = purple[at(16, 12)];
        assert!(
            (r - g).abs() < 1e-3 && (b - g).abs() < 1e-3,
            "the purple fringe is grey: {:?}",
            [r, g, b]
        );
        assert_eq!(purple[at(23, 12)], pixels[at(23, 12)], "green is kept");
        assert_eq!(purple[at(2, 2)], pixels[at(2, 2)], "a flat patch is kept");
        assert_eq!(run(0.0, 0.0, &pixels, whole()), pixels);
    }

    #[test]
    fn a_tile_is_the_whole_frames_own_pixels() {
        let pixels = picture();
        let frame = run(12.0, 9.0, &pixels, whole());
        let out = Region {
            x0: 13,
            y0: 5,
            width: 12,
            height: 9,
        };
        let tile = run(12.0, 9.0, &pixels, out);
        for y in 0..out.height {
            for x in 0..out.width {
                assert_eq!(
                    tile[(y * out.width + x) as usize],
                    frame[((y + out.y0) * WIDTH + x + out.x0) as usize],
                    "({x}, {y})"
                );
            }
        }
    }
}
