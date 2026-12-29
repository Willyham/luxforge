//! The Detail units on the GPU: the program in `detail.wgsl` and the passes, planes and words each
//! unit describes for it (`docs/design/gpu-preview.md`, "Spatial programs").
//!
//! Each description is the CPU unit's own structure, pass for pass, at the scale the unit was
//! compiled for: noise reduction's Oklab input, then per level the horizontal and vertical passes
//! of its kernel (the B3 a-trous kernel at full resolution, a sampled Gaussian at a proxy's scale)
//! and the level's soft shrinkage, accumulated over the levels; sharpening's Oklab input, the blur
//! and the guide smoothed together, and the cored, gated and limited change of lightness. Every
//! coefficient is a word holding the `f32` the CPU unit holds, every kernel's taps included, so a
//! drag, a radius or a scale changes words and never a pass's module.
//!
//! **Shared pipelines.** Only the Oklab passes read their unit's input; every other pass reads
//! planes alone, so the same kernel is one module whichever unit or level runs it. Each level's
//! shrinkage reads three planes, the first level's reading its smoothing twice where later ones
//! read the change accumulated so far, so all of them are one module too. Both units together run
//! their 17 passes from 6 modules: the two Oklab passes (the second runs noise reduction's apply
//! in its source), the two smoothing passes, the shrinkage and the sharpening.
//!
//! Lateral fringe removal, which runs first when it is on, is one pass that reads its input at the
//! sixteen pixels around where red and around where blue lies.
//!
//! Defringe, which runs next when it is on, adds two passes of its own to one of the Oklab pass:
//! the least and greatest lightness within reach, across and then down.
//!
//! **Planes.** Noise reduction holds four half-precision `rgba16float` planes at the boundary's
//! size: the current and next levels' smoothed Oklab, swapped each level, and two that each level's
//! horizontal pass and shrinkage share in turn, so that the change accumulated so far is never
//! overwritten before the next level reads it. The last level's change is the one plane the apply
//! reads. Lightness is held less one half (`lf_detail_lightness_offset`), where a half's step is
//! finer. Sharpening holds three planes of one or two channels that half precision holds: the
//! lightness, the blur and guide's horizontal pass and then the change of lightness its apply
//! reads, and the blur and guide smoothed. In one operation they take the three noise reduction
//! leaves free beside the plane of its own its apply reads, so the two units together hold 48 bytes a pixel; sharpening alone takes `r32float`
//! and `rg32float` planes of its own, 28 bytes a pixel, since half precision saves nothing under
//! three channels. Every plane at half precision moves the units' figures against the CPU from a
//! mean ΔE00 of 0.0001 to about 0.03, far inside the spatial limits
//! (`gpu_detail_plane_precision_is_measured`, `docs/specs/performance.md`, "Plane precision").
use super::filters::Kernel;
use crate::{
    GpuProgram, GpuProgramKind,
    render::gpu::{
        GpuApply, GpuPass, GpuPassShape, GpuPlane, GpuPlaneFormat, GpuPlaneSize, GpuSpatialUnit,
        Word, Words,
    },
};

/// The Detail program: every kernel and apply its two units describe. Enabled, and held by the
/// release gate (`cargo xtask gpu-qualification`) against the reference renderer's frame on the
/// corpus's Detail family (`docs/specs/performance.md`, "GPU Detail program").
pub static DETAIL_PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_detail",
    source: include_str!("detail.wgsl"),
    kind: GpuProgramKind::Spatial,
    words: 0,
    enabled: true,
};

// The smoothing passes' forms, as `detail.wgsl` names them.
const FORM_EVERY: u32 = 0;
const FORM_PAIR: u32 = 1;
const FORM_SAME: u32 = 2;

const EACH: GpuPassShape = GpuPassShape::Texels { span: [1, 1] };

/// `kernel`'s slot: its tap count, then each tap's offset and weight in the CPU's order.
fn slot(kernel: &Kernel) -> Option<Vec<Word>> {
    let mut words = vec![Word::U(u32::try_from(kernel.taps.len()).ok()?)];
    for &(offset, weight) in &kernel.taps {
        words.push(Word::U(i32::try_from(offset).ok()?.cast_unsigned()));
        words.push(Word::F(weight));
    }
    Some(words)
}

