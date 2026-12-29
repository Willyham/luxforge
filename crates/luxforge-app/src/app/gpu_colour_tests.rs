//! The GPU programs of the seven pointwise colour units (`docs/design/gpu-preview.md`), qualified
//! against their CPU units on this host's device, and the conversion that hands their plans to the
//! photo surface.
//!
//! - Every program the core ships passes the surface's own calling convention, with the surface's
//!   own prelude, so the core's test copy of the prelude cannot drift from it unnoticed.
//! - The converter turns a colour plan into one colour step per unit and names what the surface
//!   cannot run yet.
//! - Each unit's program, run through the surface's own assembled shader over a dense synthetic
//!   grid (negative, in-range and over-range linear values, and every parameter extreme), meets
//!   the pointwise limits against its CPU unit, and never gives a non-finite value where the CPU
//!   gives a finite one.
//! - The precision of `pow`, `exp`, `exp2`, `cos`, `atan2` and the cube root the programs build from
//!   `pow`, under this backend's compile options, is measured rather than assumed.
//!
//! A test with no adapter prints that it was skipped and asserts nothing: the skip is the report,
//! and `cargo test` counting it as passed does not make it GPU evidence.
use super::gpu_plan::{program, surface_plan};
use super::gpu_qualification::{Stream, codes, figures, grid, worst};
use luxforge_core::{
    BASIC_EFFECT, CREATIVE_EFFECT, CURVE_EFFECT, CompileStage, GPU_PROGRAMS, GpuAnswer,
    GpuPlanRequest, GpuProgramKind, LOOK_EFFECT, Layer, MIXER_EFFECT, ModuleRegistry,
    POINT_COLOUR_EFFECT, PointwiseColor, PreparedArtifact, Processing, Recipe, Stage,
    VIGNETTE_EFFECT, gpu_plan,
};
use luxforge_gpu::{
    GpuBoundary, GpuPlan, GpuProgram, GpuStep, PositionMap, TexelMap, qualification::Qualifier,
    qualification::boundary, validate_step,
};
use luxforge_reference::look::{STANDARD, standard_knots};
use luxforge_reference::preview_error::{self, Class, Rgb8, Statistics};
use luxforge_test_macros::slow;
use serde_json::{Value, json};
use std::sync::Arc;

// ---- Without a device -------------------------------------------------------------------------

/// The core validates its programs against a copy of the surface's prelude; this holds every one
/// to the surface's real prelude and checks, so the two copies cannot drift apart unnoticed.
#[test]
fn gpu_colour_every_shipped_program_passes_the_surfaces_own_convention() {
    assert!(!GPU_PROGRAMS.is_empty());
    let mut entries = std::collections::HashSet::new();
    for shipped in GPU_PROGRAMS {
        assert!(entries.insert(shipped.entry), "{} twice", shipped.entry);
        // A spatial program's step is its planes and passes too; `gpu_presence` checks it.
        if shipped.kind == GpuProgramKind::Spatial {
            continue;
        }
        assert_eq!(shipped.kind, GpuProgramKind::Colour, "{}", shipped.entry);
        let step = GpuStep::colour(GpuProgram::new(shipped.entry, shipped.source));
        if let Err(error) = validate_step(&step) {
            panic!(
                "{} does not pass the surface's convention:\n{error}",
                shipped.entry
            );
        }
    }
}

/// The surface encodes its output with the core's quantizer, and the test reference's tables the
/// widget crate's own tests install are the same, bit for bit.
#[test]
fn gpu_colour_the_output_encoding_is_the_cores_and_the_references() {
    assert!(super::gpu_plan::install_output_encoding());
    let installed = luxforge_gpu::output_encoding().expect("installed");
    assert_eq!(*installed, super::gpu_plan::output_encoding());
    for (index, threshold) in installed.thresholds.iter().enumerate() {
        let reference = luxforge_reference::srgb::decode_encoded((index as f64 + 0.5) / 255.0);
        let narrowed = reference as f32;
        let first = if f64::from(narrowed) < reference {
            narrowed.next_up()
        } else {
            narrowed
        };
        assert_eq!(threshold.to_bits(), first.to_bits(), "threshold {index}");
    }
    for (code, decoded) in installed.decoded.iter().enumerate() {
        let reference = luxforge_reference::srgb::decode(code as u8) as f32;
        assert_eq!(decoded.to_bits(), reference.to_bits(), "code {code}");
    }
}

fn registry() -> ModuleRegistry {
    ModuleRegistry::builtin()
}

fn recipe(layers: Vec<Layer>) -> Recipe {
    Recipe {
        layers,
        ..Recipe::default()
    }
}

/// A RAW's geometry pass preserves the range of its f32 boundary like the CPU's linear render.
#[test]
fn gpu_colour_raw_geometry_tail_preserves_the_float_range() {
    use luxforge_gpu::BoundaryFormat;

    let Some(qualifier) =
        Qualifier::headless("gpu_colour_raw_geometry_tail_preserves_the_float_range")
    else {
        return;
    };
    assert!(super::gpu_plan::install_output_encoding());

    // Separate masked Basic layers are valid targets and allow the recipe to exercise several
    // individually bounded exposure edits before and after its crop.
    let masks: Vec<_> = (0..8)
        .map(|index| {
            let mut mask = luxforge_core::Mask::new(format!("Range probe {index}"));
            mask.components.push(luxforge_core::Component::new(
                "Full",
                luxforge_core::ComponentMode::Add,
                "linear",
                json!({"x0": -1.0, "y0": 0.0, "x1": 0.0, "y1": 0.0}),
            ));
            mask
        })
        .collect();
    let basic = |index: usize, exposure: f64| Layer {
        mask: Some(masks[index].id.clone()),
        ..Layer::new(BASIC_EFFECT, json!({"exposure": exposure}))
    };
    let mut layers: Vec<_> = (0..4).map(|index| basic(index, 5.0)).collect();
    layers.push(Layer::new(
        luxforge_core::CROP_EFFECT,
        json!({"angle": 4.0, "x": 0.1, "y": 0.1, "width": 0.8, "height": 0.8}),
    ));
    layers.extend((4..8).map(|index| basic(index, -5.0)));
    let recipe = Recipe {
        layers,
        masks,
        ..Recipe::default()
    };
    let core = planned(
        &registry(),
        &recipe,
        GpuPlanRequest::fit(0, stage(32, 32), stage(32, 32)).linear(),
    );
    let boundary = GpuBoundary::from_linear(
        BoundaryFormat::Float,
        32,
        32,
        2,
        [[0.25, 0.25, 0.25, 1.0]; 32 * 32],
    )
    .expect("a full-float RAW boundary");
    let plan = surface_plan(&core, boundary).expect("the core plan converts");
    let drawn = qualifier
        .evaluate_codes(&plan)
        .expect("the linear geometry tail draws");

    let source = luxforge_core::LinearImage::new(32, 32, vec![0.25; 32 * 32 * 3])
        .expect("a finite linear source");
    let context = luxforge_core::RenderContext::new();
    let cpu = luxforge_core::render(
        &registry(),
        luxforge_core::RenderSource::Linear {
            image: &source,
            settings: Default::default(),
        },
        &recipe,
        luxforge_core::RenderOptions::default(),
        &context,
    )
    .expect("the CPU recipe renders")
    .frame(luxforge_core::SnapshotId::new())
    .expect("the CPU frame draws");
    assert_eq!(drawn.len(), (cpu.width * cpu.height) as usize);
    for (gpu, cpu) in drawn.iter().zip(cpu.rgba.chunks_exact(4)) {
        assert_eq!(
            &gpu[..3],
            &cpu[..3],
            "the geometry intermediate preserves range"
        );
    }
}

