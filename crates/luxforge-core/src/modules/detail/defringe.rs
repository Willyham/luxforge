//! Defringe: purple and green fringes beside strong edges, faded towards grey
//! (`docs/design/defringe.md`). It runs before noise reduction and sharpening, so neither spreads
//! nor sharpens a fringe.
use super::filters::{self, Geometry};
use crate::{
    Cancel, Error,
    modules::{Global, Parallelism, Planes, PlanesMut, SamplingScale, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};

/// The Amount of either colour that takes a whole fringe to grey, as Lightroom's slider ends.
pub(super) const AMOUNT_MAX: f64 = 20.0;
/// How far a fringe reaches from its edge, in full-resolution pixels.
const REACH: f64 = 3.0;
/// Each hue slider's middle as an Oklab hue, and how far one of its steps turns it, in degrees.
const PURPLE_HUES: Hues = Hues {
    middle: 305.0,
    step: 1.0,
};
const GREEN_HUES: Hues = Hues {
    middle: 145.0,
    step: 2.0,
};
/// How far past its range, in degrees, a hue is still wholly a fringe's, and how much further it
/// stops being one.
const HUE_MARGIN: f64 = 5.0;
const HUE_FADE: f64 = 20.0;
/// The range of lightness within reach at which an edge starts to count, and counts wholly.
const EDGE: [f64; 2] = [0.10, 0.30];

struct Hues {
    middle: f64,
    step: f64,
}

/// One colour's sliders: its Amount and the two ends of its hue range, in either order.
#[derive(Debug, Clone, Copy)]
pub(super) struct Fringe {
    pub amount: f64,
    pub hues: [f64; 2],
}

impl Fringe {
    /// The words of this colour: its strength, its range's middle as a direction in the `(a, b)`
    /// plane, the cosine where the range has faded out, and one over the cosines' distance to where
    /// it is whole.
    fn words(&self, scale: &Hues) -> [f32; 5] {
        let strength = 1.0 - (1.0 - self.amount / AMOUNT_MAX).powi(2);
        let [from, to] = self.hues;
        let middle = scale.middle + ((from + to) / 2.0 - 50.0) * scale.step;
        let half = (to - from).abs() / 2.0 * scale.step + HUE_MARGIN;
        let (sin, cos) = middle.to_radians().sin_cos();
        let [inner, outer] = [half, half + HUE_FADE].map(|span| span.to_radians().cos());
        [strength, cos, sin, outer, 1.0 / (inner - outer)].map(|word| word as f32)
    }
}

#[derive(Debug)]
pub(super) struct Defringe {
    fringes: [Fringe; 2],
    scale: SamplingScale,
    /// The purple and the green fringe's words ([`Fringe::words`]).
    colours: [[f32; 5]; 2],
    /// Where an edge starts to count, and one over how much further it counts wholly.
    edge: [f32; 2],
    radius: [u32; 2],
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Defringe {
    pub fn new(purple: Fringe, green: Fringe, scale: SamplingScale) -> Self {
        let radius = |scale: f64| (REACH * scale).ceil().max(1.0) as u32;
        Self {
            fringes: [purple, green],
            scale,
            colours: [purple.words(&PURPLE_HUES), green.words(&GREEN_HUES)],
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
        let faded = |[strength, x, y, outer, scale]: [f32; 5]| {
            let cosine = (a * x + b * y) / chroma;
            strength * smoothstep((cosine - outer) * scale)
        };
        let share = (faded(self.colours[0]) + faded(self.colours[1])).min(1.0)
            * smoothstep((range - self.edge[0]) * self.edge[1]);
        [-share * a, -share * b]
    }

    fn halo_of(&self) -> u32 {
        self.radius[0].max(self.radius[1])
    }

    /// The words the GPU's apply reads, in its order.
    fn words(&self) -> [f32; 12] {
        let mut words = [0.0; 12];
        words[..5].copy_from_slice(&self.colours[0]);
        words[5..10].copy_from_slice(&self.colours[1]);
        words[10..].copy_from_slice(&self.edge);
        words
    }
}

impl SpatialUnit for Defringe {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "detail.defringe",
            [self.scale.x, self.scale.y].map(f64::to_bits),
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
            "detail defringe(purple={:?}, green={:?}, scale={:?}, halo={})",
            self.fringes[0],
            self.fringes[1],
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
        run_hues((purple, [30.0, 70.0]), (green, [40.0, 60.0]), pixels, out)
    }

    fn run_hues(
        purple: (f64, [f64; 2]),
        green: (f64, [f64; 2]),
        pixels: &[[f32; 3]],
        out: Region,
    ) -> Vec<[f32; 3]> {
        let stage = Stage {
            width: WIDTH,
            height: HEIGHT,
        };
        let [purple, green] = [purple, green].map(|(amount, hues)| Fringe { amount, hues });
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
        let (purples, greens) = ([30.0, 70.0], [40.0, 60.0]);
        for (purple, green) in [
            ((20.0, purples), (20.0, greens)),
            ((7.0, purples), (0.0, greens)),
            ((0.0, purples), (4.0, greens)),
            ((1.0, purples), (13.0, greens)),
            ((20.0, [0.0, 100.0]), (20.0, [0.0, 100.0])),
            ((20.0, [70.0, 20.0]), (15.0, [55.0, 90.0])),
        ] {
            let expected = reference(&wide, WIDTH as usize, purple, green);
            let found = run_hues(purple, green, &pixels, whole());
            for (at, (found, expected)) in found.iter().zip(&expected).enumerate() {
                for c in 0..3 {
                    assert!(
                        (f64::from(found[c]) - expected[c]).abs() < 2e-5,
                        "purple {purple:?} green {green:?}, pixel {at}: {found:?} against {expected:?}"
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

    /// A range moved off the fringe's hue leaves it, and one drawn either way round is the same.
    #[test]
    fn a_hue_range_chooses_which_colours_fade() {
        let pixels = picture();
        let fringe = (12 * WIDTH + 16) as usize;
        let purple = |hues| run_hues((20.0, hues), (0.0, [40.0, 60.0]), &pixels, whole());
        assert_eq!(purple([80.0, 100.0])[fringe], pixels[fringe]);
        assert_ne!(purple([20.0, 60.0])[fringe], pixels[fringe]);
        assert_eq!(purple([20.0, 60.0]), purple([60.0, 20.0]));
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
