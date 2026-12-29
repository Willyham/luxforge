//! The depth model and `task.find-depth`: the photo as the layer receives it, reduced and put to
//! the model, and its answer published as the photo's depth map.
use super::depth::{self, DEPTH_KIND, MAX_SIDE};
use crate::{
    ArtifactId, Error,
    artifacts::ArtifactMeta,
    capabilities::{
        context::ModuleContext,
        descriptor::{CapabilityDescriptor, CapabilityKind, ModelKind},
    },
    inference::{Precision, Tensor, TensorData},
    modules::ai::{
        analysis::{models::HUGGING_FACE_REDIRECTS, reduce},
        models::{ModelFile, Published},
        segment::resample,
    },
};

/// Depth Anything V2 Small, at the publisher's revision `4472b736`.
pub(super) const MODEL: ModelFile = ModelFile {
    resource: "depth-anything-v2-small",
    title: "Lens blur: depth (Depth Anything V2 Small)",
    purpose: "Set up Lens blur: this downloads the model that finds how far away each part of a \
        photo is. It runs on this computer, so your photos stay on it",
    version: "depth-anything-v2-small-4472b736",
    bytes: &[],
    published: Some(Published {
        url: "https://huggingface.co/onnx-community/depth-anything-v2-small/resolve/4472b7362082ad9968fee890ca0f1e5aca36b93d/onnx/model.onnx",
        bytes: 99_060_839,
    }),
    sha256: "afb6a5c28f3b6bf1618c6e43f02073ef9dfdc70e937502d51603e57b0a1df10c",
    format: "onnx",
    license: "Apache-2.0",
    provenance: "Depth Anything V2 Small, ONNX export as published in \
        onnx-community/depth-anything-v2-small@4472b736 (onnx/model.onnx)",
    download: "download-depth-anything-v2-small",
    files: &[],
    tradeoff: Some("Finds how far away each part of a photo is; about 99 MB"),
    use_restriction: None,
    min_memory_bytes: None,
    redirect_origins: HUGGING_FACE_REDIRECTS,
};
/// The processor on every system: about a second for the one run a photo needs. The Core ML copy a
/// session would open is fixed at one size, and the model's input takes the photo's shape.
const BACKEND: &str = "cpu";
pub(super) const RUNTIME: &str = "run-depth-anything-v2-small";

/// The side of the model's patches: each input side is a multiple of it.
const PATCH: u32 = 14;
/// The input's short side, where its long side allows.
const SHORT_SIDE: u32 = 518;
/// The mean and deviation of each channel the model was trained with.
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DEVIATION: [f32; 3] = [0.229, 0.224, 0.225];

pub(super) fn capabilities() -> Vec<CapabilityDescriptor> {
    vec![
        MODEL.capability(),
        CapabilityDescriptor {
            id: RUNTIME.into(),
            kind: CapabilityKind::LocalRuntime {
                resource: MODEL.resource.into(),
                model: ModelKind::Session,
                resident_bytes: 512 * 1024 * 1024,
                backends: vec![BACKEND.into()],
                precision: Precision::Fp32,
                with: Vec::new(),
            },
            purpose: "Find the depth of a photo for Lens blur".into(),
        },
    ]
}

/// The model's input size for a photo of `size`: its shape within half a patch a side.
fn input_size((width, height): (u32, u32)) -> (u32, u32) {
    let (short, long) = (width.min(height), width.max(height));
    let scale =
        (f64::from(SHORT_SIDE) / f64::from(short)).min(f64::from(MAX_SIDE) / f64::from(long));
    let side = |n: u32| {
        let patches = (f64::from(n) * scale / f64::from(PATCH)).round() as u32;
        patches.clamp(1, MAX_SIDE / PATCH) * PATCH
    };
    (side(width), side(height))
}

/// Find the depth of the context's photo and publish it: the artifact with its size.
pub(super) fn find_depth(context: &ModuleContext) -> Result<(ArtifactId, u32, u32), Error> {
    context.progress(Some(0.0), "reading the photo");
    let mut reader = context.stage_reader()?;
    let stage = reader.stage();
    let (raster, _) = reduce(
        (stage.width, stage.height),
        &mut |region| reader.read(region).map(|read| read.linear),
        &|| context.checkpoint(),
    )?;
    drop(reader);
    let (width, height) = input_size((raster.width, raster.height));
    let codes = resample(
        &raster.codes(),
        (raster.width, raster.height),
        (width, height),
    );
    let count = width as usize * height as usize;
    let mut planes = vec![0.0_f32; 3 * count];
    for (i, pixel) in codes.chunks_exact(3).enumerate() {
        for c in 0..3 {
            planes[c * count + i] = (pixel[c] / 255.0 - MEAN[c]) / DEVIATION[c];
        }
    }
    let input = Tensor::new(
        "pixel_values",
        vec![1, 3, u64::from(height), u64::from(width)],
        TensorData::F32(planes),
    )?;
    context.progress(Some(0.3), "finding depth");
    let outputs = context
        .session(RUNTIME)?
        .run(std::slice::from_ref(&input), context.cancel())?;
    let answer = outputs
        .iter()
        .find(|tensor| tensor.name() == "predicted_depth")
        .and_then(|tensor| match tensor.shape() {
            [1, h, w] | [1, 1, h, w]
                if (1..=u64::from(MAX_SIDE)).contains(w)
                    && (1..=u64::from(MAX_SIDE)).contains(h) =>
            {
                Some((*w as u32, *h as u32, tensor.f32()?))
            }
            _ => None,
        });
    let Some((width, height, values)) = answer else {
        return Err(Error::incompatible("the depth model answered no depth map"));
    };
    let artifact = context.publish_artifact(
        &depth::cells(values, width as usize)?,
        ArtifactMeta {
            kind: DEPTH_KIND.into(),
            width: Some(width),
            height: Some(height),
            colour: None,
        },
    )?;
    context.progress(Some(1.0), "found");
    Ok((artifact, width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_keeps_the_photo_shape_in_whole_patches() {
        assert_eq!(input_size((1024, 683)), (770, 518));
        assert_eq!(input_size((683, 1024)), (518, 770));
        assert_eq!(input_size((1024, 256)), (1036, 266));
        assert_eq!(input_size((4, 1024)), (14, 1036));
    }
}
