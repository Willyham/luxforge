//! Lens blur's reference (`docs/design/lens-blur.md`, "Rendering"), written from its equations and
//! not from the production unit: every block, tap and pixel in `f64`, the whole frame at once.

/// The largest radius in pixels, the nearness in focus and how much of the depth stays sharp.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub radius: f64,
    pub focus: f64,
    pub range: f64,
}

/// The nearness of a `u16` map at `(u, v)`, the photo's sides being 1.
fn nearness(map: &[u16], (width, height): (usize, usize), u: f64, v: f64) -> f64 {
    let mut sum = 0.0;
    // Tent weights over every cell the sample lies between, each axis held to the cells' centres.
    let x = (u * width as f64 - 0.5).clamp(0.0, (width - 1) as f64);
    let y = (v * height as f64 - 0.5).clamp(0.0, (height - 1) as f64);
    for row in y.floor() as usize..=y.ceil() as usize {
        for column in x.floor() as usize..=x.ceil() as usize {
            let weight = (1.0 - (x - column as f64).abs()) * (1.0 - (y - row as f64).abs());
            sum += weight * f64::from(map[row * width + column]) / 65535.0;
        }
    }
    sum
}

/// One gathered block: its colour and how far blur reaches it, in pixels.
#[derive(Clone, Copy)]
struct Gathered {
    rgb: [f64; 3],
    reached: f64,
}

struct Grid {
    width: usize,
    height: usize,
    cells: Vec<Gathered>,
}

/// The photo's blocks of `step` pixels a side, each gathered over discs of at most `cap` blocks.
fn level(
    photo: &[[f64; 3]],
    (width, height): (usize, usize),
    map: &[u16],
    map_size: (usize, usize),
    settings: Settings,
    (step, cap): (usize, f64),
) -> Grid {
    let (columns, rows) = (width.div_ceil(step), height.div_ceil(step));
    let mut blocks = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            let (mut sum, mut count) = ([0.0; 3], 0.0);
            for y in (row * step..(row + 1) * step).filter(|y| *y < height) {
                for x in (column * step..(column + 1) * step).filter(|x| *x < width) {
                    for (sum, value) in sum.iter_mut().zip(photo[y * width + x]) {
                        *sum += value;
                    }
                    count += 1.0;
                }
            }
            let depth = nearness(
                map,
                map_size,
                (column as f64 + 0.5) * step as f64 / width as f64,
                (row as f64 + 0.5) * step as f64 / height as f64,
            );
            let out = ((depth - settings.focus).abs() - settings.range / 2.0).max(0.0);
            let radius = settings.radius * (2.0 * out).min(1.0) / step as f64;
            blocks.push((sum.map(|sum| sum / count), depth, radius.min(cap)));
        }
    }
    let mut cells = Vec::new();
    for row in 0..rows as i64 {
        for column in 0..columns as i64 {
            let (_, depth, radius) = blocks[(row * columns as i64 + column) as usize];
            let (mut rgb, mut total, mut reached) = ([0.0; 3], 0.0, radius);
            for (at, &(colour, its_depth, its_radius)) in blocks.iter().enumerate() {
                let (x, y) = ((at % columns) as i64 - column, (at / columns) as i64 - row);
                let distance = ((x * x + y * y) as f64).sqrt();
                let nearer = (20.0 * (its_depth - depth)).clamp(0.0, 1.0);
                let disc = nearer * its_radius + (1.0 - nearer) * its_radius.min(radius);
                let weight = (disc + 0.5 - distance).clamp(0.0, 1.0) / its_radius.max(0.5).powi(2);
                for (rgb, value) in rgb.iter_mut().zip(colour) {
                    *rgb += weight * value;
                }
                total += weight;
                let spill = (its_radius + 0.5 - distance).clamp(0.0, 1.0) * its_radius.min(3.0);
                reached = reached.max(nearer * spill);
            }
            cells.push(Gathered {
                rgb: rgb.map(|sum| sum / total),
                reached: reached * step as f64,
            });
        }
    }
    Grid {
        width: columns,
        height: rows,
        cells,
    }
}

/// The photo with each level laid over it where blur reaches.
pub fn render(
    photo: &[[f64; 3]],
    size: (usize, usize),
    map: &[u16],
    map_size: (usize, usize),
    settings: Settings,
) -> Vec<[f64; 3]> {
    let mut coarse = 1;
    while settings.radius / coarse as f64 > 14.0 {
        coarse *= 2;
    }
    let fine = (coarse / 4).max(1);
    let own = |step, cap| {
        (
            step,
            level(photo, size, map, map_size, settings, (step, cap)),
        )
    };
    let ramp = |from: f64, width: f64, value: f64| {
        let t = ((value - from) / width).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let f = fine as f64;
    let levels = if coarse == fine {
        vec![(own(fine, f64::INFINITY), 0.3, f)]
    } else {
        vec![
            (own(fine, 6.0), 0.3, f),
            (own(coarse, f64::INFINITY), 2.5 * f, 3.5 * f),
        ]
    };
    let mut out = photo.to_vec();
    for (at, pixel) in out.iter_mut().enumerate() {
        let (x, y) = ((at % size.0) as f64 + 0.5, (at / size.0) as f64 + 0.5);
        for ((step, grid), from, width) in &levels {
            let (u, v) = (x / *step as f64 - 0.5, y / *step as f64 - 0.5);
            let (mut rgb, mut reached) = ([0.0; 3], 0.0);
            for (dy, dx) in [(0.0, 0.0), (0.0, 1.0), (1.0, 0.0), (1.0, 1.0)] {
                let (column, row) = (u.floor() + dx, v.floor() + dy);
                let weight = (1.0 - (u - column).abs()) * (1.0 - (v - row).abs());
                let held = |n: f64, count: usize| n.clamp(0.0, (count - 1) as f64) as usize;
                let cell =
                    grid.cells[held(row, grid.height) * grid.width + held(column, grid.width)];
                for (rgb, value) in rgb.iter_mut().zip(cell.rgb) {
                    *rgb += weight * value;
                }
                reached += weight * cell.reached;
            }
            let share = ramp(*from, *width, reached);
            for (value, blur) in pixel.iter_mut().zip(rgb) {
                *value += share * (blur - *value);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flat photo stays flat, and an even depth in focus leaves any photo alone.
    #[test]
    fn a_flat_photo_and_a_photo_in_focus_are_unchanged() {
        let settings = Settings {
            radius: 20.0,
            focus: 0.5,
            range: 0.1,
        };
        let flat = vec![[0.25, 0.5, 0.75]; 24 * 18];
        let slope: Vec<u16> = (0..12).map(|i| i * 5900).collect();
        for pixel in render(&flat, (24, 18), &slope, (4, 3), settings) {
            for (value, expected) in pixel.iter().zip(flat[0]) {
                assert!((value - expected).abs() < 1e-12);
            }
        }
        let photo: Vec<[f64; 3]> = (0..24 * 18).map(|i| [f64::from(i % 7); 3]).collect();
        assert_eq!(
            render(&photo, (24, 18), &[32768; 4], (2, 2), settings),
            photo
        );
    }
}
