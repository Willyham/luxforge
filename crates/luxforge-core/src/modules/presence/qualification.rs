//! Qualification only: the Presence CPU filters over whole frames, for the desktop's per-filter
//! readback tests, which hold each GPU kernel to the CPU filter it transcribes on synthetic planes
//! (`docs/design/gpu-preview.md`, "Qualifying a program").
//!
//! Each function runs the production filter in `filters.rs` over one whole frame as one tile, in
//! `f32` with the CPU's own `f64` running sums. Built only with the core's `qualification`
//! feature, which only a `[dev-dependencies]` table may turn on (`cargo xtask check-repository`),
//! so no build of a binary has it.
use super::{
    dehaze,
    filters::{self, Geometry, PlaneMut, Rect, Scratch},
};
use crate::{
    Cancel,
    modules::{Parallelism, Region, SpatialUnit, Stage},
};

/// Every regularization and limit the units hold, for a test's cases.
pub const EPS_TEXTURE: f32 = super::texture::EPS_TEXTURE;
pub const EPS_CLARITY: [f32; 2] = [super::clarity::EPS_POS, super::clarity::EPS_NEG];
pub const EPS_DEHAZE: f32 = super::dehaze::EPS_DEHAZE;
pub const LIMIT_TEXTURE: f32 = super::texture::LIMIT_TEXTURE;
pub const LIMIT_CLARITY: f32 = super::clarity::LIMIT_CLARITY;

fn frame(width: u32, height: u32) -> (Geometry, Rect) {
    let rect = Rect::frame(i64::from(width), i64::from(height));
    (Geometry::new(rect.x1, rect.y1, rect), rect)
}

fn plane<'a>(values: &'a mut [f32], width: u32, height: u32) -> PlaneMut<'a> {
    let (geometry, rect) = frame(width, height);
    PlaneMut::over(values, geometry, rect).expect("a whole frame's plane")
}

/// The box mean of radius `r` over a `width × height` plane, edge-clamped.
pub fn box_mean(width: u32, height: u32, values: &[f32], r: u32) -> Vec<f32> {
    let mut source = values.to_vec();
    let mut out = vec![0.0; values.len()];
    let mut temp = vec![0.0; values.len()];
    let source = plane(&mut source, width, height);
    let mut dst = plane(&mut out, width, height);
    filters::box_mean(
        &source.as_plane(),
        i64::from(r),
        &mut dst,
        &mut temp,
        Parallelism::Serial,
    )
    .expect("the box mean's planes");
    out
}

/// The box minimum of radius `r`.
pub fn box_min(width: u32, height: u32, values: &[f32], r: u32) -> Vec<f32> {
    let mut source = values.to_vec();
    let mut out = vec![0.0; values.len()];
    let mut temp = vec![0.0; values.len()];
    let source = plane(&mut source, width, height);
    let mut dst = plane(&mut out, width, height);
    filters::box_min(
        &source.as_plane(),
        i64::from(r),
        &mut dst,
        &mut temp,
        Parallelism::Serial,
    )
    .expect("the box minimum's planes");
    out
}

/// The box maximum of radius `r`.
pub fn box_max(width: u32, height: u32, values: &[f32], r: u32) -> Vec<f32> {
    let mut source = values.to_vec();
    let mut out = vec![0.0; values.len()];
    let mut temp = vec![0.0; values.len()];
    let source = plane(&mut source, width, height);
    let mut dst = plane(&mut out, width, height);
    filters::box_max(
        &source.as_plane(),
        i64::from(r),
        &mut dst,
        &mut temp,
        Parallelism::Serial,
    )
    .expect("the box maximum's planes");
    out
}

/// The smoothed coefficients `[mean(a), mean(b)]` of the self-guided smoother of radius `r` and
/// regularization `eps`.
pub fn guided_self_coefficients(
    width: u32,
    height: u32,
    values: &[f32],
    r: u32,
    eps: f32,
) -> [Vec<f32>; 2] {
    let mut source = values.to_vec();
    let mut out = [vec![0.0; values.len()], vec![0.0; values.len()]];
    let mut scratch = vec![0.0; values.len() * filters::SELF_COEFFICIENT_PLANES];
    let source = plane(&mut source, width, height);
    let [mean_a, mean_b] = &mut out;
    filters::guided_self_coefficients(
        &source.as_plane(),
        i64::from(r),
        eps,
        (
            &mut plane(mean_a, width, height),
            &mut plane(mean_b, width, height),
        ),
        &mut Scratch::new(&mut scratch),
        Parallelism::Serial,
    )
    .expect("the smoother's planes");
    out
}