/// The full colour stack the corpus check measures: a full Basic layer, a Tone curve, the mixer
/// and a vignette.
fn colour_stack() -> Vec<Layer> {
    vec![
        Layer::new(
            BASIC_EFFECT,
            json!({
                "exposure": 0.5, "contrast": 25.0, "highlights": -30.0, "shadows": 30.0,
                "whites": -15.0, "blacks": 15.0, "vibrance": 30.0, "saturation": 15.0,
                "temperature": 20.0, "tint": -10.0
            }),
        ),
        Layer::new(
            CURVE_EFFECT,
            json!({"luminance": [[0.0, 0.0], [0.25, 0.2], [0.75, 0.8], [1.0, 1.0]]}),
        ),
        Layer::new(
            MIXER_EFFECT,
            json!({
                "red-hue": 30, "orange-saturation": -40, "green-saturation": 40,
                "aqua-hue": -25, "blue-luminance": -30, "magenta-saturation": 25
            }),
        ),
        Layer::new(
            VIGNETTE_EFFECT,
            json!({"amount": -60, "midpoint": 40, "roundness": 20, "feather": 60}),
        ),
    ]
}

fn stage(width: u32, height: u32) -> Stage {
    Stage { width, height }
}

fn planned(
    registry: &ModuleRegistry,
    recipe: &Recipe,
    request: GpuPlanRequest,
) -> luxforge_core::GpuPlan {
    match gpu_plan(registry, recipe, request).expect("the stack compiles") {
        GpuAnswer::Plan(plan) => *plan,
        GpuAnswer::Fallback(reason) => panic!("expected a plan, got {reason}"),
    }
}

fn flat_boundary(width: u32, height: u32) -> GpuBoundary {
    boundary(
        width,
        height,
        1,
        &vec![[0.25; 3]; (width * height) as usize],
    )
    .unwrap()
}

/// A colour plan becomes one colour step per unit, in recipe order, each with its operation's
/// position map and its unit's words and block; what the surface cannot run yet is named.
#[test]
fn gpu_colour_plans_convert_to_one_step_per_unit_or_name_what_the_surface_lacks() {
    let registry = registry();
    // The colour stack with a RAW look between Basic and the Tone curve, where its order places it.
    let mut layers = colour_stack();
    layers.insert(1, look(&standard_knots(&STANDARD), 1.2, 0.8, 100.0));
    let stack = recipe(layers);
    let plan = planned(
        &registry,
        &stack,
        GpuPlanRequest::fit(0, stage(64, 48), stage(640, 480)).qualifying(),
    );
    let converted = surface_plan(&plan, flat_boundary(64, 48)).expect("a runnable plan");
    let entries: Vec<&str> = converted
        .steps
        .iter()
        .map(|step| match step {
            GpuStep::Colour { program, .. } => program.entry.as_ref(),
            GpuStep::Masked(_) | GpuStep::Geometry(_) | GpuStep::Clipping(_) => {
                panic!("an unmasked stack with no tail converts to colour steps")
            }
            GpuStep::Spatial(_) => panic!("a colour stack has no spatial step"),
        })
        .collect();
    // The stack has no RAW development, so Basic's rendered tail follows its scene part.
    assert_eq!(
        entries,
        [
            "lf_basic_scene",
            "lf_basic_tone",
            "lf_basic_tone",
            "lf_basic_colour_adjust",
            "lf_look_look",
            "lf_curve_tone_curve",
            "lf_mixer_mixer",
            "lf_vignette_vignette",
        ]
    );
    assert_eq!(converted.texels, TexelMap::IDENTITY);
    for (step, unit) in converted
        .steps
        .iter()
        .zip(plan.content.iter().flat_map(|operation| &operation.units))
    {
        let GpuStep::Colour {
            program: converted,
            position,
        } = step
        else {
            panic!("an unmasked stack converts to colour steps");
        };
        assert_eq!(*position, PositionMap::IDENTITY);
        assert_eq!(converted, &program(unit));
        assert_eq!(
            converted.block.len(),
            unit.block.as_ref().map_or(0, |block| block.len())
        );
    }
    // The vignette after a straightened crop runs in output space, after a resample the surface
    // does not draw yet.
    let mut cropped = colour_stack();
    cropped.insert(
        3,
        Layer::new(
            luxforge_core::CROP_EFFECT,
            json!({"angle": 4.0, "x": 0.1, "y": 0.1, "width": 0.8, "height": 0.8}),
        ),
    );
    let plan = planned(
        &registry,
        &recipe(cropped),
        GpuPlanRequest::fit(0, stage(64, 48), stage(640, 480)).qualifying(),
    );
    assert_eq!(plan.output.len(), 1, "the vignette is an output operation");
    // The tail joins the steps, and the vignette runs after it, at the output pixel.
    let converted = surface_plan(&plan, flat_boundary(64, 48)).unwrap();
    let tail = converted
        .steps
        .iter()
        .position(|step| matches!(step, GpuStep::Geometry(_)))
        .expect("a tail");
    assert_eq!(converted.steps.len(), tail + 2, "the vignette follows it");
    // A boundary that does not lie inside the plan's stage; a window of it does, at its origin.
    let plan = planned(
        &registry,
        &stack,
        GpuPlanRequest::fit(0, stage(64, 48), stage(640, 480)).qualifying(),
    );
    let error = surface_plan(&plan, flat_boundary(80, 48)).unwrap_err();
    assert_eq!(error.code(), "boundary-size");
    let error =
        super::gpu_plan::surface_plan_at(&plan, flat_boundary(32, 48), (40, 0), None).unwrap_err();
    assert_eq!(error.code(), "boundary-size");
    let window =
        super::gpu_plan::surface_plan_at(&plan, flat_boundary(32, 40), (16, 8), None).unwrap();
    assert_eq!(window.texels.origin, [16.0, 8.0]);
}

/// A perspective warp's tail converts to the surface's projective tail, the plan's homography in
/// `f32`, with no coordinate grid held for it: the boundary's job computes none.
#[test]
fn gpu_colour_a_perspective_tail_needs_no_grid() {
    let registry = registry();
    let plan = planned(
        &registry,
        &recipe(vec![
            Layer::new(BASIC_EFFECT, json!({"exposure": 0.5})),
            Layer::new(
                luxforge_core::PERSPECTIVE_EFFECT,
                json!({"horizontal": 20, "vertical": -10}),
            ),
        ]),
        GpuPlanRequest::fit(0, stage(64, 48), stage(640, 480)).qualifying(),
    );
    let geometry = &plan.geometry;
    let matrix = geometry
        .projective()
        .expect("a perspective is a homography");
    assert!(geometry.affine().is_none() && !geometry.needs_grid());
    let converted = surface_plan(&plan, flat_boundary(64, 48)).expect("no grid is needed");
    let output = geometry.output();
    let reads = geometry.reads;
    let expected = luxforge_gpu::GpuTail::projective(
        (output.width, output.height),
        [reads.x0, reads.y0, reads.x1(), reads.y1()],
        geometry.clamps,
        matrix.map(|value| value as f32),
    );
    assert!(
        converted
            .steps
            .iter()
            .any(|step| *step == GpuStep::Geometry(expected.clone())),
        "{:?}",
        converted.steps
    );
}

