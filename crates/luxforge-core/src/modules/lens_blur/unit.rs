//! Lens blur's one unit (`docs/design/lens-blur.md`, "Rendering"): two levels of block means, each
//! gathered over a disc whose radius follows the depth, blended by how much blur reaches a pixel.
use super::{depth::DepthMap, gpu};
use crate::{
    Cancel, Error,
    modules::{Global, Parallelism, Planes, PlanesMut, Region, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};
use rayon::prelude::*;
use std::sync::Arc;

/// The largest radius, over the photo's diagonal, at Amount 100.
const RADIUS: f64 = 0.015;
/// The largest radius in pixels, which keeps the reach inside the host's halo.
const MAX_RADIUS: f64 = 350.0;
/// The least radius that shows.
const LEAST_RADIUS: f64 = 0.3;
/// The most blocks a level's radius spans.
const MAX_CELLS: f64 = 14.0;
/// The most blocks the fine of two levels gathers over.
const FINE_CELLS: f32 = 6.0;
/// How sharply a nearer cell is told from one at the same depth.
const NEARER: f32 = 20.0;

/// One level: block means of `step` pixels a side, on the stage's own grid.
#[derive(Clone, Copy, Debug)]
pub(super) struct Level {
    pub step: u32,
    /// The largest radius it gathers over, in blocks.
    pub cap: f32,
    /// How many blocks away it reads.
    pub reach: i32,
    /// The blur in pixels it begins to show at, and one over how much more shows it alone.
    pub show: [f32; 2],
}

#[derive(Debug)]
pub(super) struct LensBlur {
    id: String,
    pub map: Arc<DepthMap>,
    pub stage: Stage,
    /// The largest radius, in pixels of the stage.
    pub radius: f32,
    pub focus: f32,
    /// Half the depth that stays sharp.
    pub half: f32,
    pub levels: Vec<Level>,
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A rectangle of a level's blocks: `x0, y0, width, height`.
#[derive(Clone, Copy)]
struct Cells {
    x0: i32,
    y0: i32,
    width: usize,
    height: usize,
}

impl Cells {
    /// The blocks within `reach` of these on a grid of `grid` blocks.
    fn grown(self, reach: i32, grid: (i32, i32)) -> Self {
        let (x0, y0) = ((self.x0 - reach).max(0), (self.y0 - reach).max(0));
        let x1 = (self.x0 + self.width as i32 + reach).min(grid.0);
        let y1 = (self.y0 + self.height as i32 + reach).min(grid.1);
        Self {
            x0,
            y0,
            width: (x1 - x0) as usize,
            height: (y1 - y0) as usize,
        }
    }
}

/// What a block mean holds, plane by plane: its colour, its nearness and its radius in blocks.
const MEANS: usize = 5;
/// What a gathered block holds: the sum of colour, how far blur reaches it, and the weights.
const GATHERED: usize = 5;

/// Two blocks each side of a rectangle for the bilinear read, and one for a cut block.
fn bound(size: u32, step: u32) -> u64 {
    u64::from(size / step) + 3
}

/// The levels a largest radius of `radius` pixels is gathered at.
fn levels(radius: f64) -> Vec<Level> {
    let mut coarse = 1_u32;
    while radius / f64::from(coarse) > MAX_CELLS {
        coarse *= 2;
    }
    let level = |step: u32, cap: f32, show: [f32; 2]| {
        let cap = cap.min(radius as f32 / step as f32);
        Level {
            step,
            cap,
            reach: cap.ceil() as i32,
            show,
        }
    };
    let fine = (coarse / 4).max(1);
    let width = fine as f32;
    let mut levels = vec![level(
        fine,
        if coarse == fine { f32::MAX } else { FINE_CELLS },
        [0.3, 1.0 / width],
    )];
    if coarse != fine {
        levels.push(level(coarse, f32::MAX, [2.5 * width, 1.0 / (3.5 * width)]));
    }
    levels
}

impl LensBlur {
    /// `None` when the blur is too small to show; `shaped` for a GPU plan's drafted layer, which
    /// is then an identity of the same shape.
    pub fn new(
        id: &str,
        map: Arc<DepthMap>,
        [amount, focus, range]: [f64; 3],
        stage: Stage,
        shaped: bool,
    ) -> Option<Self> {
        let diagonal = f64::from(stage.width).hypot(f64::from(stage.height));
        let mut radius = (amount / 100.0 * RADIUS * diagonal).min(MAX_RADIUS);
        if radius < LEAST_RADIUS {
            if !shaped {
                return None;
            }
            radius = 0.0;
        }
        Some(Self {
            id: id.to_owned(),
            map,
            stage,
            radius: radius as f32,
            focus: (focus / 100.0) as f32,
            half: (range / 200.0) as f32,
            levels: levels(radius),
        })
    }

    #[cfg(test)]
    pub fn set_radius(&mut self, radius: f64) {
        (self.radius, self.levels) = (radius as f32, levels(radius));
    }

    fn halo_of(&self) -> u32 {
        self.levels
            .iter()
            .map(|level| (level.reach as u32 + 2) * level.step)
            .max()
            .unwrap_or(0)
    }

    /// The radius of the blur at a nearness, in pixels.
    fn radius_at(&self, depth: f32) -> f32 {
        self.radius * (2.0 * ((depth - self.focus).abs() - self.half).max(0.0)).min(1.0)
    }

    /// The blocks of `level` a bilinear read over `out` touches.
    fn read(&self, level: Level, out: Region) -> Cells {
        let axis = |from: u32, to: u32, size: u32| {
            let last = size.div_ceil(level.step) as i32 - 1;
            // The block whose centre is at or before the pixel's.
            let step = level.step as i32;
            let at = |p: u32| (2 * p as i32 + 1 - step).div_euclid(2 * step);
            let first = at(from).clamp(0, last);
            (first, (at(to - 1) + 1).clamp(0, last) - first + 1)
        };
        let (x0, width) = axis(out.x0, out.x1(), self.stage.width);
        let (y0, height) = axis(out.y0, out.y1(), self.stage.height);
        Cells {
            x0,
            y0,
            width: width as usize,
            height: height as usize,
        }
    }

    fn means(
        &self,
        level: Level,
        cells: Cells,
        input: &Planes<'_>,
        out: &mut [f32],
        parallelism: Parallelism,
        cancel: &Cancel,
    ) {
        let step = level.step;
        let left = input.region().x0;
        let (width, height) = (self.stage.width, self.stage.height);
        rows(out, MEANS * cells.width, parallelism, |row, line| {
            if cancel.is_cancelled() {
                return;
            }
            line.fill(0.0);
            let cy = (cells.y0 as usize + row) as u32;
            let ys = cy * step..((cy + 1) * step).min(height);
            let down = ys.len();
            for y in ys {
                let source = input.row(i64::from(y));
                for (channel, plane) in source.into_iter().enumerate() {
                    let sums = &mut line[channel * cells.width..][..cells.width];
                    for (column, sum) in sums.iter_mut().enumerate() {
                        let x = (cells.x0 as usize + column) as u32 * step;
                        let end = (x + step).min(width);
                        for value in &plane[(x - left) as usize..(end - left) as usize] {
                            *sum += value;
                        }
                    }
                }
            }
            for column in 0..cells.width {
                let cx = (cells.x0 as usize + column) as u32;
                let across = ((cx + 1) * step).min(width) - cx * step;
                let share = 1.0 / (across as usize * down) as f32;
                for channel in 0..3 {
                    line[channel * cells.width + column] *= share;
                }
                let centre = |c: u32, size: u32| (c as f32 + 0.5) * step as f32 / size as f32;
                let depth = self.map.at(centre(cx, width), centre(cy, height));
                line[3 * cells.width + column] = depth;
                line[4 * cells.width + column] =
                    (self.radius_at(depth) / step as f32).min(level.cap);
            }
        });
    }

    /// Gather `means` over each block of `to`.
    #[allow(clippy::too_many_arguments)]
    fn gather(
        &self,
        level: Level,
        from: Cells,
        means: &[f32],
        to: Cells,
        out: &mut [f32],
        parallelism: Parallelism,
        cancel: &Cancel,
    ) {
        let reach = level.reach;
        let plane =
            |row: usize, plane: usize| &means[(row * MEANS + plane) * from.width..][..from.width];
        rows(out, GATHERED * to.width, parallelism, |row, line| {
            if cancel.is_cancelled() {
                return;
            }
            line.fill(0.0);
            let (red, rest) = line.split_at_mut(to.width);
            let (green, rest) = rest.split_at_mut(to.width);
            let (blue, rest) = rest.split_at_mut(to.width);
            let (reached, total) = rest.split_at_mut(to.width);
            let y = to.y0 + row as i32;
            let inset = (to.x0 - from.x0) as usize;
            let own = (y - from.y0) as usize;
            let depth = &plane(own, 3)[inset..][..to.width];
            let radius = &plane(own, 4)[inset..][..to.width];
            reached.copy_from_slice(radius);
            for dy in -reach..=reach {
                let line = y + dy - from.y0;
                if line < 0 || line >= from.height as i32 {
                    continue;
                }
                let line = line as usize;
                for dx in -reach..=reach {
                    let distance = ((dx * dx + dy * dy) as f32).sqrt();
                    if distance >= level.cap + 0.5 {
                        continue;
                    }
                    // The blocks whose neighbour at `dx` is on the grid.
                    let shift = to.x0 + dx - from.x0;
                    let first = (-shift).max(0) as usize;
                    let last = (from.width as i32 - shift).clamp(0, to.width as i32) as usize;
                    if first >= last {
                        continue;
                    }
                    let n = last - first;
                    let there = |p: usize| &plane(line, p)[(shift + first as i32) as usize..][..n];
                    let source = [there(0), there(1), there(2)];
                    let (far, wide) = (there(3), there(4));
                    let (depth, radius) = (&depth[first..last], &radius[first..last]);
                    let (red, green, blue) = (
                        &mut red[first..last],
                        &mut green[first..last],
                        &mut blue[first..last],
                    );
                    let (reached, total) = (&mut reached[first..last], &mut total[first..last]);
                    for i in 0..n {
                        let nearer = ((far[i] - depth[i]) * NEARER).clamp(0.0, 1.0);
                        let disc = nearer * wide[i] + (1.0 - nearer) * wide[i].min(radius[i]);
                        let area = wide[i].max(0.5);
                        let weight = (disc + 0.5 - distance).clamp(0.0, 1.0) / (area * area);
                        red[i] += weight * source[0][i];
                        green[i] += weight * source[1][i];
                        blue[i] += weight * source[2][i];
                        total[i] += weight;
                        let spill =
                            nearer * (wide[i] + 0.5 - distance).clamp(0.0, 1.0) * wide[i].min(3.0);
                        reached[i] = reached[i].max(spill);
                    }
                }
            }
            for i in 0..to.width {
                // The block's own weight is above zero, so the sum is.
                let share = 1.0 / total[i];
                red[i] *= share;
                green[i] *= share;
                blue[i] *= share;
                reached[i] *= level.step as f32;
            }
        });
    }
}

/// `body` over each row of `out`, `length` values long.
fn rows(
    out: &mut [f32],
    length: usize,
    parallelism: Parallelism,
    body: impl Fn(usize, &mut [f32]) + Sync + Send,
) {
    let run = |(row, line): (usize, &mut [f32])| body(row, line);
    match parallelism {
        Parallelism::Serial => out.chunks_mut(length).enumerate().for_each(run),
        Parallelism::Pool => out.par_chunks_mut(length).enumerate().for_each(run),
    }
}

impl SpatialUnit for LensBlur {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "lens-blur",
            [self.stage.width, self.stage.height].map(u64::from),
        )
        .with_words([self.radius, self.focus, self.half].map(|v| u64::from(v.to_bits())))
        .with_words(self.id.bytes().map(u64::from))
    }

    fn halo(&self, _: Stage) -> u32 {
        self.halo_of()
    }

    fn scratch_bytes(&self, region: Stage) -> u64 {
        self.levels
            .iter()
            .map(|level| {
                let cells = bound(region.width, level.step) * bound(region.height, level.step);
                cells * 4 * (MEANS + GATHERED) as u64
            })
            .sum()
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
        let out = output.region();
        if out.is_empty() {
            return Ok(());
        }
        let mut rest = scratch;
        let mut take = |count: usize| {
            let (taken, left) = std::mem::take(&mut rest)
                .split_at_mut_checked(count)
                .ok_or_else(|| Error::internal("lens blur was given too little scratch"))?;
            rest = left;
            Ok::<_, Error>(taken)
        };
        let mut gathered: Vec<(Level, Cells, &[f32])> = Vec::with_capacity(self.levels.len());
        for &level in &self.levels {
            let grid = (
                self.stage.width.div_ceil(level.step) as i32,
                self.stage.height.div_ceil(level.step) as i32,
            );
            let to = self.read(level, out);
            let from = to.grown(level.reach, grid);
            let means = take(MEANS * from.width * from.height)?;
            self.means(level, from, input, means, parallelism, cancel);
            cancel.check()?;
            let blurred = take(GATHERED * to.width * to.height)?;
            self.gather(level, from, means, to, blurred, parallelism, cancel);
            cancel.check()?;
            gathered.push((level, to, blurred));
        }
        let given = input.region().x0;
        output.for_rows(parallelism, |y, red, green, blue| {
            let source = input.row(i64::from(y));
            for column in 0..red.len() {
                let x = out.x0 + column as u32;
                let from = (x - given) as usize;
                let mut rgb = [source[0][from], source[1][from], source[2][from]];
                for &(level, cells, values) in &gathered {
                    // The four blocks around the pixel, held inside the ones gathered.
                    let axis = |p: u32, first: i32, count: usize| {
                        let at = (p as f32 + 0.5) / level.step as f32 - 0.5;
                        let low = at.floor();
                        let held = |c: i32| (c - first).clamp(0, count as i32 - 1) as usize;
                        (held(low as i32), held(low as i32 + 1), at - low)
                    };
                    let (x0, x1, fx) = axis(x, cells.x0, cells.width);
                    let (y0, y1, fy) = axis(y, cells.y0, cells.height);
                    let read = |plane: usize| {
                        let row = |r: usize| &values[(r * GATHERED + plane) * cells.width..];
                        let (top, bottom) = (row(y0), row(y1));
                        (top[x0] * (1.0 - fx) + top[x1] * fx) * (1.0 - fy)
                            + (bottom[x0] * (1.0 - fx) + bottom[x1] * fx) * fy
                    };
                    let share = smoothstep((read(3) - level.show[0]) * level.show[1]);
                    if share > 0.0 {
                        for (c, value) in rgb.iter_mut().enumerate() {
                            *value += share * (read(c) - *value);
                        }
                    }
                }
                [red[column], green[column], blue[column]] = rgb;
            }
        });
        cancel.check()
    }

    fn gpu(&self) -> Option<GpuSpatialUnit> {
        Some(gpu::describe(self))
    }

    fn is_finite(&self) -> bool {
        [self.radius, self.focus, self.half]
            .iter()
            .all(|value| value.is_finite())
    }

    fn describe(&self) -> String {
        format!(
            "lens blur({}, radius {}, focus {}, half range {})",
            self.id, self.radius, self.focus, self.half
        )
    }
}
