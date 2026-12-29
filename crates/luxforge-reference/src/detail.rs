//! Independent f64 Detail equations. No production implementation is imported.
//! See `docs/design/detail-study.md` for mappings, support and measured qualification limits.

use crate::colour::{self, Oklab};

pub const DETAIL_DENOISE_HALO_MAX: u32 = 32;
pub const DETAIL_SHARPEN_HALO_MAX: u32 = 16;
pub const NEUTRAL_CHROMA_SNAP: f64 = 1e-6;
/// A photograph's noise by level, the finest first, against that level's own: a demosaiced sensor's
/// noise is not white, and its chroma is blotches several pixels across.
pub const BAND_NOISE_LUMINANCE: [f64; 3] = [1.0, 0.40, 0.17];
pub const BAND_NOISE_CHROMA: [f64; 4] = [1.0, 0.80, 0.50, 0.22];
/// The finest level's threshold in Oklab units at strength 100, and the power of the strength.
pub const LUMINANCE_THRESHOLD: f64 = 0.055;
pub const LUMINANCE_POWER: f64 = 1.5;
pub const CHROMA_THRESHOLD: f64 = 0.04;
pub const CHROMA_POWER: f64 = 0.8;
/// Every threshold follows the lightness under it as a photograph's noise does: scaled by
/// `(TONE_PIVOT / L)^TONE_POWER`, held in a range, with `L` the first level's smoothed lightness.
pub const TONE_PIVOT: f64 = 0.5;
pub const TONE_POWER: f64 = 0.5;
pub const TONE_RANGE: [f64; 2] = [0.7, 3.0];
/// Sharpening's gain at an Amount: `SHARPEN_GAIN * (amount / 100)^SHARPEN_POWER`.
pub const SHARPEN_GAIN: f64 = 3.6;
pub const SHARPEN_POWER: f64 = 1.1;
/// The most sharpening moves a pixel's lightness, approached through `tanh`.
pub const SHARPEN_LIMIT: f64 = 0.11;

/// How much every noise threshold is scaled by where the smoothed lightness is `l`.
pub fn tone(l: f64) -> f64 {
    if l <= 0.0 {
        return TONE_RANGE[1];
    }
    (TONE_PIVOT / l)
        .powf(TONE_POWER)
        .clamp(TONE_RANGE[0], TONE_RANGE[1])
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub sharpening: f64,
    pub radius: f64,
    pub sharpen_detail: f64,
    pub sharpen_masking: f64,
    pub luminance: f64,
    pub luminance_detail: f64,
    pub colour: f64,
    pub colour_detail: f64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            sharpening: 0.0,
            radius: 1.0,
            sharpen_detail: 25.0,
            sharpen_masking: 0.0,
            luminance: 0.0,
            luminance_detail: 50.0,
            colour: 0.0,
            colour_detail: 50.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[f64; 3]>,
}