/// The CPU units `layer` compiles to over `stage`, as the host compiles them.
fn cpu_units(
    registry: &ModuleRegistry,
    layer: &Layer,
    artifacts: &[Arc<PreparedArtifact>],
    stage: Stage,
) -> Vec<Arc<dyn PointwiseColor>> {
    let (module, _) = registry
        .effect(&layer.effect_id)
        .expect("a built-in effect");
    let (effect, format) = (&layer.effect_id, layer.effect_format);
    let at = CompileStage::exact(stage);
    let compiled = if artifacts.is_empty() {
        module.compile(effect, format, &layer.payload, at)
    } else {
        module
            .capabilities()
            .expect("a module that binds artifacts")
            .compile_bound(
                effect,
                format,
                &layer.payload,
                at,
                artifacts,
                &luxforge_core::path::StrokeTable::default(),
            )
    };
    match compiled.expect("the layer compiles") {
        Processing::Color(operation) => operation.units().to_vec(),
        other => panic!("expected a colour operation, got {other:?}"),
    }
}

/// What one case measured.
struct Measured {
    /// The program's `f32` output through the reference quantizer, against the CPU unit's output
    /// through the same quantizer: the figures a program is qualified by.
    program: Statistics,
    /// The codes the stage draws, through the hardware's sRGB encoding of the same output, against
    /// the CPU's: the program's figures plus the hardware encoder's rounding, reported beside them.
    drawn: Statistics,
    /// The program meets the pointwise limits and the finiteness rule.
    passed: bool,
    /// Channels the CPU computed finite and the GPU did not.
    non_finite: usize,
    /// Channels the CPU itself computed non-finite, which the hard rule does not cover.
    cpu_non_finite: usize,
    /// The largest difference in linear light, relative to `max(1, |cpu|)`, over the channels the
    /// CPU computed within `[-1, 2]` from a pixel whose input lies within `[-1, 16]`. An extreme
    /// input (a half float's largest value beside small ones) leaves both processors' small
    /// channels as the rounding of an Oklab round trip at that scale, so it says nothing of the
    /// program's precision; its codes still count in the statistics.
    linear: f64,
}

/// `layer` over the grid on the device against its CPU units.
fn measure(
    qualifier: &Qualifier,
    registry: &ModuleRegistry,
    layer: &Layer,
    artifacts: &[Arc<PreparedArtifact>],
    (width, height): (u32, u32),
    seed: u64,
) -> Measured {
    let stage = stage(width, height);
    let inputs = grid(width, height, seed);
    // The CPU: every unit over each row in order, nothing clamped between them.
    let units = cpu_units(registry, layer, artifacts, stage);
    let mut cpu = inputs.clone();
    for (y, row) in cpu.chunks_mut(width as usize).enumerate() {
        for unit in &units {
            unit.apply_row(y as u32, 0, row);
        }
    }
    // The GPU: the same layer planned from its input, converted and evaluated.
    let mut recipe = recipe(vec![layer.clone()]);
    recipe.artifacts = artifacts.iter().cloned().collect();
    let plan = planned(
        registry,
        &recipe,
        GpuPlanRequest::exact(0, stage).qualifying(),
    );
    let held_boundary = boundary(width, height, seed, &inputs).expect("a boundary");
    let converted = surface_plan(&plan, held_boundary).expect("a runnable plan");
    let gpu = qualifier
        .evaluate(&converted)
        .expect("a qualification readback");
    let drawn = qualifier
        .evaluate_codes(&converted)
        .expect("a qualification readback");

    let (mut non_finite, mut cpu_non_finite, mut linear) = (0, 0, 0.0_f64);
    for ((cpu, gpu), input) in cpu.iter().zip(&gpu).zip(&inputs) {
        let ordinary = input.iter().all(|value| (-1.0..=16.0).contains(value));
        for channel in 0..3 {
            let (c, g) = (cpu[channel], gpu[channel]);
            if !c.is_finite() {
                cpu_non_finite += 1;
            } else if !g.is_finite() {
                non_finite += 1;
            } else if ordinary && (-1.0..=2.0).contains(&c) {
                let difference = f64::from((g - c).abs()) / f64::from(c.abs().max(1.0));
                linear = linear.max(difference);
            }
        }
    }
    let reference = codes(cpu.iter().copied());
    let candidate: Vec<u8> = drawn
        .iter()
        .flat_map(|code| [code[0], code[1], code[2]])
        .collect();
    let program = codes(gpu.iter().map(|texel| [texel[0], texel[1], texel[2]]));
    let frame = |bytes| Rgb8::new(width, height, bytes).expect("a whole frame");
    let compare = |candidate| {
        preview_error::compare(frame(candidate), frame(&reference), [0, 0, width, height])
            .expect("comparable frames")
    };
    let program = compare(&program);
    let passed = preview_error::verdict(&program, Class::Pointwise).passed() && non_finite == 0;
    Measured {
        program,
        drawn: compare(&candidate),
        passed,
        non_finite,
        cpu_non_finite,
        linear,
    }
}

/// Every case of one unit, measured and reported; each enabled program must meet the pointwise
/// limits and the finiteness rule on every case. A disabled program is reported with its misses.
fn qualify(test: &str, entry: &str, cases: Vec<(String, Layer)>, size: (u32, u32)) {
    qualify_bound(test, entry, cases, &[], size);
}

/// [`qualify`] of layers that bind `artifacts`.
fn qualify_bound(
    test: &str,
    entry: &str,
    cases: Vec<(String, Layer)>,
    artifacts: &[Arc<PreparedArtifact>],
    size: (u32, u32),
) {
    let Some(qualifier) = super::gpu_qualification::headless(test) else {
        return;
    };
    eprintln!("{test}: adapter {}", qualifier.adapter());
    let shipped = GPU_PROGRAMS
        .iter()
        .find(|program| program.entry == entry)
        .expect("a shipped program");
    let registry = registry();
    let (mut programs, mut drawn, mut missed) = (Vec::new(), Vec::new(), Vec::new());
    let (mut linear, mut non_finite) = (0.0_f64, 0);
    for (index, (name, layer)) in cases.iter().enumerate() {
        let measured = measure(
            &qualifier,
            &registry,
            layer,
            artifacts,
            size,
            0x6c66_0000 + index as u64,
        );
        eprintln!(
            "{entry} {name}: program {} | drawn {} | non-finite {} (CPU non-finite {}) | linear \
             rel {:.2e}{}",
            figures(&measured.program),
            figures(&measured.drawn),
            measured.non_finite,
            measured.cpu_non_finite,
            measured.linear,
            if measured.passed { "" } else { " MISS" }
        );
        programs.push(measured.program);
        drawn.push(measured.drawn);
        linear = linear.max(measured.linear);
        non_finite += measured.non_finite;
        if !measured.passed {
            missed.push(name.clone());
        }
    }
    eprintln!(
        "{entry} worst of {} cases at {}x{}: program {} | drawn {} | non-finite {non_finite} | \
         linear rel {linear:.2e}; enabled {}",
        cases.len(),
        size.0,
        size.1,
        figures(&worst(&programs)),
        figures(&worst(&drawn)),
        shipped.enabled
    );
    if shipped.enabled {
        assert!(
            missed.is_empty(),
            "{entry} is enabled and misses on {missed:?}"
        );
    } else if !missed.is_empty() {
        eprintln!("{entry} ships disabled and misses on {missed:?}");
    }
}

