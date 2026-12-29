//! The Detail program on the GPU (`docs/design/gpu-preview.md`, "Spatial programs"), held to its
//! CPU kernels and units on this host's device.
//!
//! - The core's program passes the surface's own spatial convention, and a Detail plan converts
//!   into one spatial step, at full resolution and at a proxy's scale, masked or not.
//! - **Per kernel**, on synthetic planes: each kernel of `detail.wgsl` run through the surface's own
//!   assembled passes against the CPU kernel it transcribes (`luxforge_core::qualification`): the
//!   Oklab conversion, the separable smoothing (the B3 a-trous levels and sampled Gaussians, and
//!   sharpening's blur and guide together), one level's band and soft shrinkage, sharpening's
//!   coring, gating, and limiter, and the reconstruction both applies end in. `tanh`, which
//!   the limiter takes, is measured on its own.
//! - **Per unit**, on synthetic photographs: noise reduction, sharpening and both, at full
//!   resolution and at a Fit proxy's scale, against the CPU's own units, judged by the spatial
//!   limits.
//!
//! A test with no adapter prints that it was skipped and asserts nothing: the skip is the report,
//! and `cargo test` counting it as passed does not make it GPU evidence.
use super::gpu_plan::surface_plan;
use super::gpu_qualification::{Stream, codes, drafted_against_cpu, figures, grid, worst};
use luxforge_core::GpuPlaneSize as PlaneExtent;
use luxforge_core::{
    Cancel, DETAIL_EFFECT, GPU_PROGRAMS, GpuAnswer, GpuPlanRequest, Layer, LinearImage,
    LinearSettings, ModuleRegistry, Recipe, RenderContext, RenderOptions, RenderSource, SnapshotId,
    SourceImage, Stage, gpu_plan, qualification::detail as cpu, qualification::detail::Smoothing,
    render,
};
use luxforge_gpu::{
    GpuApply, GpuPass, GpuPlan, GpuPlane, GpuProgram, GpuSpatial, GpuStep, PassShape, PlaneFormat,
    PlaneSize, TexelMap, qualification::Qualifier, qualification::boundary, qualification::held,
    validate_step,
};
use luxforge_reference::preview_error::{self, Class, Rgb8, Statistics};
use luxforge_test_macros::slow;
use serde_json::{Value, json};
use std::{borrow::Cow, sync::Arc};

fn stage(width: u32, height: u32) -> Stage {
    Stage { width, height }
}

fn detail() -> &'static luxforge_core::GpuProgram {
    GPU_PROGRAMS
        .iter()
        .find(|program| program.entry == "lf_detail")
        .expect("the Detail program ships")
}

fn recipe(payload: Value) -> Recipe {
    Recipe {
        layers: vec![Layer::new(DETAIL_EFFECT, payload)],
        ..Recipe::default()
    }
}

/// The study's parameter sets (`fixtures/detail/corpus.json`), which the corpus runs too.
fn moderate() -> Value {
    json!({"luminance": 40, "colour": 40, "sharpening": 50, "radius": 1.0})
}

fn noise_stress() -> Value {
    json!({"luminance": 100, "colour": 100, "luminance-detail": 0, "colour-detail": 0})
}

fn sharpen_stress() -> Value {
    json!({"sharpening": 150, "radius": 3, "sharpen-detail": 100, "sharpen-masking": 0})
}

/// Defringe alone at its strongest, and ahead of the two other units.
fn defringe() -> Value {
    json!({"purple-fringe": 20, "green-fringe": 20})
}

fn defringe_with_the_rest() -> Value {
    json!({"purple-fringe": 8, "purple-fringe-to": 90, "green-fringe": 4, "green-fringe-from": 20, "luminance": 40, "colour": 40, "sharpening": 50})
}

/// The red and blue planes moved almost as far as the sliders go, ahead of lens vignetting and defringe.
fn lateral() -> Value {
    json!({"red-shift": 30, "red-shift-curve": -20, "blue-shift": -25, "vignetting": 60, "purple-fringe": 8})
}

/// A radial component: an ellipse a little off centre, tilted, with a broad feather.
fn radial() -> luxforge_core::Component {
    luxforge_core::Component::new(
        "Radial 1",
        luxforge_core::ComponentMode::Add,
        "radial",
        json!({"x": 0.45, "y": 0.55, "radius_x": 0.3, "radius_y": 0.22, "angle": 18.0,
               "feather": 45.0}),
    )
}

/// `recipe` with its Detail layer masked by one mask of `component`.
fn masked(mut recipe: Recipe, component: &luxforge_core::Component) -> Recipe {
    let mut mask = luxforge_core::Mask::new("Mask 1");
    mask.components.push(component.clone());
    recipe.layers[0].mask = Some(mask.id.clone());
    recipe.masks.push(mask);
    recipe
}

fn planned(answer: GpuAnswer) -> luxforge_core::GpuPlan {
    match answer {
        GpuAnswer::Plan(plan) => *plan,
        GpuAnswer::Fallback(reason) => panic!("{reason}"),
    }
}

// ---- Without a device -------------------------------------------------------------------------

/// Every shape a Detail layer plans to (noise reduction, sharpening and both; at full resolution,
/// at a Fit proxy's scale and on the linear path; masked) converts into one spatial step that
/// passes the surface's own spatial convention. The program is enabled: it met the spatial limits
/// on the corpus at Fit against the CPU's moving proxy it stands in for.
#[test]
fn gpu_detail_the_program_passes_the_surfaces_own_convention() {
    let registry = ModuleRegistry::builtin();
    let (width, height) = (64, 48);
    for payload in [
        moderate(),
        noise_stress(),
        sharpen_stress(),
        json!({"luminance": 30}),
        json!({"colour": 30}),
        defringe(),
        defringe_with_the_rest(),
        lateral(),
    ] {
        for stack in [
            recipe(payload.clone()),
            masked(recipe(payload.clone()), &radial()),
        ] {
            for request in [
                GpuPlanRequest::exact(0, stage(width, height)),
                GpuPlanRequest::fit(0, stage(width, height), stage(220, 165)),
                GpuPlanRequest::exact(0, stage(width, height)).linear(),
            ] {
                let plan = planned(gpu_plan(&registry, &stack, request).unwrap());
                let held = boundary(width, height, 1, &vec![[0.25; 3]; 64 * 48]).unwrap();
                let converted = surface_plan(&plan, held).expect("a runnable plan");
                assert_eq!(converted.steps.len(), 1, "{payload}");
                let GpuStep::Spatial(step) = &converted.steps[0] else {
                    panic!("a spatial step");
                };
                assert_eq!(step.mask.is_some(), !stack.masks.is_empty());
                validate_step(&converted.steps[0])
                    .unwrap_or_else(|error| panic!("{payload}: {error}"));
            }
        }
    }
    assert!(
        detail().enabled,
        "Detail met the spatial limits on the corpus"
    );
}

// ---- Per kernel -------------------------------------------------------------------------------

/// The kernels a per-kernel test adds to the core's program: loaders of the boundary's channels
/// into planes, a probe of `tanh`, and an apply that shows a plane, each named after the program.
const TEST_KERNELS: &str = "
// The boundary at `at` moved by words 0 and 1, edge-clamped, times word 2.
fn lf_detail_test_load(at: vec2<i32>, words: u32, block: u32) {
    let offset = vec2<i32>(bitcast<i32>(lf_word(words)), bitcast<i32>(lf_word(words + 1u)));
    lf_store(at, vec4<f32>(lf_source(at + offset) * lf_f32(words + 2u), 0.0));
}

// As `lf_detail_test_load`, with the tone of the first level's smoothing, the boundary moved by a
// pixel, beside it: the change a level accumulates.
fn lf_detail_test_load_change(at: vec2<i32>, words: u32, block: u32) {
    let offset = vec2<i32>(bitcast<i32>(lf_word(words)), bitcast<i32>(lf_word(words + 1u)));
    let tone = lf_detail_tone(lf_source(at + vec2<i32>(1, 0)).x + lf_detail_lightness_offset);
    lf_store(at, vec4<f32>(lf_source(at + offset) * lf_f32(words + 2u), tone));
}

// The boundary's green and blue at `at`, as x and y.
fn lf_detail_test_load_yz(at: vec2<i32>, words: u32, block: u32) {
    let rgb = lf_source(at);
    lf_store(at, vec4<f32>(rgb.y, rgb.z, 0.0, 0.0));
}

// tanh of the texel's argument: its index in the first half of the plane times 2^-11 (0 to 16),
// in the second half times 2^-20 (0 to 1 / 32), and of its negation.
fn lf_detail_test_tanh(at: vec2<i32>, words: u32, block: u32) {
    let index = at.y * lf_size().x + at.x;
    let half = lf_size().x * lf_size().y / 2;
    var x = f32(index) * (1.0 / 2048.0);
    if index >= half {
        x = f32(index - half) * (1.0 / 1048576.0);
    }
    lf_store(at, vec4<f32>(tanh(x), tanh(-x), x, 0.0));
}

fn lf_detail_test_show(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    return lf_plane(planes, at).xyz;
}
";

fn test_program(words: Vec<u32>) -> GpuProgram {
    GpuProgram {
        words,
        ..GpuProgram::new("lf_detail", format!("{}{TEST_KERNELS}", detail().source))
    }
}

fn full(format: PlaneFormat) -> GpuPlane {
    GpuPlane {
        format,
        size: PlaneSize::Extent(PlaneExtent::Reduced(1)),
        kept: false,
    }
}

const EACH: PassShape = PassShape::Texels { span: [1, 1] };

