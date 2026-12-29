//! The Presence units on the GPU: the program in `presence.wgsl` and the passes, planes and words
//! each unit describes for it (`docs/design/gpu-preview.md`, "Spatial programs").
//!
//! Each description is the CPU unit's own structure, pass for pass: Texture's
//! self-guided smoother of the encoded luminance at full resolution; Clarity's 4x reduction of it, one
//! self-guided smoother's coefficients there and their upsample under the pixel's own guide;
//! Dehaze's 4x reduction of the colour normalized by the atmospheric light its light link computes
//! from the whole stage, the dark channel's opening, the coefficients of the transmission's
//! guided refinement and their upsample. Every coefficient the description writes is a word holding
//! the `f32` the CPU unit holds.
//!
//! **Box means are running sums reseeded each [`RUN`] outputs.** Each invocation seeds its run with
//! a direct sum over the window, then adds the entering value and subtracts the leaving one, in
//! `f32`. The drift a running sum carries grows with the run, not the row, so reseeding bounds it
//! without the extra plane and passes a two-level prefix sum would need; the per-filter readback
//! tests measure it against the CPU's `f64` running sums at several run lengths.
use super::{clarity, dehaze, texture};
use crate::{
    GpuProgram, GpuProgramKind,
    render::gpu::{
        GpuApply, GpuLightPasses, GpuPass, GpuPassShape, GpuPlane, GpuPlaneFormat, GpuPlaneSize,
        GpuSpatialUnit, Word, Words,
    },
};

/// The Presence program: every kernel and apply its three units describe. Enabled: every Presence
/// combination the corpus holds met the spatial limits at Fit on the M4 (`gpu_presence_corpus_at_fit`).
pub static PRESENCE_PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_presence",
    source: include_str!("presence.wgsl"),
    kind: GpuProgramKind::Spatial,
    words: 0,
    enabled: true,
};

/// How many outputs one invocation of a box mean's pass computes from one seed.
pub(crate) const RUN: u32 = 16;

// The kernels' forms and finishes, as `presence.wgsl` names them.
const FORM_PLANE: u32 = 0;
const FORM_SQUARE: u32 = 1;
const FORM_GUIDED: u32 = 3;
const FINISH_MEAN: u32 = 0;
const FINISH_SELF: u32 = 1;
const FINISH_GUIDED: u32 = 2;
const FINISH_RESIDUAL: u32 = 3;
// The box extremes' forms: the smallest of the window or the largest.
const EXTREME_LEAST: u32 = 0;
const EXTREME_MOST: u32 = 1;
const REDUCE_ENCODED: u32 = 0;
const REDUCE_DEHAZE: u32 = 1;
/// The colour's block means beside each block's channel minimum over the whole stage's grid: a
/// light link's reduction, whose plane is the stage's block means whichever tile of it the boundary
/// holds.
const REDUCE_BLOCKS: u32 = 4;
// Dehaze's apply: deepen the veil, remove it, or, for an amount of 0, nothing.
const DEHAZE_ADD: u32 = 0;
const DEHAZE_REMOVE: u32 = 1;
const DEHAZE_NONE: u32 = 2;

const ACROSS: GpuPassShape = GpuPassShape::Texels { span: [RUN, 1] };
const DOWN: GpuPassShape = GpuPassShape::Texels { span: [1, RUN] };
const EACH: GpuPassShape = GpuPassShape::Texels { span: [1, 1] };

fn plane(format: GpuPlaneFormat, reduction: u32, scratch: bool) -> GpuPlane {
    GpuPlane {
        format,
        size: GpuPlaneSize::Reduced(reduction),
        scratch,
    }
}

/// A pass of `kernel`, which `reads` its unit's input or only planes.
fn pass(
    kernel: &'static str,
    inputs: &[usize],
    output: usize,
    words: usize,
    shape: GpuPassShape,
    reads: bool,
) -> GpuPass {
    GpuPass {
        kernel,
        inputs: inputs.to_vec(),
        output,
        words,
        source: 0,
        shape,
        reads_source: reads,
        unit: 0,
    }
}