fn basic(payload: Value) -> Layer {
    Layer::new(BASIC_EFFECT, payload)
}

/// The size of every grid but the vignette's: 65,536 pixels.
const GRID: (u32, u32) = (256, 256);

#[test]
fn gpu_colour_exposure_meets_the_pointwise_limits() {
    let cases = [-5.0, -1.3, 0.7, 5.0]
        .map(|ev: f64| (format!("{ev:+} EV"), basic(json!({"exposure": ev}))))
        .to_vec();
    qualify(
        "gpu_colour_exposure_meets_the_pointwise_limits",
        "lf_basic_scene",
        cases,
        GRID,
    );
}

#[test]
fn gpu_colour_white_balance_meets_the_pointwise_limits() {
    let cases = [
        (-100.0, -100.0),
        (-100.0, 100.0),
        (100.0, -100.0),
        (100.0, 100.0),
        (37.0, -12.0),
    ]
    .map(|(temperature, tint): (f64, f64)| {
        (
            format!("temperature {temperature:+} tint {tint:+}"),
            basic(json!({"temperature": temperature, "tint": tint})),
        )
    })
    .to_vec();
    qualify(
        "gpu_colour_white_balance_meets_the_pointwise_limits",
        "lf_basic_scene",
        cases,
        GRID,
    );
}

#[test]
#[slow]
fn gpu_colour_tone_meets_the_pointwise_limits() {
    let mut cases = Vec::new();
    for contrast in [
        -0.1,
        0.1,
        -0.18,
        0.18,
        -0.3,
        0.3,
        -1.6,
        1.6,
        -1.7,
        1.7,
        -1e-4,
        1e-4,
        -1e-6,
        1e-6,
        -1e-20,
        1e-20,
        -f64::from_bits(1),
        f64::from_bits(1),
    ] {
        cases.push((
            format!("small contrast {contrast:+}"),
            basic(json!({"contrast": contrast})),
        ));
    }
    for field in ["contrast", "highlights", "shadows", "whites", "blacks"] {
        for value in [-100.0, 100.0] {
            cases.push((format!("{field} {value:+}"), basic(json!({ field: value }))));
        }
    }
    for (name, payload) in [
        (
            "all +100",
            json!({"contrast": 100, "highlights": 100, "shadows": 100, "whites": 100, "blacks": 100}),
        ),
        (
            "all -100",
            json!({"contrast": -100, "highlights": -100, "shadows": -100, "whites": -100, "blacks": -100}),
        ),
        (
            "alternating",
            json!({"contrast": -100, "highlights": 100, "shadows": -100, "whites": 100, "blacks": -100}),
        ),
        (
            "the corpus's Basic",
            json!({"contrast": 25, "highlights": -30, "shadows": 30, "whites": -15, "blacks": 15}),
        ),
    ] {
        cases.push((name.to_owned(), basic(payload)));
    }
    qualify(
        "gpu_colour_tone_meets_the_pointwise_limits",
        "lf_basic_tone",
        cases,
        GRID,
    );
}

#[test]
#[slow]
fn gpu_colour_colour_adjust_meets_the_pointwise_limits() {
    let cases = [
        (-100.0, 0.0),
        (100.0, 0.0),
        (0.0, -100.0),
        (0.0, 100.0),
        (-100.0, -100.0),
        (100.0, 100.0),
        (100.0, -100.0),
        (-100.0, 100.0),
        (30.0, 15.0),
    ]
    .map(|(vibrance, saturation): (f64, f64)| {
        (
            format!("vibrance {vibrance:+} saturation {saturation:+}"),
            basic(json!({"vibrance": vibrance, "saturation": saturation})),
        )
    })
    .to_vec();
    qualify(
        "gpu_colour_colour_adjust_meets_the_pointwise_limits",
        "lf_basic_colour_adjust",
        cases,
        GRID,
    );
}

#[test]
#[slow]
fn gpu_colour_tone_curve_meets_the_pointwise_limits() {
    let zigzag: Vec<[f64; 2]> = (0..16)
        .map(|k| {
            let x = f64::from(k) / 15.0;
            [x, (x + if k % 2 == 0 { 0.0 } else { 0.06 }).min(1.0)]
        })
        .collect();
    let cases = [
        (
            "the corpus's S-curve",
            json!([[0.0, 0.0], [0.25, 0.2], [0.75, 0.8], [1.0, 1.0]]),
        ),
        (
            "a steep wall",
            json!([[0.0, 0.0], [0.5, 0.0], [0.505, 1.0], [1.0, 1.0]]),
        ),
        (
            "a lifted black and lowered white",
            json!([[0.0, 0.3], [1.0, 0.7]]),
        ),
        // Flat at encoded 0.5, which is exactly the threshold between codes 127 and 128, so every
        // pixel lands on it: what separates the program from the hardware encoder.
        ("flat on a code threshold", json!([[0.0, 0.5], [1.0, 0.5]])),
        ("flat", json!([[0.0, 0.45], [1.0, 0.45]])),
        ("crushed ends", json!([[0.2, 0.0], [0.8, 1.0]])),
        ("sixteen knots", json!(zigzag)),
        (
            "collapsed knots",
            json!([[0.0, 0.0], [0.4, 0.3], [0.400_000_01, 0.7], [1.0, 1.0]]),
        ),
    ]
    .map(|(name, points)| {
        (
            name.to_owned(),
            Layer::new(CURVE_EFFECT, json!({ "luminance": points })),
        )
    })
    .to_vec();
    qualify(
        "gpu_colour_tone_curve_meets_the_pointwise_limits",
        "lf_curve_tone_curve",
        cases,
        GRID,
    );
}

#[test]
#[slow]
fn gpu_colour_channel_curves_meet_the_pointwise_limits() {
    let cases = [
        (
            "the corpus's channel curves",
            json!({
                "luminance": [[0.0, 0.0], [0.25, 0.22], [0.75, 0.78], [1.0, 1.0]],
                "red": [[0.0, 0.0], [0.3, 0.24], [0.7, 0.77], [1.0, 1.0]],
                "green": [[0.0, 0.0], [0.5, 0.53], [1.0, 0.97]],
                "blue": [[0.0, 0.08], [1.0, 0.92]],
            }),
        ),
        (
            "one channel, the others straight",
            json!({"red": [[0.0, 0.1], [0.5, 0.35], [1.0, 1.0]]}),
        ),
        (
            "a steep wall per channel",
            json!({
                "red": [[0.0, 0.0], [0.5, 0.0], [0.505, 1.0], [1.0, 1.0]],
                "green": [[0.0, 0.5], [1.0, 0.5]],
                "blue": [[0.2, 0.0], [0.8, 1.0]],
            }),
        ),
    ]
    .map(|(name, payload)| (name.to_owned(), Layer::new(CURVE_EFFECT, payload)))
    .to_vec();
    qualify(
        "gpu_colour_channel_curves_meet_the_pointwise_limits",
        "lf_curve_channels",
        cases,
        GRID,
    );
}