/// A full-resolution plane of `format`.
fn plane(format: GpuPlaneFormat, scratch: bool) -> GpuPlane {
    GpuPlane {
        format,
        size: GpuPlaneSize::Reduced(1),
        scratch,
    }
}

/// A pass of `kernel`, which reads planes alone.
fn pass(kernel: &'static str, inputs: &[usize], output: usize, words: usize) -> GpuPass {
    GpuPass {
        kernel,
        inputs: inputs.to_vec(),
        output,
        words,
        source: 0,
        shape: EACH,
        reads_source: false,
        unit: 0,
    }
}

/// The pass that writes its unit's input in Oklab to `output`: the one that reads it.
fn lab(output: usize, words: usize) -> GpuPass {
    GpuPass {
        reads_source: true,
        ..pass("lf_detail_lab", &[], output, words)
    }
}

/// The words of one smoothing pass: its form, then its kernels' slots.
fn smoothing(words: &mut Words, form: u32, kernels: &[&Kernel]) -> Option<usize> {
    let mut all = vec![Word::U(form)];
    for kernel in kernels {
        all.extend(slot(kernel)?);
    }
    Some(words.push(&all))
}

/// The words of one of sharpening's smoothing passes: the blur's kernel and the guide's, or that one
/// kernel once where they are the same, as at Radius 1, so the pass smooths once for both.
fn blur_and_guide(words: &mut Words, blur: &Kernel, guide: &Kernel) -> Option<usize> {
    if blur.same(guide) {
        smoothing(words, FORM_SAME, &[blur])
    } else {
        smoothing(words, FORM_PAIR, &[blur, guide])
    }
}

/// Noise reduction: the input in Oklab, then for each level its two smoothing passes and its
/// shrinkage, and the apply adding the accumulated change. `kernels` and `thresholds` are the
/// unit's per level, `details` its luminance and colour detail.
pub(super) fn denoise(
    kernels: &[[Kernel; 2]],
    thresholds: &[[f32; 2]],
    details: [f32; 2],
) -> Option<GpuSpatialUnit> {
    let levels = kernels.len();
    if levels == 0 || thresholds.len() != levels {
        return None;
    }
    // A and B hold the current and next levels' smoothed Oklab; P and Q take turns as a level's
    // horizontal pass and the change it accumulates, so the last level's change is in P after an
    // odd number of levels and in Q after an even one.
    let (a, b, p, q) = (0, 1, 2, 3);
    let last = if levels % 2 == 1 { p } else { q };
    let planes = vec![
        plane(GpuPlaneFormat::Colour, true),
        plane(GpuPlaneFormat::Colour, true),
        plane(GpuPlaneFormat::Colour, last != p),
        plane(GpuPlaneFormat::Colour, last != q),
    ];
    let mut words = Words::default();
    let mut passes = Vec::with_capacity(1 + 3 * levels);
    // Whether any level shrinks, which the apply reads alone, then the Oklab pass's own word: a
    // strength leaving zero changes neither what that pass writes nor its key.
    let shrinks = thresholds
        .iter()
        .flatten()
        .any(|threshold| *threshold != 0.0);
    let apply = words.push(&[Word::U(u32::from(shrinks))]);
    let first = words.push(&[Word::U(0)]);
    passes.push(lab(a, first));
    for (level, (pair, threshold)) in kernels.iter().zip(thresholds).enumerate() {
        let (current, next) = if level % 2 == 0 { (a, b) } else { (b, a) };
        let (shared, before) = if level % 2 == 0 { (p, q) } else { (q, p) };
        let w = smoothing(&mut words, FORM_EVERY, &[&pair[0]])?;
        passes.push(pass("lf_detail_smooth_x", &[current], shared, w));
        let w = smoothing(&mut words, FORM_EVERY, &[&pair[1]])?;
        passes.push(pass("lf_detail_smooth_y", &[shared], next, w));
        let w = words.push(&[
            Word::U(u32::from(level > 0)),
            Word::F(threshold[0]),
            Word::F(threshold[1]),
            Word::F(details[0]),
            Word::F(details[1]),
        ]);
        // The first level has no change before it, which its first word says; it binds its
        // smoothing a second time so every level is the same module.
        let accumulated = if level > 0 { before } else { next };
        passes.push(pass(
            "lf_detail_shrink",
            &[current, next, accumulated],
            shared,
            w,
        ));
    }
    Some(GpuSpatialUnit {
        program: &DETAIL_PROGRAM,
        words: words.into_inner(),
        planes,
        passes,
        apply: GpuApply {
            function: "lf_detail_denoise",
            planes: vec![last],
            words: apply,
            // With every threshold zero the input returns before the change is read.
            identity: !shrinks,
        },
        block: None,
    })
}