fn radius(r: i64) -> u32 {
    u32::try_from(r).expect("a presence radius is a small positive integer")
}

/// What the last pass of a self-guided smoother stores.
#[derive(Clone, Copy)]
enum Last {
    /// The guide less the smoothed value: Texture's residual, so its smoother is never held.
    Residual,
    /// The smoothed coefficients `(mean a, mean b)`, for an apply to upsample under its own guide:
    /// Clarity's, on its reduced grid.
    Coefficients,
}

/// The four passes of one self-guided smoother of radius `r`, from the horizontal pass over the
/// plane `source` to `output`, through the planes `sums` and `coefficients`:
///
/// ```text
/// sums         = mean_x(I, I^2)          coefficients = finish_self(mean_y(sums))
/// sums         = mean_x(coefficients)    output       = mean_y(sums).b + mean_y(sums).a * I
/// ```
///
/// A smoother that ends in its coefficients stores the last `mean_y(sums)` itself.
#[allow(clippy::too_many_arguments)]
fn guided_self(
    words: &mut Words,
    passes: &mut Vec<GpuPass>,
    source: usize,
    r: u32,
    eps: f32,
    sums: usize,
    coefficients: usize,
    output: usize,
    last: Last,
) {
    // The last pass reads, beside its sums, the guide plane, or nothing where it ends in the
    // coefficients.
    let (finish, beside) = match last {
        Last::Residual => (FINISH_RESIDUAL, vec![source]),
        Last::Coefficients => (FINISH_MEAN, Vec::new()),
    };
    let w = words.push(&[Word::U(FORM_SQUARE), Word::U(r), Word::U(RUN)]);
    passes.push(pass("lf_presence_sum_x", &[source], sums, w, ACROSS, false));
    let w = words.push(&[Word::U(FINISH_SELF), Word::U(r), Word::U(RUN), Word::F(eps)]);
    passes.push(pass(
        "lf_presence_sum_y",
        &[sums],
        coefficients,
        w,
        DOWN,
        false,
    ));
    let w = words.push(&[Word::U(FORM_PLANE), Word::U(r), Word::U(RUN)]);
    passes.push(pass(
        "lf_presence_sum_x",
        &[coefficients],
        sums,
        w,
        ACROSS,
        false,
    ));
    let w = words.push(&[Word::U(finish), Word::U(r), Word::U(RUN), Word::F(0.0)]);
    let mut smooth = vec![sums];
    smooth.extend(beside);
    passes.push(pass("lf_presence_sum_y", &smooth, output, w, DOWN, false));
}

/// Texture: the encoded luminance of the input, which one pass writes and every later one reads, so
/// the input and the applies of the units before it are evaluated once a pixel; the self-guided
/// smoother of it at full resolution, whose last pass writes the residual against it; and the apply
/// reading that. The operation holds four full-resolution planes, 24 bytes a pixel, and keeps only
/// the residual's 4: the encoded input, the running sums and the coefficients are scratch. The
/// coefficients and the residual are planes half precision holds, which take `rg32float` and
/// `r32float` of their own since `rgba16float` saves nothing under three channels; the encoded input
/// and its running sums stay `f32` in any case, since the variance the vertical pass takes from
/// the sums cancels.
pub(super) fn texture(unit: &texture::Texture) -> GpuSpatialUnit {
    let (encoded, sums, coefficients, residual) = (0, 1, 2, 3);
    let planes = vec![
        // The input's encoded luminance.
        plane(GpuPlaneFormat::Scalar, 1, true),
        // The running sums' horizontal means, which the vertical pass's variance cancels.
        plane(GpuPlaneFormat::Pair, 1, true),
        plane(GpuPlaneFormat::HalfPair, 1, true),
        // The residual the apply reads.
        plane(GpuPlaneFormat::HalfScalar, 1, false),
    ];
    let mut words = Words::default();
    // Its kernel reads no words; it names one of its own, so no other's change runs it again.
    let w = words.push(&[Word::U(0)]);
    let mut passes = vec![pass(
        "lf_presence_encode_input",
        &[],
        encoded,
        w,
        EACH,
        true,
    )];
    guided_self(
        &mut words,
        &mut passes,
        encoded,
        radius(unit.radius()),
        texture::EPS_TEXTURE,
        sums,
        coefficients,
        residual,
        Last::Residual,
    );
    let apply = words.push(&[Word::F(unit.gain()), Word::F(texture::LIMIT_TEXTURE)]);
    GpuSpatialUnit {
        program: &PRESENCE_PROGRAM,
        words: words.into_inner(),
        planes,
        passes,
        apply: GpuApply {
            function: "lf_presence_texture",
            planes: vec![residual],
            words: apply,
            // A zero gain returns the input before the residual is read.
            identity: unit.gain() == 0.0,
        },
        block: None,
    }
}