/// A RAW look layer holding `knots`, `chroma`, `knee` and `amount`, written as the module stores
/// it. The look applies to RAW photos only; the qualification compiles and plans the layer
/// directly, as the renderer does, with no source kind to refuse it.
fn look(knots: &[[f64; 2]], chroma: f64, knee: f64, amount: f64) -> Layer {
    Layer::new(
        LOOK_EFFECT,
        json!({
            "look": "standard", "amount": amount, "tone": knots, "chroma": chroma, "knee": knee,
            "fit": null
        }),
    )
}

#[test]
#[slow]
fn gpu_colour_look_meets_the_pointwise_limits() {
    let standard = standard_knots(&STANDARD);
    let lifted = [[0.0, 0.08], [0.2, 0.3], [0.7, 0.8], [1.3, 0.95]];
    let cases = [
        ("Standard at 100", look(&standard, 1.2, 0.8, 100.0)),
        ("Standard at 35", look(&standard, 1.2, 0.8, 35.0)),
        ("Standard at 180", look(&standard, 1.2, 0.8, 180.0)),
        (
            "a lifted black, desaturated",
            look(&lifted, 0.75, 0.9, 100.0),
        ),
        (
            "two knots",
            look(&[[0.0, 0.0], [1.2, 1.0]], 1.1, 0.8, 100.0),
        ),
        ("a knee at 0.95", look(&standard, 1.2, 0.95, 100.0)),
    ]
    .map(|(name, layer)| (name.to_owned(), layer))
    .to_vec();
    qualify(
        "gpu_colour_look_meets_the_pointwise_limits",
        "lf_look_look",
        cases,
        GRID,
    );
}

const RANGES: [&str; 8] = [
    "red", "orange", "yellow", "green", "aqua", "blue", "purple", "magenta",
];

#[test]
#[slow]
fn gpu_colour_mixer_meets_the_pointwise_limits() {
    let mut cases = Vec::new();
    for property in ["hue", "saturation", "luminance"] {
        for value in [-100, 100] {
            let payload: serde_json::Map<String, Value> = RANGES
                .iter()
                .map(|range| (format!("{range}-{property}"), json!(value)))
                .collect();
            cases.push((
                format!("every {property} {value:+}"),
                Layer::new(MIXER_EFFECT, Value::Object(payload)),
            ));
        }
    }
    for range in RANGES {
        cases.push((
            format!("{range} at every extreme"),
            Layer::new(
                MIXER_EFFECT,
                json!({
                    format!("{range}-hue"): 100,
                    format!("{range}-saturation"): -100,
                    format!("{range}-luminance"): 100
                }),
            ),
        ));
    }
    let alternating: serde_json::Map<String, Value> = RANGES
        .iter()
        .enumerate()
        .flat_map(|(index, range)| {
            let sign = if index % 2 == 0 { 100 } else { -100 };
            [
                (format!("{range}-hue"), json!(sign)),
                (format!("{range}-saturation"), json!(-sign)),
                (format!("{range}-luminance"), json!(sign)),
            ]
        })
        .collect();
    cases.push((
        "alternating extremes".to_owned(),
        Layer::new(MIXER_EFFECT, Value::Object(alternating)),
    ));
    for value in [-100, 0, 100] {
        let mut payload: serde_json::Map<String, Value> = RANGES
            .iter()
            .enumerate()
            .map(|(index, range)| {
                let sign = if index % 2 == 0 { 1 } else { -1 };
                (format!("{range}-grey"), json!(sign * value))
            })
            .collect();
        payload.insert("black-and-white".to_owned(), json!(true));
        payload.insert("grade-shadows-hue".to_owned(), json!(210));
        payload.insert("grade-shadows-saturation".to_owned(), json!(value.max(0)));
        cases.push((
            format!("black and white, alternating mix {value:+}"),
            Layer::new(MIXER_EFFECT, Value::Object(payload)),
        ));
    }
    cases.push((
        "the corpus's mixer".to_owned(),
        Layer::new(
            MIXER_EFFECT,
            json!({
                "red-hue": 30, "orange-saturation": -40, "green-saturation": 40,
                "aqua-hue": -25, "blue-luminance": -30, "magenta-saturation": 25
            }),
        ),
    ));
    qualify(
        "gpu_colour_mixer_meets_the_pointwise_limits",
        "lf_mixer_mixer",
        cases,
        GRID,
    );
}

/// The mixer's calibration unit: the shadow tint alone at both ends, every primary at both ends of
/// each slider, and all seven together.
#[test]
#[slow]
fn gpu_colour_calibration_meets_the_pointwise_limits() {
    let mut cases: Vec<(String, Layer)> = Vec::new();
    for value in [-100, 100] {
        cases.push((
            format!("shadow tint {value:+}"),
            Layer::new(MIXER_EFFECT, json!({"calibration-shadow-tint": value})),
        ));
        for primary in ["red", "green", "blue"] {
            cases.push((
                format!("{primary} {value:+}"),
                Layer::new(
                    MIXER_EFFECT,
                    json!({
                        (format!("calibration-{primary}-hue")): value,
                        (format!("calibration-{primary}-saturation")): -value,
                    }),
                ),
            ));
        }
    }
    cases.push((
        "every control".to_owned(),
        Layer::new(
            MIXER_EFFECT,
            json!({
                "calibration-shadow-tint": 40, "calibration-red-hue": 35,
                "calibration-red-saturation": -20, "calibration-green-hue": 60,
                "calibration-green-saturation": -30, "calibration-blue-hue": -45,
                "calibration-blue-saturation": 50
            }),
        ),
    ));
    qualify(
        "gpu_colour_calibration_meets_the_pointwise_limits",
        "lf_mixer_calibration",
        cases,
        GRID,
    );
}

/// Point colour: one point's shifts at both ends and both range ends, and four points that overlap.
#[test]
#[slow]
fn gpu_colour_point_colour_meets_the_pointwise_limits() {
    let point = |index: usize, colour: [f64; 3], shifts: [f64; 3], range: f64| {
        let names = [
            "colour-hue",
            "colour-chroma",
            "colour-lightness",
            "hue",
            "saturation",
            "luminance",
            "range",
        ];
        names
            .iter()
            .zip(colour.into_iter().chain(shifts).chain([range]))
            .map(|(name, value)| (format!("point-{index}-{name}"), json!(value)))
            .collect::<serde_json::Map<_, _>>()
    };
    let red = [29.0, 18.0, 60.0];
    let mut cases: Vec<(String, Layer)> = Vec::new();
    for value in [-100.0, 100.0] {
        for range in [0.0, 50.0, 100.0] {
            cases.push((
                format!("red {value:+} range {range}"),
                Layer::new(
                    POINT_COLOUR_EFFECT,
                    serde_json::Value::Object(point(1, red, [value, value, -value], range)),
                ),
            ));
        }
    }
    let mut every = point(1, red, [60.0, 20.0, -30.0], 60.0);
    every.extend(point(2, [60.0, 12.0, 70.0], [-40.0, 50.0, 20.0], 70.0));
    every.extend(point(3, [140.0, 15.0, 55.0], [100.0, -100.0, 0.0], 50.0));
    every.extend(point(4, [250.0, 14.0, 50.0], [-70.0, 30.0, 60.0], 80.0));
    cases.push((
        "four points".to_owned(),
        Layer::new(POINT_COLOUR_EFFECT, serde_json::Value::Object(every)),
    ));
    qualify(
        "gpu_colour_point_colour_meets_the_pointwise_limits",
        "lf_point_colour",
        cases,
        GRID,
    );
}