/// Noise reduction for a drafted layer, whose strengths and details a drag moves: the levels'
/// bands and the first level's smoothed lightness, which only the input and the kernels decide, are
/// held, and one pass shrinks them all, so
/// a tick that moves a strength or a detail runs that pass alone. The first tick runs as many
/// passes as [`denoise`]'s four levels do: the input in Oklab, two smoothing passes a level, three
/// that pack the bands, and the shrinkage.
///
/// They are twelve channels, since the fourth level's lightness has no threshold at any strength,
/// in three `rgba16float` planes the link keeps across ticks
/// ([`GpuPlane::scratch`]): 24 bytes a pixel beside the change. A half holds a band's own small
/// values more finely than it holds the two smoothings the band is the difference of. The
/// smoothings and the horizontal passes are four scratch planes.
pub(super) fn denoise_held(
    kernels: &[[Kernel; 2]],
    thresholds: &[[f32; 2]],
    details: [f32; 2],
) -> Option<GpuSpatialUnit> {
    let kernels: &[[Kernel; 2]; 4] = kernels.try_into().ok()?;
    let thresholds: &[[f32; 2]; 4] = thresholds.try_into().ok()?;
    if thresholds[3][0] != 0.0 {
        return None;
    }
    // Three smoothings in turn, the horizontal pass, the three packed bands and the change.
    let (across, bands, change) = (3, 4, 7);
    let planes = (0..8)
        .map(|number| plane(GpuPlaneFormat::Colour, number < bands))
        .collect();
    let mut words = Words::default();
    let shrinks = thresholds
        .iter()
        .flatten()
        .any(|threshold| *threshold != 0.0);
    let apply = words.push(&[Word::U(u32::from(shrinks))]);
    let first = words.push(&[Word::U(0)]);
    let mut passes = vec![lab(0, first)];
    for (level, pair) in kernels.iter().enumerate() {
        let (current, next) = (level % 3, (level + 1) % 3);
        let w = smoothing(&mut words, FORM_EVERY, &[&pair[0]])?;
        passes.push(pass("lf_detail_smooth_x", &[current], across, w));
        let w = smoothing(&mut words, FORM_EVERY, &[&pair[1]])?;
        passes.push(pass("lf_detail_smooth_y", &[across], next, w));
        // Each plane packs from two levels' bands, so from three smoothings, the oldest of which
        // the next level then overwrites.
        if level > 0 {
            let packed = level - 1;
            let w = words.push(&[Word::U(packed as u32)]);
            let smoothings = [(level + 2) % 3, current, next];
            passes.push(pass("lf_detail_pack", &smoothings, bands + packed, w));
        }
    }
    let mut all: Vec<Word> = Vec::with_capacity(10);
    all.extend(thresholds.iter().map(|threshold| Word::F(threshold[0])));
    all.extend(thresholds.iter().map(|threshold| Word::F(threshold[1])));
    all.extend(details.map(Word::F));
    let w = words.push(&all);
    let inputs = [bands, bands + 1, bands + 2];
    passes.push(pass("lf_detail_shrink_held", &inputs, change, w));
    Some(GpuSpatialUnit {
        program: &DETAIL_PROGRAM,
        words: words.into_inner(),
        planes,
        passes,
        apply: GpuApply {
            function: "lf_detail_denoise",
            planes: vec![change],
            words: apply,
            // With every threshold zero the input returns before the change is read.
            identity: !shrinks,
        },
        block: None,
    })
}