/// Clarity: the encoded input reduced 4x, one self-guided smoother's coefficients there, the apply
/// upsampling them under the pixel's own encoded luminance.
pub(super) fn clarity(unit: &clarity::Clarity) -> GpuSpatialUnit {
    let s = clarity::REDUCTION as u32;
    let (reduced, sums, coefficients, smoothed) = (0, 1, 2, 3);
    let planes = vec![
        plane(GpuPlaneFormat::Scalar, s, true),
        plane(GpuPlaneFormat::Pair, s, true),
        plane(GpuPlaneFormat::Pair, s, true),
        plane(GpuPlaneFormat::Pair, s, false),
    ];
    let mut words = Words::default();
    let w = words.push(&[Word::U(REDUCE_ENCODED), Word::U(s)]);
    let mut passes = vec![pass("lf_presence_reduce", &[], reduced, w, EACH, true)];
    guided_self(
        &mut words,
        &mut passes,
        reduced,
        radius(unit.reduced_radius()),
        unit.eps(),
        sums,
        coefficients,
        smoothed,
        Last::Coefficients,
    );
    let apply = words.push(&[
        Word::F(unit.gain()),
        Word::F(clarity::LIMIT_CLARITY),
        Word::F(s as f32),
    ]);
    GpuSpatialUnit {
        program: &PRESENCE_PROGRAM,
        words: words.into_inner(),
        planes,
        passes,
        apply: GpuApply {
            function: "lf_presence_clarity",
            planes: vec![smoothed],
            words: apply,
            // A zero gain returns the input before the coefficients are read.
            identity: unit.gain() == 0.0,
        },
        block: None,
    }
}

/// Dehaze's planes: the light its light link writes, which none of its passes does, then on its 4x
/// grid the reduced colour, the minima, the raw transmission and its guide, the guided filter's
/// sums and coefficients, the coefficients' horizontal means and the smoothed coefficients its
/// apply reads. The light is plane 0 ([`DEHAZE_LIGHT`]).
fn dehaze_planes() -> Vec<GpuPlane> {
    let s = dehaze::REDUCTION as u32;
    vec![
        // The light, read from the plane the plan's light link writes.
        GpuPlane {
            format: GpuPlaneFormat::Quad,
            size: GpuPlaneSize::LIGHT,
            scratch: false,
        },
        plane(GpuPlaneFormat::Quad, s, true),
        plane(GpuPlaneFormat::Scalar, s, true),
        plane(GpuPlaneFormat::Pair, s, true),
        plane(GpuPlaneFormat::Quad, s, true),
        plane(GpuPlaneFormat::Pair, s, true),
        plane(GpuPlaneFormat::Pair, s, true),
        plane(GpuPlaneFormat::Pair, s, false),
    ]
}

/// Dehaze's light plane.
const DEHAZE_LIGHT: usize = 0;