impl Image {
    pub fn new(width: usize, height: usize, pixels: Vec<[f64; 3]>) -> Self {
        assert!(width > 0 && height > 0);
        assert_eq!(pixels.len(), width * height);
        Self {
            width,
            height,
            pixels,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Kernel {
    pub taps: Vec<(isize, f64)>,
    pub radius: usize,
}

impl Kernel {
    pub fn b3(spacing: usize) -> Self {
        Self {
            taps: [
                (-2, 1.0 / 16.0),
                (-1, 4.0 / 16.0),
                (1, 4.0 / 16.0),
                (2, 1.0 / 16.0),
            ]
            .into_iter()
            .map(|(i, weight)| (i * spacing as isize, weight))
            .collect(),
            radius: spacing * 2,
        }
    }

    pub fn gaussian(sigma: f64) -> Self {
        let radius = (3.0 * sigma).ceil().max(1.0) as usize;
        let weights: Vec<f64> = (-(radius as isize)..=radius as isize)
            .map(|i| {
                if sigma * sigma == 0.0 {
                    f64::from(i == 0)
                } else {
                    (-(i as f64).powi(2) / (2.0 * sigma * sigma)).exp()
                }
            })
            .collect();
        let sum: f64 = weights.iter().sum();
        Self {
            taps: (-(radius as isize)..=radius as isize)
                .filter(|i| *i != 0)
                .map(|i| (i, weights[(i + radius as isize) as usize] / sum))
                .collect(),
            radius,
        }
    }
}

/// Separable difference form, with fixed ascending noncentral tap order.
pub fn smooth(source: &[f64], width: usize, height: usize, x: &Kernel, y: &Kernel) -> Vec<f64> {
    let mut horizontal = vec![0.0; source.len()];
    let mut result = vec![0.0; source.len()];
    for row in 0..height {
        for column in 0..width {
            let at = row * width + column;
            let center = source[at];
            let mut value = center;
            for &(offset, weight) in &x.taps {
                let sample = (column as isize + offset).clamp(0, width as isize - 1) as usize;
                value += weight * (source[row * width + sample] - center);
            }
            horizontal[at] = value;
        }
    }
    for row in 0..height {
        for column in 0..width {
            let at = row * width + column;
            let center = horizontal[at];
            let mut value = center;
            for &(offset, weight) in &y.taps {
                let sample = (row as isize + offset).clamp(0, height as isize - 1) as usize;
                value += weight * (horizontal[sample * width + column] - center);
            }
            result[at] = value;
        }
    }
    result
}

fn sample(plane: &[f64], width: usize, height: usize, x: isize, y: isize) -> f64 {
    plane
        [y.clamp(0, height as isize - 1) as usize * width + x.clamp(0, width as isize - 1) as usize]
}

fn lab_planes(image: &Image) -> [Vec<f64>; 3] {
    let mut planes = std::array::from_fn(|_| Vec::with_capacity(image.pixels.len()));
    for &pixel in &image.pixels {
        let lab = colour::to_oklab(pixel);
        planes[0].push(lab.l);
        planes[1].push(lab.a);
        planes[2].push(lab.b);
    }
    planes
}

fn reconstruct(input: [f64; 3], lab: [f64; 3], delta: [f64; 3]) -> [f64; 3] {
    if delta.iter().all(|v| *v == 0.0) {
        return input;
    }
    let [l, a, b] = std::array::from_fn(|c| lab[c] + delta[c]);
    if a.abs() <= NEUTRAL_CHROMA_SNAP && b.abs() <= NEUTRAL_CHROMA_SNAP {
        [l * l * l; 3]
    } else {
        colour::from_oklab(Oklab { l, a, b })
    }
}

pub fn denoise_halo(scale: [f64; 2], chroma_levels: usize) -> u32 {
    if scale == [1.0, 1.0] {
        return (2 * ((1 << chroma_levels) - 1) + 1) as u32;
    }
    scale
        .into_iter()
        .map(|s| {
            (0..chroma_levels)
                .map(|j| Kernel::gaussian((1 << j) as f64 * s).radius)
                .sum::<usize>()
                + 1
        })
        .max()
        .unwrap() as u32
}

pub fn sharpen_halo(radius: f64, scale: [f64; 2]) -> u32 {
    scale
        .into_iter()
        .map(|s| {
            Kernel::gaussian(radius * s)
                .radius
                .max(Kernel::gaussian(s).radius + 1)
                .max(1)
        })
        .max()
        .unwrap() as u32
}

pub fn denoise(image: &Image, params: Params, scale: [f64; 2], chroma_levels: usize) -> Image {
    if params.luminance == 0.0 && params.colour == 0.0 {
        return image.clone();
    }
    let (width, height) = (image.width, image.height);
    let original = lab_planes(image);
    let mut coarse = original.clone();
    let mut delta: [Vec<f64>; 3] = std::array::from_fn(|_| vec![0.0; image.pixels.len()]);
    let mut scales = Vec::new();
    for (j, &chroma_noise) in BAND_NOISE_CHROMA.iter().enumerate().take(chroma_levels) {
        let spacing = 1 << j;
        let kernels = if scale == [1.0, 1.0] {
            [Kernel::b3(spacing), Kernel::b3(spacing)]
        } else {
            [
                Kernel::gaussian(spacing as f64 * scale[0]),
                Kernel::gaussian(spacing as f64 * scale[1]),
            ]
        };
        let next: [Vec<f64>; 3] =
            std::array::from_fn(|c| smooth(&coarse[c], width, height, &kernels[0], &kernels[1]));
        let band: [Vec<f64>; 3] =
            std::array::from_fn(|c| coarse[c].iter().zip(&next[c]).map(|(a, b)| a - b).collect());
        if j == 0 {
            scales = next[0].iter().map(|&l| tone(l)).collect();
        }
        let thresholds = [
            BAND_NOISE_LUMINANCE.get(j).map_or(0.0, |noise| {
                LUMINANCE_THRESHOLD * (params.luminance / 100.0).powf(LUMINANCE_POWER) * noise
            }),
            CHROMA_THRESHOLD * (params.colour / 100.0).powf(CHROMA_POWER) * chroma_noise,
        ];
        for y in 0..height {
            for x in 0..width {
                let at = y * width + x;
                for (kind, &threshold) in thresholds.iter().enumerate() {
                    if threshold == 0.0 {
                        continue;
                    }
                    let threshold = threshold * scales[at];
                    let mut energy = 0.0;
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            if kind == 0 {
                                energy += sample(
                                    &band[0],
                                    width,
                                    height,
                                    x as isize + dx,
                                    y as isize + dy,
                                )
                                .powi(2);
                            } else {
                                energy += sample(
                                    &band[1],
                                    width,
                                    height,
                                    x as isize + dx,
                                    y as isize + dy,
                                )
                                .powi(2)
                                    + sample(
                                        &band[2],
                                        width,
                                        height,
                                        x as isize + dx,
                                        y as isize + dy,
                                    )
                                    .powi(2);
                            }
                        }
                    }
                    energy /= 9.0;
                    let protection = energy / (energy + (3.0 * threshold).powi(2));
                    let detail = if kind == 0 {
                        params.luminance_detail
                    } else {
                        params.colour_detail
                    } / 100.0;
                    let effective = threshold * (1.0 - detail * protection);
                    // The share of the band taken off: all of it where its energy is noise.
                    let share = effective.powi(2) / (energy + effective.powi(2));
                    let channels = if kind == 0 { 0..1 } else { 1..3 };
                    for c in channels {
                        delta[c][at] -= band[c][at] * share;
                    }
                }
            }
        }
        coarse = next;
    }
    Image::new(
        width,
        height,
        image
            .pixels
            .iter()
            .enumerate()
            .map(|(at, &pixel)| {
                reconstruct(
                    pixel,
                    std::array::from_fn(|c| original[c][at]),
                    std::array::from_fn(|c| delta[c][at]),
                )
            })
            .collect(),
    )
}

pub fn sharpen(image: &Image, params: Params, scale: [f64; 2]) -> Image {
    if params.sharpening == 0.0 {
        return image.clone();
    }
    let (width, height) = (image.width, image.height);
    let planes = lab_planes(image);
    let l = &planes[0];
    let blurred = smooth(
        l,
        width,
        height,
        &Kernel::gaussian(params.radius * scale[0]),
        &Kernel::gaussian(params.radius * scale[1]),
    );
    let guide = smooth(
        l,
        width,
        height,
        &Kernel::gaussian(scale[0]),
        &Kernel::gaussian(scale[1]),
    );
    let theta = 0.01 * (1.0 - params.sharpen_detail / 100.0).powi(2);
    let masking = (params.sharpen_masking / 100.0 * 0.05).powi(2);
    let mut output = image.clone();
    for y in 0..height {
        for x in 0..width {
            let at = y * width + x;
            let residual = l[at] - blurred[at];
            let cored = if residual == 0.0 {
                0.0
            } else {
                residual * residual.powi(2) / (residual.powi(2) + theta.powi(2))
            };
            let dx = 0.5
                * (sample(&guide, width, height, x as isize + 1, y as isize)
                    - sample(&guide, width, height, x as isize - 1, y as isize));
            let dy = 0.5
                * (sample(&guide, width, height, x as isize, y as isize + 1)
                    - sample(&guide, width, height, x as isize, y as isize - 1));
            let e = dx * dx + dy * dy;
            let mask = if masking == 0.0 {
                1.0
            } else {
                e / (e + masking)
            };
            let gain = SHARPEN_GAIN * (params.sharpening / 100.0).powf(SHARPEN_POWER);
            let change = SHARPEN_LIMIT * (gain * cored * mask / SHARPEN_LIMIT).tanh();
            output.pixels[at] = reconstruct(
                image.pixels[at],
                [planes[0][at], planes[1][at], planes[2][at]],
                [change, 0.0, 0.0],
            );
        }
    }
    output
}

pub fn apply(image: &Image, params: Params, scale: [f64; 2]) -> Image {
    sharpen(&denoise(image, params, scale, 4), params, scale)
}

/// Lateral fringe removal (`docs/design/lateral-fringes.md`) of a row-major `pixels` frame `width`
/// wide: the red and blue planes read, by a Catmull-Rom cubic, where each `[shift, curve]` puts
/// them along the radius, in ten-thousandths of the half-diagonal.
pub fn lateral(pixels: &[[f64; 3]], width: usize, red: [f64; 2], blue: [f64; 2]) -> Vec<[f64; 3]> {
    let height = pixels.len() / width;
    let centre = [width as f64 / 2.0, height as f64 / 2.0];
    let half = centre[0].hypot(centre[1]);
    let cubic = |d: f64| match d.abs() {
        d if d < 1.0 => 1.0 - 2.5 * d * d + 1.5 * d * d * d,
        d if d < 2.0 => 2.0 - 4.0 * d + 2.5 * d * d - 0.5 * d * d * d,
        _ => 0.0,
    };
    (0..pixels.len())
        .map(|at| {
            let (x, y) = ((at % width) as f64, (at / width) as f64);
            let (across, down) = (x + 0.5 - centre[0], y + 0.5 - centre[1]);
            let rho = across.hypot(down) / half;
            let plane = |channel: usize, [shift, curve]: [f64; 2]| {
                let stretch = 1.0 + 1e-4 * (shift - curve + curve * rho * rho);
                let sx = centre[0] + across * stretch - 0.5;
                let sy = centre[1] + down * stretch - 0.5;
                let mut sum = 0.0;
                for row in sy.floor() as i64 - 1..=sy.floor() as i64 + 2 {
                    for column in sx.floor() as i64 - 1..=sx.floor() as i64 + 2 {
                        let held = row.clamp(0, height as i64 - 1) as usize * width
                            + column.clamp(0, width as i64 - 1) as usize;
                        sum += cubic(sx - column as f64)
                            * cubic(sy - row as f64)
                            * pixels[held][channel];
                    }
                }
                sum
            };
            [plane(0, red), pixels[at][1], plane(2, blue)]
        })
        .collect()
}

/// Defringe (`docs/design/defringe.md`) of a row-major `pixels` frame `width` wide at full
/// resolution: purple and green chroma faded beside strong edges, by a brute-force window. Each
/// colour is its Amount and the two ends of its hue range.
pub fn defringe(
    pixels: &[[f64; 3]],
    width: usize,
    purple: (f64, [f64; 2]),
    green: (f64, [f64; 2]),
) -> Vec<[f64; 3]> {
    let height = pixels.len() / width;
    let lab: Vec<Oklab> = pixels.iter().map(|p| colour::to_oklab(*p)).collect();
    let smooth = |t: f64| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    lab.iter()
        .enumerate()
        .map(|(at, centre)| {
            let (x, y) = (at % width, at / width);
            let (mut least, mut most) = (centre.l, centre.l);
            for row in y.saturating_sub(3)..=(y + 3).min(height - 1) {
                for column in x.saturating_sub(3)..=(x + 3).min(width - 1) {
                    let l = lab[row * width + column].l;
                    least = least.min(l);
                    most = most.max(l);
                }
            }
            let hue = centre.b.atan2(centre.a);
            let share = [(purple, 305f64, 1.0), (green, 145f64, 2.0)]
                .into_iter()
                .map(|((amount, ends), at_50, step)| {
                    let low = at_50 + (ends[0].min(ends[1]) - 50.0) * step - 5.0;
                    let high = at_50 + (ends[0].max(ends[1]) - 50.0) * step + 5.0;
                    let (middle, half) = ((low + high) / 2.0, (high - low) / 2.0);
                    let cos = |degrees: f64| degrees.to_radians().cos();
                    let near = (hue - middle.to_radians()).cos();
                    let strength = 1.0 - (1.0 - amount / 20.0).powi(2);
                    strength * smooth((near - cos(half + 20.0)) / (cos(half) - cos(half + 20.0)))
                })
                .sum::<f64>()
                .min(1.0)
                * smooth((most - least - 0.10) / 0.20);
            colour::from_oklab(Oklab {
                l: centre.l,
                a: centre.a * (1.0 - share),
                b: centre.b * (1.0 - share),
            })
        })
        .collect()
}