/// A pass of `kernel`: the loaders and the Oklab pass read the unit's input, and every other kernel
/// these tests run reads planes alone.
fn pass(kernel: &'static str, inputs: &[u32], output: u32, words: u32) -> GpuPass {
    GpuPass {
        kernel: Cow::Borrowed(kernel),
        inputs: inputs.to_vec(),
        output,
        words,
        source: 0,
        reads_source: kernel.starts_with("lf_detail_test_load") || kernel == "lf_detail_lab",
        shape: EACH,
        unit: 0,
    }
}

fn show(plane: u32) -> GpuApply {
    GpuApply {
        function: Cow::Borrowed("lf_detail_test_show"),
        planes: vec![plane],
        words: 0,
        identity: false,
    }
}

/// The smoothing passes' forms, as `detail.wgsl` names them.
const FORM_EVERY: u32 = 0;
const FORM_PAIR: u32 = 1;
const FORM_SAME: u32 = 2;

/// Words of the operation, each pass's first word recorded as it is appended.
#[derive(Default)]
struct Words(Vec<u32>);

impl Words {
    fn push(&mut self, values: &[u32]) -> u32 {
        let at = self.0.len() as u32;
        self.0.extend_from_slice(values);
        at
    }

    /// A load of the boundary moved by `(dx, dy)` and scaled by `scale`.
    fn load(&mut self, dx: i32, dy: i32, scale: f32) -> u32 {
        self.push(&[dx.cast_unsigned(), dy.cast_unsigned(), scale.to_bits()])
    }

    /// A smoothing pass of `form` over `kernels`, laid out as the descriptions lay theirs.
    fn smoothing(&mut self, form: u32, kernels: &[Smoothing]) -> u32 {
        let mut words = vec![form];
        for kernel in kernels {
            words.extend(cpu::slot_words(*kernel));
        }
        self.push(&words)
    }
}

/// A plan of one spatial step over a boundary of `values`, its program the core's text with the
/// test kernels, read back as `f32`.
fn run_step(
    qualifier: &Qualifier,
    (width, height): (u32, u32),
    values: &[[f32; 3]],
    words: Words,
    planes: Vec<GpuPlane>,
    passes: Vec<GpuPass>,
    apply: GpuApply,
) -> Vec<[f32; 4]> {
    let spatial = GpuSpatial {
        program: test_program(words.0),
        planes,
        passes,
        applies: vec![apply],
        clamps: false,
        mask: None,
        halos: Vec::new(),
        contained: false,
        resident: Vec::new(),
        resident_key: 0,
        reads: None,
    };
    let plan = GpuPlan {
        boundary: boundary(width, height, 1, values).expect("a boundary"),
        texels: TexelMap::IDENTITY,
        steps: vec![GpuStep::Spatial(Box::new(spatial))],
        region: None,
        lights: Vec::new(),
        lean: false,
    };
    qualifier.evaluate(&plan).expect("a qualification readback")
}

/// Synthetic Oklab-like planes: lightness in `[0, 1]` and chroma within about `±0.25`, with a
/// ramp, a step edge, a fine grating and noise, so windows see flat, ramped and busy
/// neighbourhoods. Each value as the boundary holds it.
fn lab_planes(width: u32, height: u32, seed: u64, noise: f32) -> Vec<[f32; 3]> {
    let mut stream = Stream(seed);
    (0..width * height)
        .map(|index| {
            let (x, y) = (index % width, index / width);
            let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
            let edge = if x > width / 3 && y < height * 2 / 3 {
                0.3
            } else {
                0.0
            };
            let grating = if x > width * 3 / 4 {
                0.08 * (x as f32 * 2.1).sin()
            } else {
                0.0
            };
            let mut n = || (stream.unit() as f32 - 0.5) * 2.0 * noise;
            let l = (0.2 + 0.5 * u + edge + grating + n()).clamp(0.0, 1.0);
            let a = 0.15 * (v - 0.5) + 0.1 * edge + n();
            let b = -0.12 * (u - 0.4) + n();
            [held(l), held(a), held(b)]
        })
        .collect()
}

/// One channel of `values`.
fn channel(values: &[[f32; 3]], c: usize) -> Vec<f32> {
    values.iter().map(|value| value[c]).collect()
}

/// The largest absolute difference over the texels both hold.
fn largest(gpu: &[f32], cpu: &[f32]) -> f64 {
    gpu.iter()
        .zip(cpu)
        .map(|(g, c)| f64::from((g - c).abs()))
        .fold(0.0, f64::max)
}

/// The Oklab pass over the extreme grid (in range, past white, below black and a half float's
/// extremes) against the CPU's conversion: within a few `f32` roundings in range, and finite
/// wherever the CPU is.
#[test]
fn gpu_detail_oklab_matches_the_cpu() {
    let test = "gpu_detail_oklab_matches_the_cpu";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    eprintln!("{test}: adapter {}", qualifier.adapter());
    let (width, height) = (256, 256);
    let values = grid(width, height, 0x0dd1);
    let mut words = Words::default();
    let w = words.push(&[0]);
    let gpu = run_step(
        &qualifier,
        (width, height),
        &values,
        words,
        vec![full(PlaneFormat::Quad)],
        vec![pass("lf_detail_lab", &[], 0, w)],
        show(0),
    );
    // Each difference relative to the CPU's value or one, whichever is larger: lightness grows as
    // the cube root of the input, to 2.5 at 16.
    let (mut in_range, mut past, mut non_finite) = (0.0_f64, 0.0_f64, 0);
    let mut at = [0.0_f32; 3];
    for (rgb, texel) in values.iter().zip(&gpu) {
        // The plane holds lightness less its offset (`lf_detail_lightness_offset`).
        let texel = [texel[0] + 0.5, texel[1], texel[2]];
        let lab = cpu::oklab(*rgb);
        for c in 0..3 {
            if lab[c].is_finite() && !texel[c].is_finite() {
                non_finite += 1;
            }
            let difference =
                f64::from((texel[c] - lab[c]).abs()) / f64::from(lab[c].abs()).max(1.0);
            if rgb.iter().all(|v| (-1.0..=16.0).contains(v)) {
                if difference > in_range {
                    at = *rgb;
                }
                in_range = in_range.max(difference);
            } else {
                past = past.max(difference);
            }
        }
    }
    eprintln!(
        "{test}: in [-1, 16] largest {in_range:.3e} (at {at:?}); past it {past:.3e}; non-finite \
         {non_finite}"
    );
    assert_eq!(non_finite, 0);
    // The largest is where an extended colour's LMS component cancels to near zero, where the
    // cube root's slope magnifies the one rounding the backend's fused multiply-adds change.
    assert!(
        in_range < 5.0e-5,
        "the Oklab conversion differs by {in_range:.3e}"
    );
}

/// The separable smoothing of every channel, the horizontal pass then the vertical, against the
/// CPU's: the B3 a-trous kernel at every level's spacing, and sampled Gaussians from below a
/// tenth of a pixel to the widest a proxy level reaches, alike and different on the two axes.
#[test]
#[slow]
fn gpu_detail_smoothing_matches_the_cpu_kernels() {
    let test = "gpu_detail_smoothing_matches_the_cpu_kernels";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    eprintln!("{test}: adapter {}", qualifier.adapter());
    let (width, height) = (224, 160);
    let values = lab_planes(width, height, 0x5100, 0.05);
    let mut cases: Vec<(Smoothing, Smoothing)> = [1, 2, 4, 8]
        .map(|spacing| (Smoothing::B3(spacing), Smoothing::B3(spacing)))
        .to_vec();
    for sigma in [0.05, 0.29, 0.5, 1.0, 2.3, 3.0, 7.9] {
        cases.push((Smoothing::Gaussian(sigma), Smoothing::Gaussian(sigma)));
    }
    cases.push((
        Smoothing::Gaussian(2.0 * 0.2860),
        Smoothing::Gaussian(2.0 * 0.2861),
    ));
    cases.push((Smoothing::Gaussian(0.6), Smoothing::Gaussian(4.1)));
    let mut worst_case = 0.0_f64;
    for (x, y) in cases {
        let mut words = Words::default();
        let load = words.load(0, 0, 1.0);
        let across = words.smoothing(FORM_EVERY, &[x]);
        let down = words.smoothing(FORM_EVERY, &[y]);
        let gpu = run_step(
            &qualifier,
            (width, height),
            &values,
            words,
            vec![
                full(PlaneFormat::Quad),
                full(PlaneFormat::Quad),
                full(PlaneFormat::Quad),
            ],
            vec![
                pass("lf_detail_test_load", &[], 0, load),
                pass("lf_detail_smooth_x", &[0], 1, across),
                pass("lf_detail_smooth_y", &[1], 2, down),
            ],
            show(2),
        );
        let difference = (0..3)
            .map(|c| {
                let cpu = cpu::smooth(width, height, &channel(&values, c), x, y);
                let gpu: Vec<f32> = gpu.iter().map(|texel| texel[c]).collect();
                largest(&gpu, &cpu)
            })
            .fold(0.0, f64::max);
        eprintln!(
            "smoothing {x:?} ({} taps) then {y:?} ({} taps): largest {difference:.3e}",
            x.taps(),
            y.taps()
        );
        worst_case = worst_case.max(difference);
    }
    eprintln!("{test}: worst {worst_case:.3e}");
    assert!(
        worst_case < 1.0e-6,
        "the smoothing differs by {worst_case:.3e}"
    );
}