/// The creative profile: a table with a turn in every cell and one of 65 points a side, over their
/// own domains, at a part amount, the whole and past it.
#[test]
#[slow]
fn gpu_colour_creative_profile_meets_the_pointwise_limits() {
    for (size, low, high) in [(5_usize, 0.0_f32, 1.0_f32), (65, -0.1, 0.9)] {
        let last = (size - 1) as f32;
        let mut words = vec![size as u32];
        words.extend([low, low, low, high, high, high].map(f32::to_bits));
        for index in 0..size.pow(3) {
            let [r, g, b] = [index % size, index / size % size, index / size / size]
                .map(|value| value as f32 / last);
            let wave = 0.05 * (17.0 * r + 11.0 * g).sin();
            words.extend([0.05 + 0.9 * r * r, 0.8 * g + 0.2 * b * r, b + wave].map(f32::to_bits));
        }
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let artifact = Arc::new(PreparedArtifact::of_bytes(
            "creative-lut",
            None,
            None,
            bytes.into(),
        ));
        let cases = [30.0, 100.0, 200.0]
            .map(|amount| {
                let payload =
                    json!({"profile": artifact.id.as_str(), "name": "Test", "amount": amount});
                let mut layer = Layer::new(CREATIVE_EFFECT, payload);
                layer.artifacts = vec![artifact.id.clone()];
                (format!("{size} points at {amount}"), layer)
            })
            .to_vec();
        qualify_bound(
            "gpu_colour_creative_profile_meets_the_pointwise_limits",
            "lf_creative_profile",
            cases,
            &[artifact],
            GRID,
        );
    }
}

/// The mixer program's grading stage over every range alone at full strength and both luminance
/// extremes, Global, the hue seam, Blending and Balance extremes, luminance alone, Global folded
/// into the tonal luminance at a shared and a separate width, Global's luminance alone, opposing
/// tints and grading over moved HSL fields, where the HSL stage runs first in the same round trip.
#[test]
#[slow]
fn gpu_colour_grade_meets_the_pointwise_limits() {
    let mut cases = Vec::new();
    for wheel in ["shadows", "midtones", "highlights", "global"] {
        for (hue, luminance) in [(30, 100), (210, -100)] {
            cases.push((
                format!("{wheel} hue {hue}, luminance {luminance:+}"),
                Layer::new(
                    MIXER_EFFECT,
                    json!({
                        format!("grade-{wheel}-hue"): hue,
                        format!("grade-{wheel}-saturation"): 100,
                        format!("grade-{wheel}-luminance"): luminance
                    }),
                ),
            ));
        }
    }
    cases.push((
        "the seam at 360".to_owned(),
        Layer::new(
            MIXER_EFFECT,
            json!({"grade-midtones-hue": 360, "grade-midtones-saturation": 100}),
        ),
    ));
    for (blending, balance) in [(0, -100), (0, 100), (100, -100), (100, 100)] {
        cases.push((
            format!("split toning, blending {blending}, balance {balance:+}"),
            Layer::new(
                MIXER_EFFECT,
                json!({
                    "grade-shadows-hue": 20, "grade-shadows-saturation": 100,
                    "grade-highlights-hue": 200, "grade-highlights-saturation": 100,
                    "grade-blending": blending, "grade-balance": balance
                }),
            ),
        ));
    }
    cases.push((
        "luminance alone".to_owned(),
        Layer::new(
            MIXER_EFFECT,
            json!({
                "grade-shadows-luminance": 100, "grade-midtones-luminance": -100,
                "grade-highlights-luminance": 100, "grade-global-luminance": -100,
                "grade-blending": 0
            }),
        ),
    ));
    for blending in [50, 10] {
        cases.push((
            format!("Global folded into the tonal luminance, blending {blending}"),
            Layer::new(
                MIXER_EFFECT,
                json!({
                    "grade-shadows-hue": 190, "grade-shadows-saturation": 60,
                    "grade-shadows-luminance": -50, "grade-midtones-luminance": 60,
                    "grade-highlights-luminance": 30, "grade-global-luminance": -40,
                    "grade-blending": blending
                }),
            ),
        ));
    }
    cases.push((
        "Global luminance alone".to_owned(),
        Layer::new(MIXER_EFFECT, json!({"grade-global-luminance": 100})),
    ));
    cases.push((
        "grading over HSL".to_owned(),
        Layer::new(
            MIXER_EFFECT,
            json!({
                "red-hue": 30, "orange-saturation": -40, "green-saturation": 40,
                "aqua-hue": -25, "blue-luminance": -30, "magenta-saturation": 25,
                "grade-shadows-hue": 190, "grade-shadows-saturation": 60,
                "grade-midtones-hue": 35, "grade-midtones-saturation": 25,
                "grade-midtones-luminance": 15, "grade-highlights-hue": 55,
                "grade-highlights-saturation": 60, "grade-highlights-luminance": -45,
                "grade-global-hue": 300, "grade-global-saturation": 10,
                "grade-global-luminance": 20, "grade-blending": 35, "grade-balance": -20
            }),
        ),
    ));
    qualify(
        "gpu_colour_grade_meets_the_pointwise_limits",
        "lf_mixer_mixer",
        cases,
        GRID,
    );
}

/// The settings whose f32 boundaries cannot be qualified take the declared reference path,
/// including qualification requests. Check the whole-frame reference against the independent
/// oracle without requiring an adapter: a missing GPU cannot conceal admission mistakes.
#[test]
fn gpu_colour_vignette_near_hard_boundaries_route_to_the_reference() {
    use luxforge_reference::vignette::{VignetteParams, vignette_pixel};

    let registry = registry();
    let source = luxforge_core::LinearImage::new(20, 20, vec![1.0; 400 * 3]).unwrap();
    let context = luxforge_core::RenderContext::new();
    // The recipe holds slider values; the oracle takes the strengths they apply.
    let strength = |field: &str, value: f64| {
        luxforge_core::slider_response("set-vignette", field).map_or(value, |r| r.strength(value))
    };
    for feather in [0.0, 0.0001, 0.01] {
        let params = VignetteParams {
            amount: strength("amount", -100.0),
            midpoint: strength("midpoint", 65.0),
            roundness: 0.0,
            feather,
        };
        let recipe = recipe(vec![Layer::new(
            VIGNETTE_EFFECT,
            json!({"amount": -100.0, "midpoint": 65.0, "roundness": 0.0, "feather": feather}),
        )]);
        for request in [
            GpuPlanRequest::exact(0, stage(20, 20)),
            GpuPlanRequest::exact(0, stage(20, 20)).qualifying(),
        ] {
            let answer = gpu_plan(&registry, &recipe, request).expect("a valid recipe");
            let fallback = answer.fallback().expect("an explicit reference fallback");
            assert_eq!(fallback.code(), "no-program");
            assert_eq!(fallback.layer(), Some(0));
            assert!(fallback.to_string().contains("vignette("));
        }
        let reference = luxforge_core::render(
            &registry,
            luxforge_core::RenderSource::Linear {
                image: &source,
                settings: Default::default(),
            },
            &recipe,
            luxforge_core::RenderOptions::default(),
            &context,
        )
        .expect("the whole-frame reference renders every edit")
        .frame(luxforge_core::SnapshotId::new())
        .expect("the reference frame encodes");
        for (i, pixel) in reference.rgba.chunks_exact(4).enumerate() {
            let expected =
                vignette_pixel((i % 20) as u32, (i / 20) as u32, 20, 20, [1.0; 3], &params).map(
                    |value| {
                        luxforge_reference::srgb::quantize(
                            luxforge_reference::srgb::encode_clamped(value),
                        )
                    },
                );
            assert_eq!(&pixel[..3], &expected, "feather {feather}, pixel {i}");
        }
    }
}

