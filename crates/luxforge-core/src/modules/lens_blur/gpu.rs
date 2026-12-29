//! Lens blur on the GPU: `lens_blur.wgsl`, and the passes, planes and words that run it.
use super::unit::LensBlur;
use crate::{
    GpuProgram, GpuProgramKind,
    render::gpu::{
        GpuApply, GpuPass, GpuPassShape, GpuPlane, GpuPlaneFormat, GpuPlaneSize, GpuSpatialUnit,
        Word, Words,
    },
};

pub static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_lens_blur",
    source: include_str!("lens_blur.wgsl"),
    kind: GpuProgramKind::Spatial,
    words: 0,
    enabled: true,
};

/// Each level's block means beside their nearness, then its gather over them; the apply blends the
/// gathered levels. The unit's storage block is the depth map.
pub(super) fn describe(unit: &LensBlur) -> GpuSpatialUnit {
    let mut words = Words::default();
    let (mut planes, mut passes, mut read) = (Vec::new(), Vec::new(), Vec::new());
    let mut apply = vec![Word::U(unit.levels.len() as u32)];
    for level in &unit.levels {
        let at = words.push(&[
            Word::U(level.step),
            Word::U(level.reach as u32),
            Word::F(level.cap),
            Word::F(unit.radius),
            Word::F(unit.focus),
            Word::F(unit.half),
            Word::U(unit.stage.width),
            Word::U(unit.stage.height),
            Word::U(unit.map.width),
            Word::U(unit.map.height),
        ]);
        let plane = |scratch| GpuPlane {
            format: GpuPlaneFormat::Quad,
            size: GpuPlaneSize::Reduced(level.step),
            scratch,
        };
        let means = planes.len();
        planes.extend([plane(true), plane(false)]);
        let pass = |kernel, inputs, output, reads_source| GpuPass {
            kernel,
            inputs,
            output,
            words: at,
            source: 0,
            shape: GpuPassShape::Texels { span: [1, 1] },
            reads_source,
            unit: 0,
        };
        passes.push(pass("lf_lens_blur_means", Vec::new(), means, true));
        passes.push(pass("lf_lens_blur_gather", vec![means], means + 1, false));
        read.push(means + 1);
        apply.push(Word::U(level.step));
        apply.extend(level.show.map(Word::F));
    }
    let apply = words.push(&apply);
    GpuSpatialUnit {
        program: &PROGRAM,
        words: words.into_inner(),
        planes,
        passes,
        apply: GpuApply {
            function: "lf_lens_blur_apply",
            planes: read,
            words: apply,
            identity: unit.radius == 0.0,
        },
        block: Some(unit.map.words.clone()),
    }
}

/// The kernels and applies [`describe`] names, for the shipped programs' own validation.
#[cfg(test)]
pub(crate) fn functions() -> (Vec<&'static str>, Vec<&'static str>) {
    (
        vec!["lf_lens_blur_means", "lf_lens_blur_gather"],
        vec!["lf_lens_blur_apply"],
    )
}