/// Sharpening's blur and guide of the lightness, smoothed together by the pair form, against the
/// CPU's two smoothings: every radius's ends at full resolution and at proxy scales. Where the two
/// are one kernel, as at Radius 1, smoothing it once gives the pair form's texels, bit for bit.
#[test]
fn gpu_detail_blur_and_guide_match_the_cpu_kernels() {
    let test = "gpu_detail_blur_and_guide_match_the_cpu_kernels";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    let (width, height) = (200, 136);
    let values = lab_planes(width, height, 0x5200, 0.05);
    let lightness = channel(&values, 0);
    let mut worst_case = 0.0_f64;
    for (radius, sx, sy) in [
        (1.0, 1.0, 1.0),
        (0.5, 1.0, 1.0),
        (3.0, 1.0, 1.0),
        (1.0, 0.29, 0.29),
        (3.0, 0.1716, 0.1717),
    ] {
        let blur = [
            Smoothing::Gaussian(radius * sx),
            Smoothing::Gaussian(radius * sy),
        ];
        let guide = [Smoothing::Gaussian(sx), Smoothing::Gaussian(sy)];
        let smoothed = |form: u32, across: &[Smoothing], down: &[Smoothing]| {
            let mut words = Words::default();
            let load = words.load(0, 0, 1.0);
            let across = words.smoothing(form, across);
            let down = words.smoothing(form, down);
            run_step(
                &qualifier,
                (width, height),
                &values,
                words,
                vec![
                    full(PlaneFormat::Quad),
                    full(PlaneFormat::Quad),
                    full(PlaneFormat::Quad),
                ],
                vec![
                    pass("lf_detail_test_load", &[], 0, load),
                    pass("lf_detail_smooth_x", &[0], 1, across),
                    pass("lf_detail_smooth_y", &[1], 2, down),
                ],
                show(2),
            )
        };
        let gpu = smoothed(FORM_PAIR, &[blur[0], guide[0]], &[blur[1], guide[1]]);
        if radius == 1.0 {
            let once = smoothed(FORM_SAME, &blur[..1], &blur[1..]);
            let bits = |texels: &[[f32; 4]]| -> Vec<[u32; 4]> {
                texels.iter().map(|texel| texel.map(f32::to_bits)).collect()
            };
            assert_eq!(bits(&once), bits(&gpu), "one kernel at ({sx}, {sy})");
        }
        let blurred = cpu::smooth(width, height, &lightness, blur[0], blur[1]);
        let guided = cpu::smooth(width, height, &lightness, guide[0], guide[1]);
        let difference = largest(&gpu.iter().map(|t| t[0]).collect::<Vec<_>>(), &blurred).max(
            largest(&gpu.iter().map(|t| t[1]).collect::<Vec<_>>(), &guided),
        );
        eprintln!("blur and guide, radius {radius} at ({sx}, {sy}): largest {difference:.3e}");
        worst_case = worst_case.max(difference);
    }
    eprintln!("{test}: worst {worst_case:.3e}");
    assert!(
        worst_case < 1.0e-6,
        "the blur and guide differ by {worst_case:.3e}"
    );
}

/// One wavelet level's band, its 3 x 3 energy and its soft shrinkage, added to an accumulated
/// change, against the CPU's: every level's thresholds at the moderate and stress strengths, the
/// detail settings' ends and middle, the first level and a later one, and one channel kind off.
/// The level's input is the boundary and its smoothing the boundary moved by a pixel, so bands
/// fall on both sides of every threshold.
#[test]
#[slow]
fn gpu_detail_shrinkage_matches_the_cpu() {
    let test = "gpu_detail_shrinkage_matches_the_cpu";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    let (width, height) = (192, 128);
    let values = lab_planes(width, height, 0x5300, 0.03);
    let at = |x: i64, y: i64| {
        let x = x.clamp(0, i64::from(width) - 1) as u32;
        let y = y.clamp(0, i64::from(height) - 1) as u32;
        values[(y * width + x) as usize]
    };
    let planar = |shift: (i64, i64), scale: f32| -> Vec<f32> {
        (0..3)
            .flat_map(|c| {
                (0..height).flat_map(move |y| {
                    (0..width)
                        .map(move |x| at(i64::from(x) + shift.0, i64::from(y) + shift.1)[c] * scale)
                })
            })
            .collect()
    };
    let coarse = planar((0, 0), 1.0);
    let next = planar((1, 0), 1.0);
    let accumulated = planar((-2, 1), 0.05);
    let band: Vec<f32> = coarse.iter().zip(&next).map(|(c, n)| c - n).collect();
    let len = (width * height) as usize;
    // The planes hold lightness less its offset (`lf_detail_lightness_offset`).
    let lightness: Vec<f32> = next[..len].iter().map(|l| l + 0.5).collect();
    let mut worst_case = 0.0_f64;
    let mut cases = 0;
    for (luminance, colour) in [(40.0, 40.0), (100.0, 100.0), (60.0, 0.0), (0.0, 70.0)] {
        for (level, thresholds) in cpu::thresholds(luminance, colour).into_iter().enumerate() {
            for details in [[0.0_f32, 0.0], [0.5, 0.5], [1.0, 0.2]] {
                let first = level == 0;
                let mut words = Words::default();
                let load = words.load(0, 0, 1.0);
                let shifted = words.load(1, 0, 1.0);
                let before = words.load(-2, 1, 0.05);
                let shrink = words.push(&[
                    u32::from(!first),
                    thresholds[0].to_bits(),
                    thresholds[1].to_bits(),
                    details[0].to_bits(),
                    details[1].to_bits(),
                ]);
                let gpu = run_step(
                    &qualifier,
                    (width, height),
                    &values,
                    words,
                    vec![full(PlaneFormat::Quad); 4],
                    vec![
                        pass("lf_detail_test_load", &[], 0, load),
                        pass("lf_detail_test_load", &[], 1, shifted),
                        pass("lf_detail_test_load_change", &[], 2, before),
                        pass("lf_detail_shrink", &[0, 1, 2], 3, shrink),
                    ],
                    show(3),
                );
                let start = if first {
                    vec![0.0; 3 * len]
                } else {
                    accumulated.clone()
                };
                let cpu = cpu::shrink(
                    width, height, &band, &lightness, &start, thresholds, details,
                );
                let difference = (0..3)
                    .map(|c| {
                        let gpu: Vec<f32> = gpu.iter().map(|texel| texel[c]).collect();
                        largest(&gpu, &cpu[c * len..(c + 1) * len])
                    })
                    .fold(0.0, f64::max);
                worst_case = worst_case.max(difference);
                cases += 1;
            }
        }
    }
    eprintln!("{test}: {cases} cases, worst {worst_case:.3e}");
    assert!(
        worst_case < 1.0e-6,
        "the shrinkage differs by {worst_case:.3e}"
    );
}

/// Every level's shrinkage over held bands, packed by the program's own passes, against the CPU's
/// levels in turn: the smoothings are the boundary moved by a pixel a level, so bands fall on both
/// sides of every threshold.
#[test]
#[slow]
fn gpu_detail_held_shrinkage_matches_the_cpu() {
    let test = "gpu_detail_held_shrinkage_matches_the_cpu";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    let (width, height) = (192, 128);
    let values = lab_planes(width, height, 0x5301, 0.03);
    let planar = |shift: i64| -> Vec<f32> {
        let values = &values;
        (0..3)
            .flat_map(|c| {
                (0..height).flat_map(move |y| {
                    (0..width).map(move |x| {
                        let x = (i64::from(x) + shift).clamp(0, i64::from(width) - 1) as u32;
                        values[(y * width + x) as usize][c]
                    })
                })
            })
            .collect()
    };
    let smoothings: Vec<Vec<f32>> = (0..5).map(planar).collect();
    let len = (width * height) as usize;
    let lightness: Vec<f32> = smoothings[1][..len].iter().map(|l| l + 0.5).collect();
    let mut worst_case = 0.0_f64;
    for (luminance, colour) in [(40.0, 40.0), (100.0, 100.0), (60.0, 0.0), (0.0, 70.0)] {
        let levels = cpu::thresholds(luminance, 1.0_f64.max(colour));
        for details in [[0.0_f32, 0.0], [0.5, 0.5], [1.0, 0.2]] {
            let thresholds: Vec<[f32; 2]> = levels
                .iter()
                .map(|level| [level[0], if colour == 0.0 { 0.0 } else { level[1] }])
                .collect();
            assert_eq!(thresholds.len(), 4);
            let mut words = Words::default();
            let mut passes = Vec::new();
            for shift in 0..5 {
                let load = words.load(shift, 0, 1.0);
                passes.push(pass("lf_detail_test_load", &[], shift as u32, load));
            }
            for which in 0..3 {
                let w = words.push(&[which]);
                passes.push(pass(
                    "lf_detail_pack",
                    &[which, which + 1, which + 2],
                    5 + which,
                    w,
                ));
            }
            let all: Vec<u32> = (0..2)
                .flat_map(|kind| thresholds.iter().map(move |level| level[kind].to_bits()))
                .chain(details.map(f32::to_bits))
                .collect();
            let w = words.push(&all);
            passes.push(pass("lf_detail_shrink_held", &[5, 6, 7], 8, w));
            let gpu = run_step(
                &qualifier,
                (width, height),
                &values,
                words,
                vec![full(PlaneFormat::Quad); 9],
                passes,
                show(8),
            );
            let mut cpu = vec![0.0; 3 * len];
            for (level, threshold) in thresholds.iter().enumerate() {
                let band: Vec<f32> = smoothings[level]
                    .iter()
                    .zip(&smoothings[level + 1])
                    .map(|(c, n)| c - n)
                    .collect();
                cpu = cpu::shrink(width, height, &band, &lightness, &cpu, *threshold, details);
            }
            for c in 0..3 {
                let gpu: Vec<f32> = gpu.iter().map(|texel| texel[c]).collect();
                worst_case = worst_case.max(largest(&gpu, &cpu[c * len..(c + 1) * len]));
            }
        }
    }
    eprintln!("{test}: worst {worst_case:.3e}");
    assert!(
        worst_case < 1.0e-6,
        "the shrinkage differs by {worst_case:.3e}"
    );
}