/// A circle crossing exact pixel centres exposes f32/f64 classification differences that a
/// large random colour grid can dilute. Qualify the supported spans with actual readback.
#[test]
#[slow]
fn gpu_colour_vignette_boundary_white_twenty_by_twenty() {
    use luxforge_reference::vignette::{VignetteParams, vignette_pixel};

    let Some(qualifier) =
        super::gpu_qualification::headless("gpu_colour_vignette_boundary_white_twenty_by_twenty")
    else {
        return;
    };
    eprintln!("vignette boundary: adapter {}", qualifier.adapter());
    let registry = registry();
    let mut missed = Vec::new();
    // The layer holds slider values; the oracle takes the strengths they apply.
    let strength = |field: &str, value: f64| {
        luxforge_core::slider_response("set-vignette", field).map_or(value, |r| r.strength(value))
    };
    for feather in [0.1, 0.101, 1.0] {
        let params = VignetteParams {
            amount: strength("amount", -100.0),
            midpoint: strength("midpoint", 65.0),
            roundness: 0.0,
            feather,
        };
        let layer = Layer::new(
            VIGNETTE_EFFECT,
            json!({"amount": -100.0, "midpoint": 65.0, "roundness": 0.0, "feather": feather}),
        );
        let plan = planned(
            &registry,
            &recipe(vec![layer]),
            GpuPlanRequest::exact(0, stage(20, 20)).qualifying(),
        );
        let input = boundary(20, 20, 0x7669_676e, &[[1.0; 3]; 400]).unwrap();
        let plan = surface_plan(&plan, input).expect("a runnable vignette plan");
        let gpu = qualifier.evaluate(&plan).expect("actual shader readback");
        let drawn = qualifier.evaluate_codes(&plan).expect("actual drawn codes");
        let reference: Vec<u8> = (0..400)
            .flat_map(|i| {
                vignette_pixel(i % 20, i / 20, 20, 20, [1.0; 3], &params).map(|value| {
                    luxforge_reference::srgb::quantize(luxforge_reference::srgb::encode_clamped(
                        value,
                    ))
                })
            })
            .collect();
        let program = codes(gpu.iter().map(|pixel| [pixel[0], pixel[1], pixel[2]]));
        let drawn: Vec<u8> = drawn
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        let compare = |bytes: &[u8]| {
            preview_error::compare(
                Rgb8::new(20, 20, bytes).unwrap(),
                Rgb8::new(20, 20, &reference).unwrap(),
                [0, 0, 20, 20],
            )
            .unwrap()
        };
        let program = compare(&program);
        let drawn = compare(&drawn);
        let finite = gpu
            .iter()
            .all(|pixel| pixel[..3].iter().all(|value| value.is_finite()));
        eprintln!(
            "vignette boundary feather {feather}: program {} | drawn {} | finite {finite}",
            figures(&program),
            figures(&drawn)
        );
        if !finite || !preview_error::verdict(&program, Class::Pointwise).passed() {
            missed.push(feather);
        }
    }
    assert!(
        missed.is_empty(),
        "vignette boundary misses at feathers {missed:?}"
    );

    // A neutral GPU-shaped draft remains an exact identity even at the unsupported boundary
    // settings; its shader returns before computing the mask or taking an encode/decode trip.
    for feather in [0.0, 0.0001, 0.01] {
        let layer = Layer::new(
            VIGNETTE_EFFECT,
            json!({"amount": 0, "midpoint": 65, "roundness": 0, "feather": feather}),
        );
        let plan = planned(
            &registry,
            &recipe(vec![layer]),
            GpuPlanRequest::exact(0, stage(20, 20)).drafted(0),
        );
        assert!(plan.operations().any(|operation| {
            operation
                .units
                .iter()
                .any(|unit| unit.program.entry == "lf_vignette_vignette")
        }));
        let pixel = [0.25, 0.5, 0.75];
        let input = boundary(20, 20, 0x7669_676e, &[pixel; 400]).unwrap();
        let plan = surface_plan(&plan, input).expect("a runnable neutral vignette plan");
        let gpu = qualifier
            .evaluate(&plan)
            .expect("actual neutral shader readback");
        for output in gpu {
            assert_eq!(&output[..3], &pixel, "neutral feather {feather}");
        }
    }
}

#[test]
#[slow]
fn gpu_colour_vignette_meets_the_pointwise_limits() {
    let mut cases = Vec::new();
    for amount in [-100, 100] {
        for roundness in [-100, 0, 100] {
            for (midpoint, feather) in [(0, 1), (50, 1), (50, 100), (100, 100), (0, 100)] {
                cases.push((
                    format!(
                        "amount {amount:+} roundness {roundness:+} midpoint {midpoint} feather \
                         {feather}"
                    ),
                    Layer::new(
                        VIGNETTE_EFFECT,
                        json!({
                            "amount": amount, "midpoint": midpoint, "roundness": roundness,
                            "feather": feather
                        }),
                    ),
                ));
            }
        }
    }
    cases.push((
        "the corpus's vignette".to_owned(),
        Layer::new(
            VIGNETTE_EFFECT,
            json!({"amount": -60, "midpoint": 40, "roundness": 20, "feather": 60}),
        ),
    ));
    for highlights in [40, 100] {
        cases.push((
            format!("highlights {highlights}"),
            Layer::new(
                VIGNETTE_EFFECT,
                json!({"amount": -100, "highlights": highlights}),
            ),
        ));
    }
    // A 3:2 stage, so the shape is not a circle.
    qualify(
        "gpu_colour_vignette_meets_the_pointwise_limits",
        "lf_vignette_vignette",
        cases,
        (384, 256),
    );
}

// ---- On a device: the transcendentals --------------------------------------------------------

/// A probe program: the function its second word selects, of the pair of `f32` inputs its block
/// holds for this pixel, the grid's width in its first word. Each case is written as the colour
/// programs write their calls, constant exponents included, so the backend compiles it as it
/// compiles theirs.
const PROBE: &str = "\
fn probe(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    let at = block + 2u * (u32(pos.y) * lf_word(words) + u32(pos.x));
    let x = lf_block_f32(at);
    let y = lf_block_f32(at + 1u);
    switch lf_word(words + 1u) {
        case 0u: { return vec3<f32>(pow(x, 1.0f / 2.4f), 0.0, 0.0); }
        case 1u: { return vec3<f32>(pow(x, 2.4), 0.0, 0.0); }
        case 2u: { return vec3<f32>(pow(x, y), 0.0, 0.0); }
        case 3u: { return vec3<f32>(exp(x), exp2(x), 0.0); }
        case 4u: {
            let a = abs(x);
            let estimate = pow(a, 1.0 / 3.0);
            let refined = (2.0 * estimate + a / (estimate * estimate)) / 3.0;
            return vec3<f32>(estimate, refined, 0.0);
        }
        case 5u: { return vec3<f32>(atan2(y, x), 0.0, 0.0); }
        case 6u: { return vec3<f32>(cos(x), sin(x), 0.0); }
        default: { return vec3<f32>(0.0); }
    }
}
";