/// The smoothed coefficients `[mean(a), mean(b)]` of the guided filter of `input` under `guide`.
pub fn guided_coefficients(
    width: u32,
    height: u32,
    guide: &[f32],
    input: &[f32],
    r: u32,
    eps: f32,
) -> [Vec<f32>; 2] {
    let (mut guide, mut input) = (guide.to_vec(), input.to_vec());
    let mut out = [vec![0.0; guide.len()], vec![0.0; guide.len()]];
    let mut scratch = vec![0.0; guide.len() * filters::GUIDED_COEFFICIENT_PLANES];
    let guide = plane(&mut guide, width, height);
    let input = plane(&mut input, width, height);
    let [mean_a, mean_b] = &mut out;
    filters::guided_coefficients(
        &guide.as_plane(),
        &input.as_plane(),
        i64::from(r),
        eps,
        (
            &mut plane(mean_a, width, height),
            &mut plane(mean_b, width, height),
        ),
        &mut Scratch::new(&mut scratch),
        Parallelism::Serial,
    )
    .expect("the guided filter's planes");
    out
}

/// The block mean by `s` anchored at the origin, partial blocks over their own pixels: the reduced
/// plane's width, height and values.
pub fn downsample(width: u32, height: u32, values: &[f32], s: u32) -> (u32, u32, Vec<f32>) {
    let (reduced_width, reduced_height) =
        filters::reduced_frame(i64::from(width), i64::from(height), i64::from(s));
    let mut source = values.to_vec();
    let mut out = vec![0.0; (reduced_width * reduced_height) as usize];
    let source = plane(&mut source, width, height);
    let reduced = Rect::frame(reduced_width, reduced_height);
    let mut dst = PlaneMut::over(
        &mut out,
        Geometry::new(reduced_width, reduced_height, reduced),
        reduced,
    )
    .expect("the reduced plane");
    filters::downsample(
        &source.as_plane(),
        i64::from(s),
        &mut dst,
        Parallelism::Serial,
    );
    (reduced_width as u32, reduced_height as u32, out)
}

/// A guided filter's `coefficients` on a `reduced_width × reduced_height` grid, upsampled by `s`
/// and applied to the `width × height` `guide`.
pub fn upsample_guided(
    width: u32,
    height: u32,
    reduced_width: u32,
    reduced_height: u32,
    coefficients: [&[f32]; 2],
    guide: &[f32],
    s: u32,
) -> Vec<f32> {
    let [mut a, mut b] = coefficients.map(<[f32]>::to_vec);
    let mut out = guide.to_vec();
    filters::upsample_guided(
        [
            &plane(&mut a, reduced_width, reduced_height).as_plane(),
            &plane(&mut b, reduced_width, reduced_height).as_plane(),
        ],
        i64::from(s),
        &mut plane(&mut out, width, height),
        Parallelism::Serial,
    );
    out
}

/// The compressive soft clip.
pub fn soft_clip(raw: f32, encoded: f32, limit: f32) -> f32 {
    filters::soft_clip(raw, encoded, limit)
}

/// The encoded luminance the luminance units work in.
pub fn encoded_luminance(rgb: [f32; 3]) -> f32 {
    filters::encoded_luminance(rgb)
}

/// Dehaze's atmospheric light over a `width × height` stage of planar linear RGB (one red plane,
/// then green, then blue): the host's 1/16 reduction of it and the unit's own preparation, as a
/// render prepares it on a store miss.
pub fn atmosphere(width: u32, height: u32, planes: &[f32]) -> [f64; 3] {
    let stage = Stage { width, height };
    let len = (width * height) as usize;
    let reduction = crate::render::spatial::build_reduction_cancellable(
        stage,
        &Cancel::never(),
        |region: Region, out: &mut [f32]| {
            let count = region.pixels() as usize;
            for (row, y) in (region.y0..region.y1()).enumerate() {
                for (column, x) in (region.x0..region.x1()).enumerate() {
                    let at = (y * width + x) as usize;
                    let index = row * region.width as usize + column;
                    for channel in 0..3 {
                        out[channel * count + index] = planes[channel * len + at];
                    }
                }
            }
            Ok(())
        },
    )
    .expect("the reduction");
    let unit = dehaze::Dehaze::new(100.0, width.max(height));
    let global = unit.prepare(&reduction).expect("an atmospheric light");
    let values = global.values();
    [values[0], values[1], values[2]]
}