/// Defringe: the lightness of the input, its least and greatest within `radius` along each row and
/// then down each column, and the apply fading the chroma of a fringe. `words` are the unit's.
pub(super) fn defringe(radius: [u32; 2], words: &[f32]) -> Option<GpuSpatialUnit> {
    let (lightness, across, range) = (0, 1, 2);
    let planes = vec![
        plane(GpuPlaneFormat::HalfScalar, true),
        plane(GpuPlaneFormat::HalfPair, true),
        plane(GpuPlaneFormat::HalfScalar, false),
    ];
    let apply: Vec<Word> = words.iter().map(|word| Word::F(*word)).collect();
    let mut words = Words::default();
    let apply = words.push(&apply);
    let first = words.push(&[Word::U(radius[0]), Word::U(radius[1])]);
    Some(GpuSpatialUnit {
        program: &DETAIL_PROGRAM,
        words: words.into_inner(),
        planes,
        passes: vec![
            lab(lightness, first),
            pass("lf_detail_extent_x", &[lightness], across, first),
            pass("lf_detail_extent_y", &[across], range, first),
        ],
        apply: GpuApply {
            function: "lf_detail_defringe",
            planes: vec![range],
            words: apply,
            identity: false,
        },
        block: None,
    })
}

/// Lateral fringe removal: one pass resamples the unit's input along the radius and holds how much
/// red and blue change, which the apply adds. `words` are the unit's.
pub(super) fn lateral(words: &[f32]) -> Option<GpuSpatialUnit> {
    let mut all = Words::default();
    let first = all.push(&words.iter().map(|word| Word::F(*word)).collect::<Vec<_>>());
    Some(GpuSpatialUnit {
        program: &DETAIL_PROGRAM,
        words: all.into_inner(),
        planes: vec![plane(GpuPlaneFormat::HalfPair, false)],
        passes: vec![GpuPass {
            reads_source: true,
            ..pass("lf_detail_lateral_shift", &[], 0, first)
        }],
        apply: GpuApply {
            function: "lf_detail_lateral",
            planes: vec![0],
            words: first,
            identity: false,
        },
        block: None,
    })
}

/// Lens vignetting: a gain at the pixel, which needs no pass. `words` are the unit's.
pub(super) fn falloff(words: &[f32]) -> Option<GpuSpatialUnit> {
    let mut all = Words::default();
    let first = all.push(&words.iter().map(|word| Word::F(*word)).collect::<Vec<_>>());
    Some(GpuSpatialUnit {
        program: &DETAIL_PROGRAM,
        words: all.into_inner(),
        planes: Vec::new(),
        passes: Vec::new(),
        apply: GpuApply {
            function: "lf_detail_falloff",
            planes: Vec::new(),
            words: first,
            identity: false,
        },
        block: None,
    })
}

/// Capture sharpening: the input in Oklab, the blur (`kernels`) and the guide (`guide`) of its
/// lightness smoothed together, or once where they are one kernel, the change of lightness, and the apply adding it. `gain`,
/// `theta_squared` and `mask_squared` are the unit's.
pub(super) fn sharpen(
    kernels: &[Kernel; 2],
    guide: &[Kernel; 2],
    gain: f32,
    theta_squared: f32,
    mask_squared: f32,
) -> Option<GpuSpatialUnit> {
    // The lightness the blur, the guide and the change read; the blur and guide's horizontal
    // pass, which nothing reads once the vertical pass has, and then the change of lightness the
    // apply reads; and the blur and guide smoothed.
    let (oklab, across, smoothed) = (0, 1, 2);
    let change = across;
    let planes = vec![
        plane(GpuPlaneFormat::HalfScalar, true),
        plane(GpuPlaneFormat::HalfPair, false),
        plane(GpuPlaneFormat::HalfPair, true),
    ];
    let mut words = Words::default();
    let first = words.push(&[Word::F(gain), Word::F(theta_squared), Word::F(mask_squared)]);
    let mut passes = vec![lab(oklab, first)];
    let w = blur_and_guide(&mut words, &kernels[0], &guide[0])?;
    passes.push(pass("lf_detail_smooth_x", &[oklab], across, w));
    let w = blur_and_guide(&mut words, &kernels[1], &guide[1])?;
    passes.push(pass("lf_detail_smooth_y", &[across], smoothed, w));
    passes.push(pass(
        "lf_detail_sharpen_l",
        &[oklab, smoothed],
        change,
        first,
    ));
    Some(GpuSpatialUnit {
        program: &DETAIL_PROGRAM,
        words: words.into_inner(),
        planes,
        passes,
        apply: GpuApply {
            function: "lf_detail_sharpen",
            planes: vec![change],
            words: first,
            // A zero gain returns the input before the change is read.
            identity: gain == 0.0,
        },
        block: None,
    })
}