/// Dehaze's passes from the light on: the 4x reduction normalized by the light in plane
/// [`DEHAZE_LIGHT`], the dark channel's opening and the raw transmission, and the coefficients
/// of its guided refinement. Then its apply's words and the apply, which upsamples them under the
/// pixel's own encoded luminance and leaves its input alone for an amount of 0, before it reads a
/// plane.
fn dehaze_transmission(
    unit: &dehaze::Dehaze,
    words: &mut Words,
    passes: &mut Vec<GpuPass>,
) -> GpuApply {
    let s = dehaze::REDUCTION as u32;
    let (light, reduced, minima, raw, sums, coefficients, means, smoothed) =
        (DEHAZE_LIGHT, 1, 2, 3, 4, 5, 6, 7);
    let w = words.push(&[Word::U(REDUCE_DEHAZE), Word::U(s)]);
    passes.push(pass("lf_presence_reduce", &[light], reduced, w, EACH, true));
    let r_dark = radius(unit.dark_radius());
    // The opening: the minimum across and down, then the maximum across, whose vertical half the
    // transmission's own pass takes. The raw transmission's plane holds the eroded one until then.
    let w = words.push(&[Word::U(3), Word::U(r_dark), Word::U(EXTREME_LEAST)]);
    passes.push(pass(
        "lf_presence_extreme_x",
        &[reduced],
        minima,
        w,
        EACH,
        false,
    ));
    let w = words.push(&[Word::U(r_dark)]);
    passes.push(pass("lf_presence_min_y", &[minima], raw, w, EACH, false));
    let w = words.push(&[Word::U(0), Word::U(r_dark), Word::U(EXTREME_MOST)]);
    passes.push(pass(
        "lf_presence_extreme_x",
        &[raw],
        minima,
        w,
        EACH,
        false,
    ));
    let w = words.push(&[
        Word::U(r_dark),
        Word::F(unit.base()),
        Word::F(unit.slope()),
        Word::F(dehaze::DARK_EXPONENT),
    ]);
    passes.push(pass(
        "lf_presence_dehaze_transmission",
        &[minima, reduced],
        raw,
        w,
        EACH,
        false,
    ));
    let r = radius(unit.guide_radius());
    let w = words.push(&[Word::U(FORM_GUIDED), Word::U(r), Word::U(RUN)]);
    passes.push(pass("lf_presence_sum_x", &[raw], sums, w, ACROSS, false));
    let w = words.push(&[
        Word::U(FINISH_GUIDED),
        Word::U(r),
        Word::U(RUN),
        Word::F(dehaze::EPS_DEHAZE),
    ]);
    passes.push(pass(
        "lf_presence_sum_y",
        &[sums],
        coefficients,
        w,
        DOWN,
        false,
    ));
    let w = words.push(&[Word::U(FORM_PLANE), Word::U(r), Word::U(RUN)]);
    passes.push(pass(
        "lf_presence_sum_x",
        &[coefficients],
        means,
        w,
        ACROSS,
        false,
    ));
    let w = words.push(&[Word::U(FINISH_MEAN), Word::U(r), Word::U(RUN), Word::F(0.0)]);
    passes.push(pass(
        "lf_presence_sum_y",
        &[means],
        smoothed,
        w,
        DOWN,
        false,
    ));
    let neutral = unit.neutral();
    let mode = match (neutral, unit.positive()) {
        (true, _) => DEHAZE_NONE,
        (false, true) => DEHAZE_REMOVE,
        (false, false) => DEHAZE_ADD,
    };
    let apply = words.push(&[
        Word::U(mode),
        Word::F(unit.base() - unit.slope()),
        Word::F(unit.base()),
        Word::F(s as f32),
        Word::F(dehaze::AIRLIGHT_NEUTRAL),
    ]);
    GpuApply {
        function: "lf_presence_dehaze",
        planes: vec![smoothed, light],
        words: apply,
        // An amount of 0 returns the input before the transmission or the light is read.
        identity: neutral,
    }
}