/// Sharpening's change of lightness, against the CPU's: the residual's coring, the guide's
/// gradient-energy gate, the gain and the `tanh` limiter, at the study's
/// settings, every coring and masking end and between. The lightness, its blur and its guide are
/// the boundary's three channels.
#[test]
fn gpu_detail_sharpening_matches_the_cpu() {
    let test = "gpu_detail_sharpening_matches_the_cpu";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    let (width, height) = (208, 144);
    let lab = lab_planes(width, height, 0x5400, 0.02);
    let mut stream = Stream(0x5401);
    // The lightness, a blur of it the residual is taken against, and a guide.
    let values: Vec<[f32; 3]> = lab
        .iter()
        .map(|[l, _, _]| {
            let blurred = l + (stream.unit() as f32 - 0.5) * 0.06;
            let guide = l + (stream.unit() as f32 - 0.5) * 0.01;
            [*l, held(blurred), held(guide)]
        })
        .collect();
    let (l, blurred, guide) = (
        channel(&values, 0),
        channel(&values, 1),
        channel(&values, 2),
    );
    let mut worst_case = 0.0_f64;
    let mut changed = 0usize;
    for (amount, detail, masking) in [
        (50.0, 25.0, 0.0),
        (150.0, 100.0, 0.0),
        (150.0, 0.0, 100.0),
        (60.0, 25.0, 50.0),
        (1.0, 50.0, 30.0),
    ] {
        let [gain, theta_squared, mask_squared] =
            cpu::sharpen_coefficients(amount, detail, masking);
        let mut words = Words::default();
        let load = words.load(0, 0, 1.0);
        let sharpen = words.push(&[
            gain.to_bits(),
            theta_squared.to_bits(),
            mask_squared.to_bits(),
        ]);
        let gpu = run_step(
            &qualifier,
            (width, height),
            &values,
            words,
            vec![
                full(PlaneFormat::Quad),
                full(PlaneFormat::Quad),
                full(PlaneFormat::Scalar),
            ],
            vec![
                pass("lf_detail_test_load", &[], 0, load),
                pass("lf_detail_test_load_yz", &[], 1, 0),
                pass("lf_detail_sharpen_l", &[0, 1], 2, sharpen),
            ],
            show(2),
        );
        let cpu = cpu::sharpen_change(width, height, &l, &blurred, &guide, amount, detail, masking);
        let gpu: Vec<f32> = gpu.iter().map(|texel| texel[0]).collect();
        let difference = largest(&gpu, &cpu);
        changed += cpu.iter().filter(|change| **change != 0.0).count();
        eprintln!("sharpen {amount} detail {detail} masking {masking}: largest {difference:.3e}");
        worst_case = worst_case.max(difference);
    }
    eprintln!("{test}: worst {worst_case:.3e} ({changed} changed pixels over the cases)");
    assert!(
        worst_case < 1.0e-6,
        "the change of lightness differs by {worst_case:.3e}"
    );
}

/// Both applies' reconstruction from Oklab against the CPU's: the input itself where the change
/// is zero; an exact grey, in range, where the CPU's changed chroma snaps to neutral; the changed
/// colour otherwise, within a few roundings in range; and finite wherever the CPU is, over the
/// extreme grid.
#[test]
fn gpu_detail_reconstruction_matches_the_cpu() {
    let test = "gpu_detail_reconstruction_matches_the_cpu";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    let (width, height) = (256, 256);
    // Each bound on the largest difference relative to the CPU's value or one: a photograph's
    // range, and the extreme grid's colours within [-1, 16], whose LMS components may cancel to
    // near zero, where the Oklab round trip magnifies a fused multiply-add's one rounding.
    for (name, values, bound) in [
        ("in range", lab_planes(width, height, 0x5500, 0.04), 1.0e-5),
        ("the extreme grid", grid(width, height, 0x5501), 1.0e-4),
    ] {
        let mut worst_case = 0.0_f64;
        // As linear RGB: the Oklab-like planes are read as colours here.
        for (apply, plane, scale) in [
            ("lf_detail_denoise", PlaneFormat::Quad, 0.02_f32),
            ("lf_detail_denoise", PlaneFormat::Quad, 0.0),
            ("lf_detail_sharpen", PlaneFormat::Scalar, 0.03),
            ("lf_detail_sharpen", PlaneFormat::Scalar, 0.0),
        ] {
            let mut words = Words::default();
            let load = words.load(3, -2, scale);
            // Both applies return their input at a strength of 0.
            let strength = words.push(&[1.0f32.to_bits()]);
            let gpu = run_step(
                &qualifier,
                (width, height),
                &values,
                words,
                vec![full(plane)],
                vec![pass("lf_detail_test_load", &[], 0, load)],
                GpuApply {
                    function: Cow::Borrowed(apply),
                    planes: vec![0],
                    words: strength,
                    identity: false,
                },
            );
            let (mut difference, mut non_finite, mut changed_input, mut grey) = (0.0_f64, 0, 0, 0);
            for (index, (rgb, texel)) in values.iter().zip(&gpu).enumerate() {
                let (x, y) = (
                    index as i64 % i64::from(width),
                    index as i64 / i64::from(width),
                );
                let source = |x: i64, y: i64| {
                    let x = x.clamp(0, i64::from(width) - 1);
                    let y = y.clamp(0, i64::from(height) - 1);
                    values[(y * i64::from(width) + x) as usize]
                };
                let neighbour = source(x + 3, y - 2);
                let moved = neighbour.map(|value| value * scale);
                let delta = if apply == "lf_detail_sharpen" {
                    [moved[0], 0.0, 0.0]
                } else {
                    moved
                };
                let cpu = cpu::reconstruct(*rgb, cpu::oklab(*rgb), delta);
                let gpu = [texel[0], texel[1], texel[2]];
                if scale == 0.0 && gpu != *rgb {
                    changed_input += 1;
                }
                // The input and the change both in range: a half float's extremes moved into
                // Oklab are compared for finiteness alone.
                let in_range = rgb
                    .iter()
                    .chain(&neighbour)
                    .all(|v| (-1.0..=16.0).contains(v));
                if in_range
                    && cpu[0] == cpu[1]
                    && cpu[1] == cpu[2]
                    && !(gpu[0] == gpu[1] && gpu[1] == gpu[2])
                {
                    grey += 1;
                }
                for c in 0..3 {
                    if cpu[c].is_finite() && !gpu[c].is_finite() {
                        non_finite += 1;
                    }
                    if in_range && cpu[c].is_finite() {
                        let scale = f64::from(cpu[c].abs()).max(1.0);
                        difference = difference.max(f64::from((gpu[c] - cpu[c]).abs()) / scale);
                    }
                }
            }
            eprintln!(
                "{name}, {apply} at {scale}: largest {difference:.3e} relative, non-finite \
                 {non_finite}, input changed {changed_input}, greys not grey {grey}"
            );
            assert_eq!(
                (non_finite, changed_input, grey),
                (0, 0, 0),
                "{name}, {apply}"
            );
            worst_case = worst_case.max(difference);
        }
        eprintln!("{test}: {name}, worst {worst_case:.3e}");
        assert!(
            worst_case < bound,
            "the reconstruction differs by {worst_case:.3e} over {name}"
        );
    }
}

/// `tanh`, which the limiter takes, under this backend's compile options, against `f64` of the
/// same `f32` arguments: from 0 to 16 (past which the program holds the argument) and below 1/32,
/// where an implementation through `exp` loses relative precision. Reported, not judged: the
/// limiter scales it by 4% of the neighbourhood's range.
#[test]
fn gpu_detail_tanh_precision_is_measured() {
    let test = "gpu_detail_tanh_precision_is_measured";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    eprintln!("{test}: adapter {}", qualifier.adapter());
    let (width, height) = (256, 256);
    let mut words = Words::default();
    let w = words.push(&[0]);
    let gpu = run_step(
        &qualifier,
        (width, height),
        &vec![[0.0; 3]; (width * height) as usize],
        words,
        vec![full(PlaneFormat::Quad)],
        vec![pass("lf_detail_test_tanh", &[], 0, w)],
        show(0),
    );
    let half = gpu.len() / 2;
    let mut non_finite = 0;
    for (name, range) in [("[0, 16]", 0..half), ("[0, 1/32)", half..gpu.len())] {
        let (mut ulps, mut relative, mut absolute) = (0.0_f64, 0.0_f64, 0.0_f64);
        for texel in &gpu[range] {
            let x = f64::from(texel[2]);
            for (value, expected) in [(texel[0], x.tanh()), (texel[1], (-x).tanh())] {
                if !value.is_finite() {
                    non_finite += 1;
                    continue;
                }
                let error = (f64::from(value) - expected).abs();
                let ulp = f64::from((expected as f32).abs().next_up() - (expected as f32).abs())
                    .max(f64::from(f32::MIN_POSITIVE));
                ulps = ulps.max(error / ulp);
                absolute = absolute.max(error);
                if expected != 0.0 {
                    relative = relative.max(error / expected.abs());
                }
            }
        }
        eprintln!(
            "tanh(x), x in {name}: max {ulps:.1} ulp, relative {relative:.2e}, absolute \
             {absolute:.2e}"
        );
    }
    assert_eq!(non_finite, 0, "tanh is finite over the limiter's arguments");
}

// ---- Per unit ---------------------------------------------------------------------------------