/// The distance from `value` to `reference` in units of the `f32` spacing at `reference`.
fn ulps(value: f32, reference: f64) -> f64 {
    let narrowed = (reference as f32).abs();
    let spacing = f64::from(narrowed.next_up() - narrowed).max(f64::from(f32::MIN_POSITIVE));
    (f64::from(value) - reference).abs() / spacing
}

/// What one function measured: the largest error in units of the `f32` spacing at the reference
/// and relative to it, the largest absolute error, and how many outputs were not finite.
#[derive(Default)]
struct Precision {
    ulps: f64,
    relative: f64,
    absolute: f64,
    non_finite: usize,
}

impl Precision {
    fn add(&mut self, value: f32, reference: f64) {
        if !value.is_finite() {
            self.non_finite += 1;
            return;
        }
        self.ulps = self.ulps.max(ulps(value, reference));
        let absolute = (f64::from(value) - reference).abs();
        self.absolute = self.absolute.max(absolute);
        if reference != 0.0 {
            self.relative = self.relative.max(absolute / reference.abs());
        }
    }
}

/// Log-uniform in `[low, high]`.
fn log_uniform(stream: &mut Stream, low: f64, high: f64) -> f64 {
    (low.ln() + stream.unit() * (high / low).ln()).exp()
}

/// One probed function: its selector, what it is, its inputs and the `f64` reference of each of
/// its two outputs, `None` for an output it does not have.
struct Probe {
    selector: u32,
    name: &'static str,
    inputs: Vec<[f32; 2]>,
    reference: fn(f64, f64) -> [Option<f64>; 2],
}

/// The functions the colour programs call, over the domains they hand them.
fn probes(count: usize) -> Vec<Probe> {
    let mut stream = Stream(0x7072_6563);
    let mut inputs = |sample: &mut dyn FnMut(&mut Stream, usize) -> [f64; 2]| -> Vec<[f32; 2]> {
        (0..count)
            .map(|index| sample(&mut stream, index).map(|value| value as f32))
            .collect()
    };
    vec![
        Probe {
            selector: 0,
            name: "pow(x, 1/2.4), x in [0.0031308, 65504] (sRGB encode)",
            inputs: inputs(&mut |s, _| [log_uniform(s, 0.003_130_8, 65504.0), 0.0]),
            reference: |x, _| [Some(x.powf(f64::from(1.0_f32 / 2.4_f32))), None],
        },
        Probe {
            selector: 1,
            name: "pow(x, 2.4), x in [0.088, 128] (sRGB decode)",
            inputs: inputs(&mut |s, _| [log_uniform(s, 0.088, 128.0), 0.0]),
            reference: |x, _| [Some(x.powf(f64::from(2.4_f32))), None],
        },
        Probe {
            selector: 2,
            name: "pow(x, y), x in [1e-6, 2], y in [0.125, 8] (mixer L, vignette)",
            inputs: inputs(&mut |s, index| {
                if index % 2 == 0 {
                    [log_uniform(s, 1e-6, 1.0), log_uniform(s, 0.5, 2.0)]
                } else {
                    [log_uniform(s, 1e-4, 2.0), log_uniform(s, 0.125, 8.0)]
                }
            }),
            reference: |x, y| [Some(x.powf(y)), None],
        },
        Probe {
            selector: 3,
            name: "exp(x) (Tone's logistic), exp2(x) (the mixer's gamma), x in [-80, 80]",
            inputs: inputs(&mut |s, index| {
                let x = if index % 4 == 0 {
                    -1.0 + 2.0 * s.unit()
                } else {
                    -80.0 + 160.0 * s.unit()
                };
                [x, 0.0]
            }),
            reference: |x, _| [Some(x.exp()), Some(x.exp2())],
        },
        Probe {
            selector: 4,
            name: "cube root, x in [1e-30, 1e5]: pow(x, 1/3) [0], then one Newton step [1]",
            inputs: inputs(&mut |s, _| [log_uniform(s, 1e-30, 1e5), 0.0]),
            reference: |x, _| [Some(x.cbrt()), Some(x.cbrt())],
        },
        Probe {
            selector: 5,
            name: "atan2(y, x), every quadrant, radius in [1e-6, 100]",
            inputs: inputs(&mut |s, _| {
                let angle = (s.unit() * 2.0 - 1.0) * std::f64::consts::PI;
                let radius = log_uniform(s, 1e-6, 1e2);
                [radius * angle.cos(), radius * angle.sin()]
            }),
            reference: |x, y| [Some(y.atan2(x)), None],
        },
        Probe {
            selector: 6,
            name: "cos(x) [0], sin(x) [1], x in [-pi, pi]",
            inputs: inputs(&mut |s, _| [(s.unit() * 2.0 - 1.0) * std::f64::consts::PI, 0.0]),
            reference: |x, _| [Some(x.cos()), Some(x.sin())],
        },
    ]
}

/// The precision of each transcendental the colour programs use, under this backend's compile
/// options, over the domains the programs hand it: measured, not assumed, against `f64`
/// references of the very `f32` inputs. Every output is finite where the reference is.
#[test]
fn gpu_colour_transcendental_precision_is_measured() {
    let test = "gpu_colour_transcendental_precision_is_measured";
    let Some(qualifier) = super::gpu_qualification::headless(test) else {
        return;
    };
    eprintln!("{test}: adapter {}", qualifier.adapter());
    let (width, height) = (256_u32, 256_u32);
    let mut failures = Vec::new();
    for probe in probes((width * height) as usize) {
        let block: Vec<u32> = probe
            .inputs
            .iter()
            .flat_map(|pair| pair.map(f32::to_bits))
            .collect();
        let plan = GpuPlan {
            boundary: flat_boundary(width, height),
            texels: TexelMap::IDENTITY,
            steps: vec![GpuStep::colour(GpuProgram {
                words: vec![width, probe.selector],
                block: Arc::from(block),
                ..GpuProgram::new("probe", PROBE)
            })],
            region: None,
            lights: Vec::new(),
            lean: false,
        };
        let output = qualifier.evaluate(&plan).expect("a probe readback");
        let mut channels = [Precision::default(), Precision::default()];
        for (pair, texel) in probe.inputs.iter().zip(&output) {
            let expected = (probe.reference)(f64::from(pair[0]), f64::from(pair[1]));
            for (channel, expected) in expected.iter().enumerate() {
                if let Some(expected) = expected {
                    channels[channel].add(texel[channel], *expected);
                }
            }
        }
        for (channel, precision) in channels.iter().enumerate() {
            if (probe.reference)(1.0, 1.0)[channel].is_none() {
                continue;
            }
            eprintln!(
                "{} [output {channel}]: max {:.1} ulp, relative {:.2e}, absolute {:.2e}, \
                 non-finite {}",
                probe.name,
                precision.ulps,
                precision.relative,
                precision.absolute,
                precision.non_finite
            );
            if precision.non_finite > 0 {
                failures.push(format!("{} [output {channel}]", probe.name));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "non-finite where the reference is finite: {failures:?}"
    );
}