/// Dehaze (`docs/design/gpu-preview.md`, "The global estimate"): its atmospheric light read from
/// the plane the plan's light link writes ([`dehaze_light`]), which none of its passes writes and
/// which marks it as the light link's ([`crate::render::gpu::GpuSpatial::light`]); the 4x
/// reduction normalized by that light, the dark channel's opening and the raw transmission,
/// the coefficients of its guided refinement, and the apply upsampling them, which leaves its input
/// alone for an amount of 0.
pub(super) fn dehaze(unit: &dehaze::Dehaze) -> GpuSpatialUnit {
    let mut words = Words::default();
    let mut passes = Vec::new();
    let apply = dehaze_transmission(unit, &mut words, &mut passes);
    GpuSpatialUnit {
        program: &PRESENCE_PROGRAM,
        words: words.into_inner(),
        planes: dehaze_planes(),
        passes,
        apply,
        block: None,
    }
}

/// Dehaze's light link over its whole input `stage` (`docs/design/gpu-preview.md`, "The global
/// estimate"): the block means of its input at the stage's reduction factor
/// ([`crate::modules::estimate_reduction`], the CPU reduction's own) beside each block's channel
/// minimum, each block of the whole stage's grid written by whichever tile of the
/// stage holds it ([`REDUCE_BLOCKS`]), then the one-workgroup selection of the brightest blocks
/// into the light plane, as the CPU's preparation selects them from the host's reduction
/// ([`dehaze::Dehaze::prepare`]). Neither reads the amount, so every Dehaze amount over one input
/// has one light.
pub(super) fn dehaze_light(stage: crate::modules::Stage) -> GpuLightPasses {
    let (blocks, light) = (0, 1);
    let factor = crate::modules::estimate_reduction(stage);
    let planes = vec![
        // The whole stage's block means: read by the selection alone, within the link.
        plane(GpuPlaneFormat::Quad, factor, true),
        GpuPlane {
            format: GpuPlaneFormat::Quad,
            size: GpuPlaneSize::LIGHT,
            scratch: false,
        },
    ];
    let mut words = Words::default();
    let w = words.push(&[
        Word::U(REDUCE_BLOCKS),
        Word::U(factor),
        Word::U(stage.width),
        Word::U(stage.height),
        Word::U(1),
    ]);
    let cell = w + 4;
    let mut passes = vec![pass("lf_presence_reduce", &[], blocks, w, EACH, true)];
    let w = words.push(&[
        Word::U(dehaze::ATMOSPHERE_DIVISOR),
        Word::U(dehaze::ATMOSPHERE_MIN_COUNT as u32),
        Word::F(dehaze::A_FLOOR as f32),
    ]);
    passes.push(pass(
        "lf_presence_atmosphere",
        &[blocks],
        light,
        w,
        GpuPassShape::Workgroup,
        false,
    ));
    GpuLightPasses {
        program: &PRESENCE_PROGRAM,
        words: words.into_inner(),
        cell,
        planes,
        passes,
    }
}