/// A synthetic photograph for the units, in linear light: flat patches at four levels under
/// signal-dependent noise, a slanted edge, a fine grating, correlated chroma blotches and a
/// neutral ramp.
pub(super) fn photograph(width: u32, height: u32, seed: u64) -> Vec<[f32; 3]> {
    let mut stream = Stream(seed);
    let mut gaussian = move || {
        let (u, v) = (stream.unit().max(f64::MIN_POSITIVE), stream.unit());
        ((-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()) as f32
    };
    (0..width * height)
        .map(|index| {
            let (x, y) = (index % width, index / width);
            let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
            let base: [f32; 3] = if v < 0.5 {
                // Four flat patches across the top half.
                let level = [0.01, 0.05, 0.18, 0.45][(u * 4.0) as usize % 4];
                [level, level, level]
            } else if u < 0.33 {
                // A slanted edge.
                let edge =
                    (x as f32 - width as f32 * 0.16 - (y as f32 - height as f32 * 0.75) * 0.09)
                        .tanh();
                [0.1 + 0.2 * (edge + 1.0); 3]
            } else if u < 0.66 {
                // A fine grating over warm and cool blotches.
                let grating = 0.08 * (x as f32 * 2.3).sin();
                let blotch = 0.06 * ((x as f32 / 9.0).sin() * (y as f32 / 7.0).cos());
                [
                    0.3 + grating + blotch,
                    0.25 + grating,
                    0.2 + grating - blotch,
                ]
            } else {
                // A neutral ramp.
                [0.02 + 0.6 * (u - 0.66) / 0.34; 3]
            };
            base.map(|level| {
                let sigma = (4.0e-4 * level + 2.0e-6).sqrt();
                (level + sigma * gaussian()).max(0.0)
            })
        })
        .map(|rgb| rgb.map(held))
        .collect()
}

/// What one unit case measured.
pub(super) struct Measured {
    pub(super) program: Statistics,
    drawn: Statistics,
    pub(super) linear: f64,
    non_finite: usize,
    pub(super) passed: bool,
}

/// `stack` over `pixels` on the linear path, against the CPU's frame: at full resolution, the
/// render's exact frame (masks included); at a proxy's scale (`full` larger than the stage), the
/// CPU's units compiled at that scale over the whole frame.
pub(super) fn measure_unit(
    qualifier: &Qualifier,
    registry: &ModuleRegistry,
    stack: &Recipe,
    (width, height): (u32, u32),
    full: (u32, u32),
    pixels: &[[f32; 3]],
) -> Measured {
    let exact = full == (width, height);
    let cpu: Vec<[f32; 3]> = if exact {
        let len = pixels.len();
        let mut planes = vec![0.0_f32; 3 * len];
        for (index, pixel) in pixels.iter().enumerate() {
            for c in 0..3 {
                planes[c * len + index] = pixel[c];
            }
        }
        let image = LinearImage::with_fingerprint(width, height, planes, "sha256:gpu-detail")
            .expect("a linear image");
        let source = RenderSource::Linear {
            image: &image,
            settings: LinearSettings::default(),
        };
        let frame = render(
            registry,
            source,
            stack,
            RenderOptions::exact(&Cancel::never()),
            &RenderContext::new(),
        )
        .and_then(|render| render.frame(SnapshotId::new()))
        .expect("the CPU frame");
        let table = luxforge_core::colour::srgb::decode_table();
        frame
            .rgba
            .chunks_exact(4)
            .map(|p| [0, 1, 2].map(|c| table[usize::from(p[c])]))
            .collect()
    } else {
        assert!(
            stack.masks.is_empty(),
            "a proxy's units are measured unmasked"
        );
        cpu::detail(width, height, full, pixels, &stack.layers[0].payload)
    };
    let request = if exact {
        GpuPlanRequest::exact(0, stage(width, height))
    } else {
        GpuPlanRequest::fit(0, stage(width, height), stage(full.0, full.1))
    };
    let plan = planned(gpu_plan(registry, stack, request.qualifying().linear()).unwrap());
    let converted =
        surface_plan(&plan, boundary(width, height, 1, pixels).unwrap()).expect("runnable");
    let gpu = qualifier.evaluate(&converted).expect("a readback");
    let drawn = qualifier.evaluate_codes(&converted).expect("a readback");
    let non_finite = gpu
        .iter()
        .flat_map(|texel| texel[..3].iter())
        .filter(|value| !value.is_finite())
        .count();
    let reference = codes(cpu.iter().copied());
    let program = codes(gpu.iter().map(|texel| [texel[0], texel[1], texel[2]]));
    let candidate: Vec<u8> = drawn
        .iter()
        .flat_map(|code| [code[0], code[1], code[2]])
        .collect();
    let frame = |bytes| Rgb8::new(width, height, bytes).expect("a whole frame");
    let compare = |candidate| {
        preview_error::compare(frame(candidate), frame(&reference), [0, 0, width, height])
            .expect("comparable frames")
    };
    let program = compare(&program);
    // On the exact path the CPU frame is 8-bit, so only the proxy's float output is compared in
    // linear light.
    let linear = if exact {
        0.0
    } else {
        gpu.iter()
            .zip(&cpu)
            .flat_map(|(g, c)| (0..3).map(move |i| f64::from((g[i] - c[i]).abs())))
            .fold(0.0, f64::max)
    };
    Measured {
        passed: preview_error::verdict(&program, Class::Spatial).passed() && non_finite == 0,
        drawn: compare(&candidate),
        program,
        linear,
        non_finite,
    }
}

/// Noise reduction, sharpening and both, at the study's settings and each alone, over a synthetic
/// photograph at two sizes, against the CPU: at full resolution (the B3 a-trous levels), unmasked
/// and masked by a feathered radial, and at a Fit proxy's scale (sampled Gaussians). The program's
/// `f32` output through the reference quantizer is held to the spatial limits and the finiteness
/// rule; the drawn codes are reported beside it.
#[test]
#[slow]
fn gpu_detail_units_meet_the_spatial_limits() {
    let test = "gpu_detail_units_meet_the_spatial_limits";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    eprintln!("{test}: adapter {}", qualifier.adapter());
    let registry = ModuleRegistry::builtin();
    let cases = [
        moderate(),
        noise_stress(),
        sharpen_stress(),
        json!({"luminance": 60}),
        json!({"colour": 70, "colour-detail": 20}),
        json!({"sharpening": 80, "radius": 0.5, "sharpen-masking": 60}),
        defringe(),
        defringe_with_the_rest(),
        lateral(),
    ];
    let (mut programs, mut drawn, mut missed) = (Vec::new(), Vec::new(), Vec::new());
    let mut linear = 0.0_f64;
    for ((width, height), proxy) in [((480, 320), (1655, 1103)), ((1536, 1024), (6000, 4000))] {
        let pixels = photograph(width, height, u64::from(width));
        for payload in &cases {
            for (stack, full, label) in [
                (recipe(payload.clone()), (width, height), "full resolution"),
                (
                    masked(recipe(payload.clone()), &radial()),
                    (width, height),
                    "full resolution, masked",
                ),
                (recipe(payload.clone()), proxy, "proxy"),
            ] {
                let measured = measure_unit(
                    &qualifier,
                    &registry,
                    &stack,
                    (width, height),
                    full,
                    &pixels,
                );
                let name = format!("{payload} at {width}x{height}, {label}");
                eprintln!(
                    "{name}: program {} | drawn {} | linear {:.2e} | non-finite {}{}",
                    figures(&measured.program),
                    figures(&measured.drawn),
                    measured.linear,
                    measured.non_finite,
                    if measured.passed { "" } else { " MISS" }
                );
                linear = linear.max(measured.linear);
                programs.push(measured.program);
                drawn.push(measured.drawn);
                if !measured.passed {
                    missed.push(name);
                }
            }
        }
    }
    eprintln!(
        "{test}: worst of {} cases: program {} | drawn {} | proxy linear {linear:.2e}",
        programs.len(),
        figures(&worst(&programs)),
        figures(&worst(&drawn))
    );
    assert!(
        missed.is_empty(),
        "cases missing the spatial limits: {missed:?}"
    );
}

/// The study's settings on the byte path, over an 8-bit source at full resolution: the
/// operation's input and output are clamped where the CPU quantizes its frames.
#[test]
#[slow]
fn gpu_detail_on_the_byte_path_meets_the_spatial_limits() {
    let test = "gpu_detail_on_the_byte_path_meets_the_spatial_limits";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    let registry = ModuleRegistry::builtin();
    let (width, height) = (960, 640);
    let pixels = photograph(width, height, 9);
    let rgba: Vec<u8> = pixels
        .iter()
        .flat_map(|rgb| {
            let [r, g, b] = rgb.map(|value| luxforge_reference::srgb::code(f64::from(value)));
            [r, g, b, 255]
        })
        .collect();
    let image = SourceImage {
        width,
        height,
        rgba: Arc::new(rgba.clone()),
        fingerprint: "sha256:gpu-detail-bytes".into(),
        orientation: 1,
        capture: Arc::default(),
    };
    let table = luxforge_core::colour::srgb::decode_table();
    let texels: Vec<[f32; 3]> = rgba
        .chunks_exact(4)
        .map(|pixel| [0, 1, 2].map(|c| table[usize::from(pixel[c])]))
        .collect();
    let (mut statistics, mut missed) = (Vec::new(), Vec::new());
    for payload in [
        moderate(),
        noise_stress(),
        sharpen_stress(),
        defringe_with_the_rest(),
        lateral(),
    ] {
        let stack = recipe(payload.clone());
        let cpu = render(
            &registry,
            &image,
            &stack,
            RenderOptions::exact(&Cancel::never()),
            &RenderContext::new(),
        )
        .and_then(|render| render.frame(SnapshotId::new()))
        .expect("the CPU frame");
        let plan = planned(
            gpu_plan(
                &registry,
                &stack,
                GpuPlanRequest::exact(0, stage(width, height)).qualifying(),
            )
            .unwrap(),
        );
        assert!(plan.spatial.first().unwrap().clamps);
        let converted = surface_plan(&plan, boundary(width, height, 1, &texels).unwrap()).unwrap();
        let gpu = qualifier.evaluate(&converted).unwrap();
        let reference: Vec<u8> = cpu
            .rgba
            .chunks_exact(4)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        let program = codes(gpu.iter().map(|texel| [texel[0], texel[1], texel[2]]));
        let frame = |bytes| Rgb8::new(width, height, bytes).unwrap();
        let measured =
            preview_error::compare(frame(&program), frame(&reference), [0, 0, width, height])
                .unwrap();
        eprintln!("{payload}: program {}", figures(&measured));
        if !preview_error::verdict(&measured, Class::Spatial).passed() {
            missed.push(payload.to_string());
        }
        statistics.push(measured);
    }
    eprintln!("{test}: worst {}", figures(&worst(&statistics)));
    assert!(missed.is_empty(), "{missed:?}");
}

/// Detail's pass pipelines are its kernels and shapes: both units run 17 passes from 6 pipelines,
/// and a drag of any slider that keeps the units' structure, which changes only words, compiles
/// none.
#[test]
fn gpu_detail_pass_pipelines_are_shared() {
    let test = "gpu_detail_pass_pipelines_are_shared";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    let registry = ModuleRegistry::builtin();
    let (width, height) = (320, 240);
    let pixels = photograph(width, height, 5);
    let converted = |payload: Value| {
        let plan = planned(
            gpu_plan(
                &registry,
                &recipe(payload),
                GpuPlanRequest::fit(0, stage(width, height), stage(1200, 900))
                    .qualifying()
                    .linear(),
            )
            .unwrap(),
        );
        let passes = plan
            .spatial
            .iter()
            .map(|spatial| spatial.passes.len())
            .sum::<usize>();
        (
            surface_plan(&plan, boundary(width, height, 1, &pixels).unwrap()).unwrap(),
            passes,
        )
    };
    let before = qualifier.pass_pipelines_created();
    let (plan, passes) = converted(moderate());
    qualifier.evaluate(&plan).expect("a readback");
    let first = qualifier.pass_pipelines_created() - before;
    eprintln!("{test}: moderate: {passes} passes, {first} pipelines");
    assert_eq!((passes, first), (17, 6));
    for payload in [
        json!({"luminance": 90, "colour": 5, "sharpening": 120, "radius": 2.7,
               "sharpen-detail": 80, "sharpen-masking": 40, "luminance-detail": 10,
               "colour-detail": 90}),
        json!({"luminance": 1, "colour": 100, "sharpening": 1, "radius": 0.5}),
    ] {
        qualifier
            .evaluate(&converted(payload).0)
            .expect("a readback");
    }
    assert_eq!(
        qualifier.pass_pipelines_created() - before,
        first,
        "a drag compiles nothing"
    );
}

/// What the photo surface's slot drawing both Detail units charges the GPU-preview budget at Fit:
/// six half-precision planes, 48 bytes a pixel, sharpening's scratch in the ones noise reduction
/// leaves free and each unit's apply reading a plane of its own that one pass writes, which an
/// incremental tick keeps. The 60 MP JPEG's Fit stage, the evidence window's whole Fit bounds, a
/// 3026 × 1826 region (the largest 100% window measured) and a 7000 × 4667 stage fit it; a stage
/// past about 33 MP does not, so the surface refuses it before creating anything and draws the
/// CPU's frame, naming the budget
/// (`spatial_planes_are_charged_released_and_refused_past_the_budget`).
#[test]
#[slow]
fn gpu_detail_planes_are_charged_to_the_budget() {
    let test = "gpu_detail_planes_are_charged_to_the_budget";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    let registry = ModuleRegistry::builtin();
    let budget = luxforge_gpu::GPU_PREVIEW_BUDGET;
    for ((width, height), full, fits) in [
        ((1716, 1030), (10000, 6000), true),
        ((1716, 1508), (4024, 3537), true),
        ((2400, 1600), (6000, 4000), true),
        ((3026, 1826), (10000, 6000), true),
        ((3464, 2309), (10000, 6667), true),
        ((4000, 2667), (10000, 6667), true),
        ((6400, 4267), (10000, 6667), true),
        ((7000, 4667), (10000, 6667), true),
        ((7200, 4800), (10000, 6667), false),
    ] {
        let plan = planned(
            gpu_plan(
                &registry,
                &recipe(moderate()),
                GpuPlanRequest::fit(0, stage(width, height), stage(full.0, full.1)).qualifying(),
            )
            .unwrap(),
        );
        let planes = plan
            .spatial
            .first()
            .unwrap()
            .plane_bytes((0, 0), (width, height));
        let pixels = vec![[0.25_f32; 3]; (width * height) as usize];
        let converted = surface_plan(&plan, boundary(width, height, 1, &pixels).unwrap()).unwrap();
        let charged = qualifier.charged_bytes(&converted).expect("a charge");
        eprintln!(
            "{test}: {width}x{height}: planes {planes} B ({:.1} a pixel), charged {charged} B \
             ({:.1} MiB of {} MiB)",
            planes as f64 / f64::from(width * height),
            charged as f64 / 1048576.0,
            budget / 1048576
        );
        assert_eq!(planes, 48 * u64::from(width * height));
        assert_eq!(charged <= budget, fits, "{width}x{height}");
    }
}

/// A drafted layer's GPU shape — both units and every level of noise reduction, one at zero its
/// identity through its words — draws what the CPU's shape of the same values draws: a layer at
/// zero everywhere draws its input bit for bit. A drafted noise reduction holds its levels' bands at
/// half precision where the CPU's shape holds the smoothings they are the differences of, so the
/// two differ by a rounding. Sharpening alone runs after noise reduction's
/// identity in the drafted shape and reads its input through that unit's apply, in pass and frame
/// modules of their own, where Metal's fast math compiles the same arithmetic a little differently,
/// and its planes are the half-precision ones noise reduction leaves free, where the CPU's shape
/// gives it full-precision planes of its own, which cost no more for one or two channels: within
/// one code, measured and held far inside the spatial limits. At full resolution and at a Fit
/// proxy's scale, on the linear path.
#[test]
#[slow]
fn gpu_detail_the_drafted_shape_draws_what_the_cpus_does() {
    let test = "gpu_detail_the_drafted_shape_draws_what_the_cpus_does";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    eprintln!("{test}: adapter {}", qualifier.adapter());
    let (width, height) = (480, 320);
    let pixels = photograph(width, height, 5);
    for request in [
        GpuPlanRequest::exact(0, stage(width, height)),
        GpuPlanRequest::fit(0, stage(width, height), stage(1655, 1103)),
    ] {
        let request = request.linear();
        let drafted = |payload: Value| {
            drafted_against_cpu(
                &qualifier,
                &recipe(payload),
                request,
                (width, height),
                &pixels,
            )
        };
        assert!(
            drafted(json!({})).input,
            "{request:?}: a neutral layer draws its input"
        );
        for payload in [
            json!({"luminance": 40}),
            json!({"colour": 30}),
            moderate(),
            json!({"sharpening": 60}),
        ] {
            let drawn = drafted(payload.clone());
            eprintln!(
                "{test}: {} {payload}: {} of {} values differ, largest {:.2e}; codes by {}",
                if request.proxy { "proxy" } else { "full" },
                drawn.values,
                drawn.of,
                drawn.largest,
                drawn.code
            );
            // A half's step of lightness held about zero, through sharpening's gain and the
            // reconstruction: 1.5e-3 at most on a Radeon.
            assert!(
                drawn.largest <= 2.5e-3 && drawn.code <= 1,
                "{request:?}: {payload}: {drawn:?}"
            );
        }
    }
}

// ---- Plane precision --------------------------------------------------------------------------

/// The format a plane of `format` takes at full precision, and at half: `rgba16float`, the one
/// half-precision format a texture is stored in.
fn at_precision(format: PlaneFormat, half: bool) -> PlaneFormat {
    match (format, half) {
        (_, true) => PlaneFormat::Colour,
        (PlaneFormat::Colour, false) => PlaneFormat::Quad,
        (PlaneFormat::HalfPair, false) => PlaneFormat::Pair,
        (PlaneFormat::HalfScalar, false) => PlaneFormat::Scalar,
        (format, false) => format,
    }
}

/// `plan` with every spatial step's plane `(step, plane)` given the format `format` answers.
fn with_formats(
    plan: &GpuPlan,
    format: impl Fn(usize, usize, PlaneFormat) -> PlaneFormat,
) -> GpuPlan {
    let mut plan = plan.clone();
    for (index, step) in plan.steps.iter_mut().enumerate() {
        if let GpuStep::Spatial(spatial) = step {
            for (number, plane) in spatial.planes.iter_mut().enumerate() {
                plane.format = format(index, number, plane.format);
            }
        }
    }
    plan
}

/// What each spatial plane's precision costs, plane by plane: each stack the corpus chains, Detail
/// and Presence alone, in the GPU shape a drag draws, over the synthetic photograph on the linear
/// path at full resolution against the CPU's exact frame. For each, the program with every plane
/// at full precision, as shipped, and with each plane alone at half precision, each judged by the
/// spatial limits and measured against the full-precision program in linear light. A measurement
/// with no assertion, which the shipped formats rest on (`docs/specs/performance.md`, "Plane
/// precision").
#[test]
#[ignore = "a measurement, printed: run with --ignored --nocapture"]
fn gpu_detail_plane_precision_is_measured() {
    let test = "gpu_detail_plane_precision_is_measured";
    let Some(qualifier) = crate::app::gpu_qualification::headless(test) else {
        return;
    };
    eprintln!("{test}: adapter {}", qualifier.adapter());
    let registry = ModuleRegistry::builtin();
    let (width, height) = (1536, 1024);
    let pixels = photograph(width, height, 1536);
    let presence = |payload: Value| Layer::new(luxforge_core::PRESENCE_EFFECT, payload);
    let chained = |detail: Value, fields: Value| Recipe {
        layers: vec![Layer::new(DETAIL_EFFECT, detail), presence(fields)],
        ..Recipe::default()
    };
    let stacks = [
        ("detail moderate", recipe(moderate())),
        ("detail noise stress", recipe(noise_stress())),
        ("detail sharpen stress", recipe(sharpen_stress())),
        (
            "detail then texture and clarity",
            chained(moderate(), json!({"texture": 50, "clarity": 50})),
        ),
        (
            "detail then all three",
            chained(
                moderate(),
                json!({"texture": 50, "clarity": 50, "dehaze": 30}),
            ),
        ),
        (
            "texture and clarity",
            Recipe {
                layers: vec![presence(json!({"texture": 100, "clarity": 100}))],
                ..Recipe::default()
            },
        ),
    ];
    let len = pixels.len();
    let mut planes = vec![0.0_f32; 3 * len];
    for (index, pixel) in pixels.iter().enumerate() {
        for c in 0..3 {
            planes[c * len + index] = pixel[c];
        }
    }
    let image = LinearImage::with_fingerprint(width, height, planes, "sha256:gpu-precision")
        .expect("a linear image");
    let table = luxforge_core::colour::srgb::decode_table();
    for (name, stack) in stacks {
        let cpu = render(
            &registry,
            RenderSource::Linear {
                image: &image,
                settings: LinearSettings::default(),
            },
            &stack,
            RenderOptions::exact(&Cancel::never()),
            &RenderContext::new(),
        )
        .and_then(|render| render.frame(SnapshotId::new()))
        .expect("the CPU frame");
        let reference = codes(
            cpu.rgba
                .chunks_exact(4)
                .map(|p| [0, 1, 2].map(|c| table[usize::from(p[c])])),
        );
        let plan = planned(
            gpu_plan(
                &registry,
                &stack,
                GpuPlanRequest::exact(0, stage(width, height))
                    .qualifying()
                    .linear()
                    .drafted(0),
            )
            .unwrap(),
        );
        let shipped =
            surface_plan(&plan, boundary(width, height, 1, &pixels).unwrap()).expect("runnable");
        let full = with_formats(&shipped, |_, _, format| at_precision(format, false));
        let run = |plan: &GpuPlan| -> (Statistics, Vec<[f32; 4]>) {
            let gpu = qualifier.evaluate(plan).expect("a readback");
            let program = codes(gpu.iter().map(|texel| [texel[0], texel[1], texel[2]]));
            let frame = |bytes| Rgb8::new(width, height, bytes).expect("a whole frame");
            let statistics =
                preview_error::compare(frame(&program), frame(&reference), [0, 0, width, height])
                    .expect("comparable frames");
            (statistics, gpu)
        };
        let (_, baseline) = run(&full);
        let against = |gpu: &[[f32; 4]]| {
            let (mut largest, mut sum) = (0.0_f64, 0.0_f64);
            for (g, b) in gpu.iter().zip(&baseline) {
                for c in 0..3 {
                    let d = f64::from((g[c] - b[c]).abs());
                    largest = largest.max(d);
                    sum += d;
                }
            }
            (largest, sum / (3 * gpu.len()) as f64)
        };
        let report = |label: &str, plan: &GpuPlan| {
            let (statistics, gpu) = run(plan);
            let (largest, mean) = against(&gpu);
            eprintln!(
                "{test}: {name}: {label}: {} | against full precision: largest {largest:.2e}, \
                 mean {mean:.2e}{}",
                figures(&statistics),
                if preview_error::verdict(&statistics, Class::Spatial).passed() {
                    ""
                } else {
                    " MISS"
                }
            );
        };
        report("every plane at full precision", &full);
        report("as shipped", &shipped);
        for (index, step) in shipped.steps.iter().enumerate() {
            let GpuStep::Spatial(spatial) = step else {
                continue;
            };
            for (number, plane) in spatial.planes.iter().enumerate() {
                if plane.size != PlaneSize::Extent(PlaneExtent::Reduced(1)) {
                    continue;
                }
                let half = with_formats(&shipped, |at, n, format| {
                    at_precision(format, (at, n) == (index, number))
                });
                report(
                    &format!(
                        "step {index} plane {number} ({:?}, {} B a texel) alone at half",
                        plane.format,
                        plane.format.texel_bytes()
                    ),
                    &half,
                );
            }
        }
    }
}

// ---- Drags at Fit -----------------------------------------------------------------------------

mod drags {
    //! A Detail drag at Fit drawn on the GPU, end to end against a real owner and preview worker,
    //! with what the surface reports stood in for, as `gpu_preview_tests` does.
    use super::super::{
        Editor, Message,
        gpu_preview::SurfaceReport,
        message::{preview::PreviewMessage, view::ViewMessage},
        testing::{attach_log, events, finish, let_go, logged, real_photo, run_commit, slide},
    };
    use luxforge_gpu::GpuStep;
    use luxforge_testbase::wait_until;
    use serde_json::Value;

    fn catalog(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "luxforge-gpu-detail-{name}-{}.sqlite",
            std::process::id()
        ))
    }

    /// Take up the preview worker's results until `done`.
    fn deliver_until(editor: &mut Editor, what: &str, mut done: impl FnMut(&Editor) -> bool) {
        wait_until(what, || {
            let _ = editor.update(Message::Preview(PreviewMessage::Poll));
            done(editor)
        });
    }

    /// The surface reports that it evaluated the held boundary's plan with no fallback.
    fn surface_ready(editor: &mut Editor) {
        let version = editor.gpu.held_version().expect("a held boundary");
        editor.gpu.surface = Some(SurfaceReport {
            ready_boundary: Some(version),
            fallback: None,
            drawn: None,
            evaluated: None,
            pass: None,
        });
    }

    fn jobs(records: &[Value]) -> usize {
        events(records, "preview_job_requested").len()
    }

    /// The program of the spatial step the surface is handed.
    fn spatial_program(editor: &Editor) -> Option<String> {
        editor.surfaces().gpu.and_then(|plan| {
            plan.steps.iter().find_map(|step| match step {
                GpuStep::Spatial(spatial) => Some(spatial.program.entry.to_string()),
                _ => None,
            })
        })
    }

    /// A Detail Amount drag at Fit on a photograph drawn as a proxy. Its first tick derives the
    /// boundary — the input of the restoration layer, which is the source reduced to the proxy —
    /// and holds the frame on screen until the surface has evaluated its plan. From then on every tick is
    /// Detail's spatial step drawn on the GPU with no preview job. The release commits: the
    /// committed stack renders no proxy, its exact frame reduced to the view is the reference
    /// frame, and the GPU draws its picture at rest; the boundary stays resident for the next
    /// draft.
    #[test]
    fn gpu_detail_a_fit_drag_is_drawn_on_the_gpu_and_rests_on_the_gpu() {
        let catalog = catalog("drag");
        let (mut editor, _, _) = real_photo(&catalog);
        // A window too small for the photograph at its own size: the drag's Fit frame is drawn
        // over the source reduced to the view, and the committed stack's reference frame is its
        // exact render reduced.
        let _ = editor.update(Message::View(ViewMessage::Resized(900.0, 600.0)));
        editor.gpu.surface = Some(SurfaceReport::default());
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, "set-detail", "sharpening", 40.0);
        let records = logged(&mut editor, &log);
        let ticks = events(&records, "gpu_preview_tick");
        assert_eq!(ticks[0]["path"], "held");
        assert_eq!(ticks[0]["reason"], "surface-pending");
        let derived = events(&records, "gpu_boundary");
        assert_eq!(derived.len(), 1, "the proxy's boundary derived at the tick");
        assert_eq!(derived[0]["derived"], "reduce");
        // The boundary is the Detail layer's input at the proxy's size.
        let summary = editor.gpu.summary();
        let boundary = &summary["drag"]["boundary"];
        assert_eq!(boundary["layer"], 0, "{summary}");
        let (width, height) = (
            boundary["width"].as_u64().unwrap(),
            boundary["height"].as_u64().unwrap(),
        );
        assert!(width < 480 && height < 320, "a proxy, {width}x{height}");
        assert_eq!(
            spatial_program(&editor).as_deref(),
            Some("lf_detail"),
            "Detail's spatial step is drawn"
        );
        surface_ready(&mut editor);
        let log = attach_log(&mut editor);
        for amount in [60.0, 80.0, 100.0] {
            let _ = slide(&mut editor, "set-detail", "sharpening", amount);
            let revision = editor.session.draft.as_ref().unwrap().draft_revision;
            let surfaces = editor.surfaces();
            assert!(surfaces.gpu.is_some(), "the plan is drawn");
            assert_eq!(surfaces.gpu_tag, Some(revision), "tagged with its tick");
        }
        let records = logged(&mut editor, &log);
        assert_eq!(jobs(&records), 0, "no preview job per tick");
        let ticks = events(&records, "gpu_preview_tick");
        assert_eq!(ticks.len(), 3);
        assert!(ticks.iter().all(|tick| tick["path"] == "gpu"));
        // The release commits. The committed stack's job renders no proxy: its one frame behind
        // the GPU's is the exact render reduced to the view; the boundary stays resident, and at
        // rest the GPU draws the committed stack itself, its view plan and then its tiles.
        let log = attach_log(&mut editor);
        let _ = let_go(&mut editor, "set-detail", "sharpening");
        assert!(run_commit(&mut editor));
        deliver_until(&mut editor, "the reduced Fit frame", |editor| {
            !editor.gpu.has_drag() && editor.presentation.presented_reduced
        });
        let records = logged(&mut editor, &log);
        let shown = events(&records, "preview_displayed");
        assert!(
            shown.iter().any(|frame| frame["reduced"] == true),
            "the exact render reduced to the view: {shown:?}"
        );
        assert!(
            !shown
                .iter()
                .any(|frame| frame["proxy"] == true && frame["reduced"] == false),
            "no proxy of the committed stack: {shown:?}"
        );
        assert_eq!(
            events(&records, "gpu_boundary_resident")[0]["why"],
            "draft-ended"
        );
        let surfaces = editor.surfaces();
        assert!(
            editor.gpu_rest_plan().is_some() && surfaces.gpu.is_some() && !surfaces.gpu_hold,
            "the committed Detail stack's view plan drawn at rest"
        );
        assert!(
            surfaces.gpu_rest.is_some(),
            "and its picture at rest in tiles, the Fit frame being smaller than the stage"
        );
        finish(editor, catalog);
    }

    /// A drag of a layer after a committed Detail layer starts from the same boundary as the
    /// Detail drag, the stack's first layer's input, which stays resident between the two: no
    /// boundary is derived again, and its plan runs Detail's spatial step, which the surface
    /// keeps by content, then Basic's colour, every tick drawn on the GPU with no preview job.
    #[test]
    fn gpu_detail_a_drag_after_detail_starts_from_detail_input() {
        let catalog = catalog("suffix");
        let (mut editor, _, _) = real_photo(&catalog);
        let _ = editor.update(Message::View(ViewMessage::Resized(900.0, 600.0)));
        let _ = slide(&mut editor, "set-detail", "sharpening", 60.0);
        let _ = let_go(&mut editor, "set-detail", "sharpening");
        assert!(run_commit(&mut editor));
        deliver_until(&mut editor, "the committed Detail frame", |editor| {
            !editor.gpu.has_drag() && editor.presentation.presented_reduced
        });
        assert!(
            editor.gpu.holds_boundary(),
            "the Detail drag's boundary is resident"
        );
        surface_ready(&mut editor);
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, "set-basic", "exposure", 0.2);
        let records = logged(&mut editor, &log);
        assert_eq!(editor.gpu.summary()["drag"]["boundary"]["layer"], 0);
        assert_eq!(editor.gpu.ticks().2, 0, "no boundary is derived");
        assert_eq!(jobs(&records), 0, "its first tick is drawn on the GPU");
        // The plan runs from Detail's input: Detail's spatial step, then Basic's colour.
        assert!(editor.surfaces().gpu.is_some());
        assert_eq!(spatial_program(&editor).as_deref(), Some("lf_detail"));
        let log = attach_log(&mut editor);
        for exposure in [0.4, 0.6] {
            let _ = slide(&mut editor, "set-basic", "exposure", exposure);
        }
        let records = logged(&mut editor, &log);
        assert_eq!(jobs(&records), 0, "no preview job per tick");
        assert!(
            events(&records, "gpu_preview_tick")
                .iter()
                .all(|tick| tick["path"] == "gpu")
        );
        let _ = editor.update(Message::Draft(
            super::super::message::draft::DraftMessage::Cancel,
        ));
        finish(editor, catalog);
    }

    /// What the surface keys the spatial step's pipelines by: its clamp and mask, its planes, its
    /// passes and its applies, but for every word's value and whether an apply is the identity.
    fn spatial_shape(editor: &Editor) -> Option<String> {
        editor.surfaces().gpu.and_then(|plan| {
            plan.steps.iter().find_map(|step| match step {
                GpuStep::Spatial(spatial) => {
                    let passes: Vec<_> = spatial
                        .passes
                        .iter()
                        .map(|pass| {
                            let (kernel, inputs) = (&pass.kernel, &pass.inputs);
                            format!(
                                "{kernel} {inputs:?} {} {} {:?}",
                                pass.output, pass.source, pass.shape
                            )
                        })
                        .collect();
                    let applies: Vec<_> = spatial
                        .applies
                        .iter()
                        .map(|apply| {
                            let (function, planes) = (&apply.function, &apply.planes);
                            format!("{function} {planes:?} {}", apply.words)
                        })
                        .collect();
                    Some(format!(
                        "clamps {} masked {}: {:?} {passes:?} {applies:?}",
                        spatial.clamps,
                        spatial.mask.is_some(),
                        spatial.planes,
                    ))
                }
                _ => None,
            })
        })
    }

    /// A drag of a Detail strength or a Presence field from zero, through values of both signs
    /// where the field has them, back to zero and off it again: every tick's spatial step has the
    /// shape of the first, so the surface draws all of them from one compiled sequence, and every
    /// tick after the boundary is held is drawn on the GPU with no preview job. Colour crossing
    /// zero adds and removes noise reduction's coarsest level on the CPU; Dehaze crossing it adds
    /// and removes a unit, and its first frame stores the atmospheric light the later ticks read.
    #[test]
    fn gpu_detail_and_presence_drags_across_zero_keep_one_sequence() {
        for (name, committed, action, field, values) in [
            (
                "colour",
                Some(("set-detail", "sharpening", 40.0)),
                "set-detail",
                "colour",
                [30.0, 60.0, 0.0, 25.0, 0.0],
            ),
            (
                "dehaze",
                None,
                "set-presence",
                "dehaze",
                [40.0, -30.0, 0.0, 20.0, 0.0],
            ),
        ] {
            let catalog = catalog(&format!("across-{name}"));
            let (mut editor, _, _) = real_photo(&catalog);
            let _ = editor.update(Message::View(ViewMessage::Resized(900.0, 600.0)));
            if let Some((action, field, value)) = committed {
                let _ = slide(&mut editor, action, field, value);
                let _ = let_go(&mut editor, action, field);
                assert!(run_commit(&mut editor));
                deliver_until(&mut editor, "the committed frame", |editor| {
                    !editor.gpu.has_drag() && editor.presentation.presented_reduced
                });
            }
            editor.gpu.surface = Some(SurfaceReport::default());
            let _ = slide(&mut editor, action, field, values[0]);
            deliver_until(&mut editor, "the boundary", |editor| {
                editor.gpu.holds_boundary()
            });
            let first = spatial_shape(&editor).expect("the first tick's spatial step");
            surface_ready(&mut editor);
            let log = attach_log(&mut editor);
            for &value in &values[1..] {
                let _ = slide(&mut editor, action, field, value);
                assert_eq!(
                    spatial_shape(&editor).as_ref(),
                    Some(&first),
                    "{name} at {value}: one sequence"
                );
            }
            let records = logged(&mut editor, &log);
            let ticks = events(&records, "gpu_preview_tick");
            assert_eq!(ticks.len(), values.len() - 1, "{name}");
            assert!(
                ticks.iter().all(|tick| tick["path"] == "gpu"),
                "{name}: {ticks:?}"
            );
            assert_eq!(jobs(&records), 0, "{name}: no preview job per tick");
            let _ = editor.update(Message::Draft(
                super::super::message::draft::DraftMessage::Cancel,
            ));
            finish(editor, catalog);
        }
    }

    /// A Detail Amount drag at 100% is drawn over the visible region at full scale, here the whole
    /// 480 × 320 photograph, which the window shows at that zoom: its first tick derives the
    /// boundary, the Detail layer's input over the window the region reads, cut from the source,
    /// and holds the frame on screen until the surface has evaluated the plan; from then on every
    /// tick is Detail's spatial step in its GPU shape, drawn on the GPU with no preview job and no
    /// view job.
    #[test]
    fn gpu_detail_a_drag_at_100_percent_is_drawn_on_the_gpu_with_no_job_per_tick() {
        let catalog = catalog("zoom");
        let (mut editor, _, _) = real_photo(&catalog);
        deliver_until(&mut editor, "the first frame", |editor| {
            editor.presentation.dimensions.is_some() && !editor.presentation.queue.is_busy()
        });
        editor.session.preview.view.zoom = luxforge_core::Zoom::Percent { value: 100.0 };
        let stage = editor.presentation.dimensions.expect("the photo's stage");
        let wanted = editor.desired_view_for(stage).expect("a visible region");
        editor.gpu.surface = Some(SurfaceReport::default());
        let log = attach_log(&mut editor);
        let _ = slide(&mut editor, "set-detail", "sharpening", 40.0);
        let records = logged(&mut editor, &log);
        let ticks = events(&records, "gpu_preview_tick");
        assert_eq!(ticks[0]["path"], "held");
        assert_eq!(ticks[0]["reason"], "surface-pending");
        let derived = events(&records, "gpu_boundary");
        assert_eq!(
            derived.len(),
            1,
            "the region's boundary derived at the tick"
        );
        assert_eq!(derived[0]["derived"], "cut");
        let summary = editor.gpu.summary();
        assert_eq!(summary["drag"]["zoom"], 100.0, "{summary}");
        assert_eq!(summary["drag"]["boundary"]["layer"], 0, "{summary}");
        assert_eq!(
            summary["drag"]["shape"], "gpu",
            "every unit fits the budget"
        );
        surface_ready(&mut editor);
        let log = attach_log(&mut editor);
        for amount in [60.0, 80.0, 100.0] {
            let _ = slide(&mut editor, "set-detail", "sharpening", amount);
            let surfaces = editor.surfaces();
            let plan = surfaces.gpu.expect("the region's plan is drawn");
            let region = plan.region.expect("a region plan");
            assert_eq!(
                region.rect,
                [wanted.x0, wanted.y0, wanted.x1(), wanted.y1()]
            );
            assert_eq!(spatial_program(&editor).as_deref(), Some("lf_detail"));
            assert!(!editor.view_plan.in_flight, "no job for the view");
        }
        let records = logged(&mut editor, &log);
        assert_eq!(jobs(&records), 0, "no preview job per tick");
        let ticks = events(&records, "gpu_preview_tick");
        assert_eq!(ticks.len(), 3);
        assert!(ticks.iter().all(|tick| tick["path"] == "gpu"), "{ticks:?}");
        let _ = editor.update(Message::Draft(
            super::super::message::draft::DraftMessage::Cancel,
        ));
        finish(editor, catalog);
    }
}