/// The words of one kernel's slot, for the desktop's per-kernel readback tests, which build their
/// passes from the description's own layout.
#[cfg(feature = "qualification")]
pub(super) fn slot_words(kernel: &Kernel) -> Vec<u32> {
    let mut words = Words::default();
    words.push(&slot(kernel).expect("a kernel of few taps"));
    words.into_inner()
}

/// Every kernel and apply the two units' descriptions name, for the core's WGSL validation, which
/// calls each.
#[cfg(test)]
pub(crate) fn functions() -> (Vec<&'static str>, Vec<&'static str>) {
    use crate::modules::SpatialUnit;
    let scale = crate::modules::SamplingScale { x: 1.0, y: 1.0 };
    let fringe = super::defringe::Fringe {
        amount: 10.0,
        hues: [30.0, 70.0],
    };
    let units = [
        super::denoise::Denoise::new(40.0, 50.0, 40.0, 50.0, scale)
            .gpu()
            .expect("noise reduction's description"),
        super::denoise::Denoise::every_level(40.0, 50.0, 40.0, 50.0, scale)
            .gpu()
            .expect("a drafted layer's noise reduction's description"),
        super::sharpen::Sharpen::new(50.0, 1.0, 25.0, 30.0, scale)
            .gpu()
            .expect("sharpening's description"),
        super::defringe::Defringe::new(fringe, fringe, scale)
            .gpu()
            .expect("defringe's description"),
        falloff(&[0.0; 5]).expect("lens vignetting's description"),
        lateral(&[0.0; 7]).expect("lateral fringe removal's description"),
    ];
    let mut kernels: Vec<&'static str> = Vec::new();
    let mut applies: Vec<&'static str> = Vec::new();
    for unit in &units {
        for pass in &unit.passes {
            if !kernels.contains(&pass.kernel) {
                kernels.push(pass.kernel);
            }
        }
        if !applies.contains(&unit.apply.function) {
            applies.push(unit.apply.function);
        }
    }
    (kernels, applies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        modules::{SamplingScale, SpatialUnit},
        render::gpu::{GPU_PASS_INPUTS, testing::wgsl_constant},
    };

    fn scale(x: f64, y: f64) -> SamplingScale {
        SamplingScale { x, y }
    }

    fn denoise_unit(luminance: f64, detail: f64, colour: f64, at: SamplingScale) -> GpuSpatialUnit {
        super::super::denoise::Denoise::new(luminance, detail, colour, detail, at)
            .gpu()
            .unwrap_or_else(|| panic!("noise reduction's description at {at:?}"))
    }

    fn sharpen_unit(
        amount: f64,
        radius: f64,
        detail: f64,
        masking: f64,
        at: SamplingScale,
    ) -> GpuSpatialUnit {
        super::super::sharpen::Sharpen::new(amount, radius, detail, masking, at)
            .gpu()
            .unwrap_or_else(|| panic!("sharpening's description at {at:?}"))
    }

    /// The constants the program restates are the `f32` values the CPU holds, bit for bit: the
    /// Oklab matrices `colour::oklab` narrows and the neutral chroma snap.
    #[test]
    fn the_restated_constants_are_the_cpus() {
        let bits = |values: &[f32]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
        for (name, matrix) in crate::colour::oklab::MATRICES {
            for (row, values) in matrix.iter().enumerate() {
                assert_eq!(
                    bits(&wgsl_constant(
                        &DETAIL_PROGRAM,
                        &format!("lf_detail_{name}_{row}")
                    )),
                    bits(values),
                    "{name} row {row}"
                );
            }
        }
        assert_eq!(
            bits(&wgsl_constant(
                &DETAIL_PROGRAM,
                "lf_detail_neutral_chroma_snap"
            )),
            bits(&[super::super::filters::NEUTRAL_CHROMA_SNAP])
        );
        use super::super::{denoise, sharpen};
        for (name, cpu) in [
            ("tone_pivot", denoise::TONE_PIVOT),
            ("tone_power", denoise::TONE_POWER),
            ("tone_least", denoise::TONE_RANGE[0]),
            ("tone_most", denoise::TONE_RANGE[1]),
            ("sharpen_limit", sharpen::LIMIT),
        ] {
            assert_eq!(
                bits(&wgsl_constant(
                    &DETAIL_PROGRAM,
                    &format!("lf_detail_{name}")
                )),
                bits(&[cpu]),
                "{name}"
            );
        }
    }

    /// Every setting's extremes at every scale the host compiles Detail at: each pass reads at
    /// most four planes, never its own output and only planes already written, names words inside
    /// the unit's, and only the Oklab pass reads the unit's input; the apply reads the one plane
    /// no later unit may reuse; and every kernel slot holds the CPU unit's taps.
    #[test]
    fn every_description_is_well_formed() {
        for at in [
            scale(1.0, 1.0),
            scale(0.999, 1.0),
            scale(1.0, 0.5),
            scale(0.286, 0.286),
            scale(0.1716, 0.1717),
            scale(0.01, 0.01),
        ] {
            for unit in [
                denoise_unit(100.0, 0.0, 100.0, at),
                denoise_unit(1.0, 100.0, 0.0, at),
                denoise_unit(0.0, 50.0, 1.0, at),
                sharpen_unit(150.0, 3.0, 100.0, 0.0, at),
                sharpen_unit(1.0, 0.5, 0.0, 100.0, at),
            ] {
                let mut written = vec![false; unit.planes.len()];
                for pass in &unit.passes {
                    assert!(pass.inputs.len() <= GPU_PASS_INPUTS);
                    assert!(!pass.inputs.contains(&pass.output), "{}", pass.kernel);
                    for &input in &pass.inputs {
                        assert!(
                            written[input],
                            "{} reads a plane not yet written",
                            pass.kernel
                        );
                    }
                    assert!(pass.words < unit.words.len());
                    assert_eq!(pass.reads_source, pass.kernel == "lf_detail_lab");
                    written[pass.output] = true;
                }
                assert_eq!(unit.apply.planes.len(), 1);
                for &plane in &unit.apply.planes {
                    assert!(written[plane] && !unit.planes[plane].scratch);
                }
                assert_eq!(
                    unit.planes.iter().filter(|plane| !plane.scratch).count(),
                    1,
                    "only the apply's plane outlives the unit's passes"
                );
            }
        }
    }

    /// The slots hold each kernel's taps as the CPU unit holds them: the offsets as integers and
    /// the weights' bits, in order.
    #[test]
    fn a_slot_is_the_cpus_kernel() {
        for kernel in [Kernel::b3(8), Kernel::gaussian(0.29), Kernel::gaussian(7.9)] {
            let words = {
                let mut words = Words::default();
                words.push(&slot(&kernel).unwrap());
                words.into_inner()
            };
            assert_eq!(words[0] as usize, kernel.taps.len());
            for (tap, &(offset, weight)) in kernel.taps.iter().enumerate() {
                assert_eq!(i64::from(words[1 + 2 * tap].cast_signed()), offset);
                assert_eq!(words[2 + 2 * tap], weight.to_bits());
            }
        }
    }

    /// Where the blur and the guide are one kernel on an axis, as at Radius 1, that axis' pass
    /// smooths it once; where they differ, both.
    #[test]
    fn one_kernel_is_smoothed_once() {
        for (radius, at, forms) in [
            (1.0, scale(1.0, 1.0), [FORM_SAME, FORM_SAME]),
            (1.0, scale(0.29, 0.31), [FORM_SAME, FORM_SAME]),
            (1.4, scale(1.0, 1.0), [FORM_PAIR, FORM_PAIR]),
        ] {
            let unit = sharpen_unit(40.0, radius, 25.0, 0.0, at);
            let taken: Vec<u32> = unit.passes[1..3]
                .iter()
                .map(|pass| unit.words[pass.words])
                .collect();
            assert_eq!(taken, forms, "radius {radius} at {at:?}");
        }
    }

    /// A drag changes words and no module: every setting of a unit's structure, at every scale,
    /// describes the same passes of the same kernels over the same planes. Only crossing a
    /// strength's zero changes the structure (a unit, or Colour's fourth level).
    #[test]
    fn a_drag_changes_only_words() {
        let shape = |unit: GpuSpatialUnit| {
            (
                unit.planes,
                unit.passes
                    .iter()
                    .map(|pass| (pass.kernel, pass.inputs.clone(), pass.output))
                    .collect::<Vec<_>>(),
                unit.apply.function,
                unit.apply.planes,
            )
        };
        let reference = shape(sharpen_unit(50.0, 1.0, 25.0, 0.0, scale(1.0, 1.0)));
        for (amount, radius, detail, masking) in [
            (1.0, 0.5, 0.0, 0.0),
            (150.0, 3.0, 100.0, 100.0),
            (73.0, 2.2, 40.0, 60.0),
        ] {
            for at in [scale(1.0, 1.0), scale(0.29, 0.31), scale(0.05, 0.05)] {
                assert_eq!(
                    shape(sharpen_unit(amount, radius, detail, masking, at)),
                    reference
                );
            }
        }
        // Three levels without Colour, four with it; within each, every strength and detail.
        let without = shape(denoise_unit(40.0, 50.0, 0.0, scale(1.0, 1.0)));
        let with = shape(denoise_unit(40.0, 50.0, 40.0, scale(1.0, 1.0)));
        for (luminance, detail, colour) in [
            (1.0, 0.0, 0.0),
            (100.0, 100.0, 0.0),
            (0.0, 30.0, 1.0),
            (100.0, 0.0, 100.0),
        ] {
            for at in [scale(1.0, 1.0), scale(0.29, 0.31), scale(0.05, 0.05)] {
                let reference = if colour == 0.0 { &without } else { &with };
                assert_eq!(
                    &shape(denoise_unit(luminance, detail, colour, at)),
                    reference
                );
            }
        }
    }

    /// A drafted layer's noise reduction: as many passes as the four levels it stands in for, the
    /// bands and the change the planes that outlive a tick, each written by one pass, every input
    /// written before it is read, and only the last pass's words and the apply's moved by a
    /// strength or a detail.
    #[test]
    fn a_drafted_strength_moves_only_the_last_pass() {
        let make = |luminance, detail, colour, at| {
            super::super::denoise::Denoise::every_level(luminance, detail, colour, detail, at)
                .gpu()
                .expect("a description")
        };
        for at in [scale(1.0, 1.0), scale(0.29, 0.31), scale(0.05, 0.05)] {
            let unit = make(40.0, 50.0, 40.0, at);
            assert_eq!(
                unit.passes.len(),
                denoise_unit(40.0, 50.0, 40.0, at).passes.len()
            );
            let mut written = vec![0; unit.planes.len()];
            for pass in &unit.passes {
                assert!(!pass.inputs.contains(&pass.output));
                assert!(pass.inputs.iter().all(|&input| written[input] > 0));
                written[pass.output] += 1;
            }
            for (plane, writes) in unit.planes.iter().zip(&written) {
                assert!(plane.scratch || *writes == 1);
            }
            assert_eq!(unit.planes.iter().filter(|plane| !plane.scratch).count(), 4);
            let last = unit.passes.last().unwrap();
            assert_eq!(last.kernel, "lf_detail_shrink_held");
            assert_eq!(unit.apply.planes, [last.output]);
            for (luminance, detail, colour) in [(90.0, 10.0, 5.0), (0.0, 50.0, 70.0)] {
                let moved = make(luminance, detail, colour, at);
                assert_eq!(moved.passes, unit.passes);
                assert_eq!(
                    moved.words[1..last.words],
                    unit.words[1..last.words],
                    "only the shrinkage's words and the apply's"
                );
                assert_ne!(moved.words[last.words..], unit.words[last.words..]);
            }
        }
    }

    /// The words are a pure function of the unit's coefficients: two units that describe
    /// themselves identically produce identical descriptions.
    #[test]
    fn the_words_follow_the_description() {
        let at = scale(0.3, 0.3);
        let make = || super::super::denoise::Denoise::new(40.0, 50.0, 40.0, 50.0, at);
        let (first, second) = (make(), make());
        assert_eq!(first.describe(), second.describe());
        assert_eq!(first.gpu(), second.gpu());
        let make = || super::super::sharpen::Sharpen::new(60.0, 1.4, 25.0, 30.0, at);
        let (first, second) = (make(), make());
        assert_eq!(first.describe(), second.describe());
        assert_eq!(first.gpu(), second.gpu());
    }

    /// A Detail layer's GPU shape — what a GPU plan's drafted layer is compiled in — holds both
    /// units and noise reduction's every level whatever the values, one at zero the identity
    /// through its words, so a drag across a strength's zero, Colour's included, changes words
    /// alone. The CPU's shape holds only the units, and the levels, the values need.
    #[test]
    fn the_gpu_shape_holds_both_units_and_every_level() {
        use crate::modules::{Processing, SpatialOperation, ToolModule};
        use serde_json::json;
        let module = super::super::DetailModule::new();
        let compile = |payload: serde_json::Value, shaped: bool, at: SamplingScale| {
            let stage = crate::Stage {
                width: 600,
                height: 400,
            };
            let full = crate::Stage {
                width: (600.0 / at.x) as u32,
                height: (400.0 / at.y) as u32,
            };
            let at = crate::CompileStage::sampled(stage, full).shaped(shaped);
            match module
                .compile(super::super::DETAIL_EFFECT, 1, &payload, at)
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
        let structure = |units: &[GpuSpatialUnit]| {
            units
                .iter()
                .map(|unit| {
                    let passes: Vec<_> = unit
                        .passes
                        .iter()
                        .map(|pass| (pass.kernel, pass.inputs.clone(), pass.output))
                        .collect();
                    // Whether an apply is the identity is the tick's, as its words are.
                    let apply = &unit.apply;
                    let applied = (apply.function, apply.planes.clone(), apply.words);
                    (unit.planes.clone(), passes, applied)
                })
                .collect::<Vec<_>>()
        };
        let identities = |units: &[GpuSpatialUnit]| -> Vec<bool> {
            units.iter().map(|unit| unit.apply.identity).collect()
        };
        for at in [scale(1.0, 1.0), scale(0.29, 0.31)] {
            let neutral = described(&compile(json!({}), true, at));
            assert_eq!(neutral.len(), 2, "noise reduction and sharpening");
            for (payload, identity) in [
                (json!({"sharpening": 40}), [true, false]),
                (json!({"luminance": 30}), [false, true]),
                (json!({"colour": 30}), [false, true]),
                (
                    json!({"sharpening": 150, "luminance": 100, "colour": 100, "radius": 3}),
                    [false, false],
                ),
            ] {
                let shaped = described(&compile(payload.clone(), true, at));
                assert_eq!(structure(&shaped), structure(&neutral), "{payload}");
                assert_eq!(identities(&shaped), identity, "{payload}");
            }
            // Every threshold and the gain are zero: no level shrinks and nothing is sharpened.
            let [denoise, sharpen] = [&neutral[0], &neutral[1]];
            let shrinks: Vec<&GpuPass> = denoise
                .passes
                .iter()
                .filter(|pass| pass.kernel == "lf_detail_shrink_held")
                .collect();
            let [shrink] = shrinks[..] else {
                panic!("one pass shrinks every level");
            };
            assert_eq!(denoise.words[shrink.words..shrink.words + 8], [0; 8]);
            assert_eq!(sharpen.words[sharpen.apply.words], 0.0_f32.to_bits());
            // Each is the identity through its apply's own word, which says so before the apply
            // reads the change its passes write.
            assert_eq!(identities(&neutral), [true, true]);
            assert_eq!(denoise.words[denoise.apply.words], 0);
            // The CPU's shape: nothing at zero, one unit for one strength, and three levels
            // without Colour.
            assert!(compile(json!({}), false, at).is_empty());
            let cpu = described(&compile(json!({"luminance": 30}), false, at));
            assert_eq!(cpu.len(), 1);
            let levels = cpu[0]
                .passes
                .iter()
                .filter(|pass| pass.kernel == "lf_detail_shrink")
                .count();
            assert_eq!(levels, 3);
        }
    }
}