/// Every kernel and apply the three units' descriptions name, over a stage, and Dehaze's light
/// link's, for the core's WGSL validation, which calls each.
#[cfg(test)]
pub(crate) fn functions() -> (Vec<&'static str>, Vec<&'static str>) {
    let long_side = 3000;
    let units = [
        texture(&texture::Texture::new(40.0, long_side)),
        clarity(&clarity::Clarity::new(-30.0, long_side)),
        dehaze(&dehaze::Dehaze::new(25.0, long_side)),
        dehaze(&dehaze::Dehaze::new(-25.0, long_side)),
    ];
    let mut kernels: Vec<&'static str> = Vec::new();
    let mut applies: Vec<&'static str> = Vec::new();
    let link = dehaze_light(crate::modules::Stage {
        width: long_side,
        height: 2000,
    });
    for pass in units
        .iter()
        .flat_map(|unit| &unit.passes)
        .chain(&link.passes)
    {
        if !kernels.contains(&pass.kernel) {
            kernels.push(pass.kernel);
        }
    }
    for unit in &units {
        if !applies.contains(&unit.apply.function) {
            applies.push(unit.apply.function);
        }
    }
    (kernels, applies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{colour::luma, render::gpu::testing::wgsl_constant};
    use serde_json::json;

    /// The constants the program restates are the `f32` values the CPU units hold, bit for bit.
    #[test]
    fn the_restated_constants_are_the_cpus() {
        for (name, cpu) in [
            ("lf_presence_luma_r", luma::LUMA_R),
            ("lf_presence_luma_g", luma::LUMA_G),
            ("lf_presence_luma_b", luma::LUMA_B),
            ("lf_presence_near_black", luma::NEAR_BLACK),
        ] {
            let restated = wgsl_constant(&PRESENCE_PROGRAM, name);
            assert_eq!(
                restated
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>(),
                [cpu.to_bits()],
                "{name}"
            );
        }
    }

    /// The selected count the GPU computes in integers, `max(16, ceil(n / 1000))`, is the CPU's
    /// `max(16, ceil(0.001 n))` in `f64` for every reduction the host can build.
    #[test]
    fn the_atmosphere_divisor_is_the_cpus_fraction() {
        for n in 1..=crate::modules::MAX_REDUCTION_PIXELS as usize {
            let cpu = dehaze::ATMOSPHERE_MIN_COUNT
                .max((0.001_f64 * n as f64).ceil() as usize)
                .clamp(1, n);
            let gpu = (dehaze::ATMOSPHERE_MIN_COUNT as u32)
                .max((n as u32).div_ceil(dehaze::ATMOSPHERE_DIVISOR))
                .clamp(1, n as u32);
            assert_eq!(cpu as u32, gpu, "{n} reduced pixels");
        }
    }

    /// Every description's passes read at most four planes and never their own output, each unit's
    /// planes are all written before its apply reads them — Dehaze's light plane, which its light
    /// link writes, aside — and the words each pass and apply names lie inside the unit's words.
    #[test]
    fn every_description_is_well_formed() {
        for long_side in [64, 480, 3000, 6000, 10_000, 16_384] {
            for unit in [
                texture(&texture::Texture::new(100.0, long_side)),
                texture(&texture::Texture::new(-100.0, long_side)),
                clarity(&clarity::Clarity::new(100.0, long_side)),
                clarity(&clarity::Clarity::new(-100.0, long_side)),
                dehaze(&dehaze::Dehaze::new(100.0, long_side)),
                dehaze(&dehaze::Dehaze::new(-100.0, long_side)),
                dehaze(&dehaze::Dehaze::new(0.0, long_side)),
            ] {
                // The light plane is written by the plan's light link, before any pass reads it.
                let mut written: Vec<bool> = unit
                    .planes
                    .iter()
                    .map(|plane| plane.size == GpuPlaneSize::LIGHT)
                    .collect();
                for pass in &unit.passes {
                    assert!(pass.inputs.len() <= crate::render::gpu::GPU_PASS_INPUTS);
                    assert!(!pass.inputs.contains(&pass.output), "{}", pass.kernel);
                    for &input in &pass.inputs {
                        assert!(
                            written[input],
                            "{} reads a plane not yet written",
                            pass.kernel
                        );
                    }
                    assert!(pass.words < unit.words.len());
                    written[pass.output] = true;
                }
                for &plane in &unit.apply.planes {
                    assert!(written[plane] && !unit.planes[plane].scratch);
                }
                assert!(unit.apply.words < unit.words.len());
            }
        }
    }

    /// Texture's planes take 24 bytes a pixel and keep 4: the residual its apply reads is a plane of
    /// one channel that only the smoother's last pass writes, and every other plane is
    /// scratch.
    #[test]
    fn texture_keeps_only_its_one_channel_residual() {
        for amount in [100.0, -100.0] {
            let unit = texture(&texture::Texture::new(amount, 3000));
            assert!(
                unit.planes
                    .iter()
                    .all(|plane| plane.size == GpuPlaneSize::Reduced(1))
            );
            let bytes = |kept: bool| -> u64 {
                unit.planes
                    .iter()
                    .filter(|plane| !kept || !plane.scratch)
                    .map(|plane| plane.format.texel_bytes())
                    .sum()
            };
            assert_eq!((bytes(false), bytes(true)), (24, 4), "{amount}");
            let [band] = unit.apply.planes[..] else {
                panic!("the apply reads one plane");
            };
            assert_eq!(unit.planes[band].format, GpuPlaneFormat::HalfScalar);
            let writers = unit.passes.iter().filter(|pass| pass.output == band);
            assert_eq!(writers.count(), 1, "{amount}");
        }
    }

    /// A Presence layer's GPU shape — what a GPU plan's drafted layer is compiled in — holds all
    /// three units whatever the values, an amount-0 one the identity through its words, Dehaze
    /// reading its light from the plane its light link writes: a drag across zero changes words
    /// alone. The CPU's shape holds only the units the values move.
    #[test]
    fn the_gpu_shape_holds_every_unit_whatever_the_values() {
        use crate::modules::{Processing, SpatialOperation, ToolModule};
        let module = super::super::PresenceModule::new();
        let at = crate::CompileStage::exact(crate::Stage {
            width: 600,
            height: 400,
        });
        let compile = |payload: serde_json::Value, shaped: bool| -> SpatialOperation {
            match module
                .compile(
                    super::super::PRESENCE_EFFECT,
                    crate::current_effect_format(crate::PRESENCE_EFFECT),
                    &payload,
                    at.shaped(shaped),
                )
                .unwrap()
            {
                Processing::Spatial(operation) => operation,
                other => panic!("expected a spatial operation, got {other:?}"),
            }
        };
        let described = |operation: &SpatialOperation| {
            operation
                .units()
                .iter()
                .map(|unit| unit.gpu().expect("a description"))
                .collect::<Vec<_>>()
        };
        // Whether an apply is the identity is the tick's, as its words are: no part of the shape.
        let structure = |units: &[GpuSpatialUnit]| {
            units
                .iter()
                .map(|unit| {
                    let passes: Vec<_> = unit
                        .passes
                        .iter()
                        .map(|pass| (pass.kernel, pass.inputs.clone(), pass.output, pass.shape))
                        .collect();
                    let apply = &unit.apply;
                    let applied = (apply.function, apply.planes.clone(), apply.words);
                    (unit.planes.clone(), passes, applied)
                })
                .collect::<Vec<_>>()
        };
        let identities = |units: &[GpuSpatialUnit]| -> Vec<bool> {
            units.iter().map(|unit| unit.apply.identity).collect()
        };
        let neutral = described(&compile(json!({}), true));
        assert_eq!(neutral.len(), 3, "dehaze, texture and clarity");
        for (payload, identity) in [
            (json!({"dehaze": 40}), [false, true, true]),
            (json!({"clarity": 5}), [true, true, false]),
            (
                json!({"texture": -100, "clarity": 100, "dehaze": -100}),
                [false, false, false],
            ),
        ] {
            let shaped = described(&compile(payload.clone(), true));
            assert_eq!(structure(&shaped), structure(&neutral), "{payload}");
            assert_eq!(identities(&shaped), identity.to_vec(), "{payload}");
        }
        // Each amount-0 unit is the identity through its words, which its apply says it is:
        // Dehaze's apply mode and Texture's and Clarity's zero gain.
        assert_eq!(identities(&neutral), vec![true; 3]);
        let [dehaze, texture, clarity] = [0, 1, 2].map(|unit| &neutral[unit]);
        assert_eq!(dehaze.words[dehaze.apply.words], DEHAZE_NONE);
        for unit in [texture, clarity] {
            assert_eq!(unit.words[unit.apply.words], 0.0_f32.to_bits());
        }
        // The CPU's shape.
        assert!(compile(json!({}), false).is_empty());
        assert_eq!(compile(json!({"clarity": 5}), false).len(), 1);
    }

    /// Dehaze reads its light from the light link's plane and takes it in none of its own passes:
    /// its light plane, one `rgba32float` texel kept for the frame, is read by the 4x reduction and
    /// the apply and written by none of its passes, and every other plane is written before
    /// anything reads it. Whatever the amount and the stage.
    #[test]
    fn dehaze_reads_its_light_from_the_plane_its_link_writes() {
        for long_side in [64, 480, 3000, 10_000] {
            for amount in [100.0, -100.0, 35.0, 0.0] {
                let unit = dehaze(&dehaze::Dehaze::new(amount, long_side));
                assert_eq!(
                    unit.planes[DEHAZE_LIGHT],
                    GpuPlane {
                        format: GpuPlaneFormat::Quad,
                        size: GpuPlaneSize::LIGHT,
                        scratch: false,
                    },
                    "{amount} at {long_side}"
                );
                assert!(unit.passes.iter().all(|pass| pass.output != DEHAZE_LIGHT));
                assert!(
                    !unit
                        .passes
                        .iter()
                        .any(|pass| pass.kernel == "lf_presence_atmosphere")
                );
                assert!(unit.passes[0].inputs.contains(&DEHAZE_LIGHT));
                assert!(unit.apply.planes.contains(&DEHAZE_LIGHT));
                let mut written = vec![false; unit.planes.len()];
                written[DEHAZE_LIGHT] = true;
                for pass in &unit.passes {
                    assert!(pass.inputs.iter().all(|&input| written[input]));
                    written[pass.output] = true;
                }
                assert!(unit.apply.planes.iter().all(|&plane| written[plane]));
            }
        }
    }

    /// Dehaze's light link reduces its whole input stage into the stage's 16-pixel block means
    /// beside each block's channel minimum, the block form naming the stage it is a grid of, then
    /// selects the light from them in one workgroup with the CPU's divisor, minimum count and
    /// floor, writing the one light plane; whatever the amount, which it reads nothing of.
    #[test]
    fn the_light_link_reduces_the_whole_stage_into_its_blocks_and_selects_the_light() {
        let stage = crate::modules::Stage {
            width: 1203,
            height: 801,
        };
        let link = dehaze_light(stage);
        assert_eq!(
            link.planes,
            [
                GpuPlane {
                    format: GpuPlaneFormat::Quad,
                    size: GpuPlaneSize::Reduced(crate::modules::ESTIMATE_REDUCTION),
                    scratch: true,
                },
                GpuPlane {
                    format: GpuPlaneFormat::Quad,
                    size: GpuPlaneSize::LIGHT,
                    scratch: false,
                },
            ]
        );
        let [reduce, select] = &link.passes[..] else {
            panic!("two passes");
        };
        assert_eq!(
            (
                reduce.kernel,
                &reduce.inputs[..],
                reduce.output,
                reduce.shape
            ),
            ("lf_presence_reduce", &[][..], 0, EACH)
        );
        assert!(reduce.reads_source && !select.reads_source);
        assert_eq!(
            link.words[reduce.words..reduce.words + 5],
            [REDUCE_BLOCKS, 16, 1203, 801, 1]
        );
        assert_eq!(
            (
                select.kernel,
                &select.inputs[..],
                select.output,
                select.shape
            ),
            (
                "lf_presence_atmosphere",
                &[0][..],
                1,
                GpuPassShape::Workgroup
            )
        );
        assert_eq!(
            link.words[select.words..],
            [
                dehaze::ATMOSPHERE_DIVISOR,
                dehaze::ATMOSPHERE_MIN_COUNT as u32,
                (dehaze::A_FLOOR as f32).to_bits(),
            ]
        );
        // The unit answers the same link whatever its amount.
        use crate::modules::SpatialUnit;
        for amount in [100.0, -40.0, 0.0] {
            let unit = dehaze::Dehaze::new(amount, 1203);
            assert_eq!(unit.gpu_light(stage), Some(link.clone()));
        }
        // Texture and Clarity take no light.
        assert_eq!(texture::Texture::new(30.0, 1203).gpu_light(stage), None);
        assert_eq!(clarity::Clarity::new(30.0, 1203).gpu_light(stage), None);
    }
}
