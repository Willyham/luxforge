//! The single-step removal model behind [`Generator`]: OSOR on SDXL inpainting, whose UNet takes
//! the noised crop with the mask and the clean crop beside it once, at the one timestep it was
//! distilled to, and answers what is behind the object with its own mask of what it changed. That
//! mask reaches past the request's: a removal takes the object's shadow and reflection with it.
//!
//! It sees the object, so it is given the crop as it is; its one prompt is the shipped
//! conditioning, and a prompt or an embedding is refused.
#[cfg(luxforge_sdcpp)]
use crate::generator::one_at_a_time;
use crate::layout::RemoverFiles;
use luxforge_core::{
    Cancel, Error,
    inference::{
        Conditioning, GenerateRequest, Generated, Generator, ModelFile, ModelIdentity, Placement,
        RuntimeIdentity, StepProgress,
    },
};

/// The largest side a removal takes, the size the model was trained at.
pub const MAX_REMOVAL_SIDE: u32 = 1024;
/// The text whose encoding the shipped conditioning is, as the model was trained with it.
pub const REMOVAL_PROMPT: &str = "Remove the instance of object";
/// The one step it takes, as provenance names it.
const SAMPLER: &str = "one-step/t400";

/// One opened single-step removal model.
pub struct RemovalGenerator {
    model: ModelIdentity,
    runtime: RuntimeIdentity,
    placement: Placement,
    #[cfg(luxforge_sdcpp)]
    context: std::sync::Mutex<crate::native::Context>,
}

impl std::fmt::Debug for RemovalGenerator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemovalGenerator")
            .field("model", &self.model)
            .field("placement", &self.placement)
            .finish_non_exhaustive()
    }
}

impl RemovalGenerator {
    /// Open `model` on `placement`'s backend. The runtime maps the weights now and loads them at
    /// the first removal.
    pub fn open(
        model: &ModelFile,
        placement: Placement,
        runtime: RuntimeIdentity,
        cancel: &Cancel,
    ) -> Result<Self, Error> {
        let files = RemoverFiles::of(model)?;
        cancel.check()?;
        let identity = model.identity().clone();
        #[cfg(luxforge_sdcpp)]
        {
            use crate::native;
            native::validate_condition(&files.conditioning).map_err(Error::incompatible)?;
            let mut context = native::Context::open(&native::OpenOptions {
                diffusion_model: &files.unet,
                vae: &files.vae,
                llm: None,
                tokenizer: None,
                threads: 0,
                flash_attn: true,
                reload: false,
            })
            .map_err(|detail| {
                Error::incompatible(detail).with_data(serde_json::json!({"model": identity.id}))
            })?;
            context
                .supply_condition(REMOVAL_PROMPT, Some(&files.conditioning))
                .map_err(Error::incompatible)?;
            Ok(Self {
                model: identity,
                runtime,
                placement,
                context: std::sync::Mutex::new(context),
            })
        }
        #[cfg(not(luxforge_sdcpp))]
        {
            let _ = (identity, placement, runtime, files);
            Err(Error::not_ready(
                "this build of luxforge-diffusion compiles no runtime for this platform",
            ))
        }
    }
}

/// Refuse what the model cannot run, before anything is allocated: a request the port refuses, a
/// side past [`MAX_REMOVAL_SIDE`] (`resource-limit`, data `limit: generation-side`), a side that
/// is not a multiple of 64 (three halvings of the eighth-size latents), more than its one step,
/// and any conditioning but its own.
pub(crate) fn admit(request: &GenerateRequest<'_>, model: &str) -> Result<(), Error> {
    request.check()?;
    let (width, height) = (request.width, request.height);
    if width > MAX_REMOVAL_SIDE || height > MAX_REMOVAL_SIDE {
        return Err(Error::resource_limit(format!(
            "model {model} removes at most {MAX_REMOVAL_SIDE} px a side, not {width}x{height}"
        ))
        .with_data(serde_json::json!({"limit": "generation-side", "max_side": MAX_REMOVAL_SIDE})));
    }
    if !width.is_multiple_of(64) || !height.is_multiple_of(64) {
        return Err(Error::validation(format!(
            "model {model} removes at sizes that are multiples of 64, not {width}x{height}"
        )));
    }
    if request.steps != 1 {
        return Err(Error::validation(format!(
            "model {model} removes in one step, not {}",
            request.steps
        )));
    }
    if !matches!(request.conditioning, Conditioning::None) {
        return Err(Error::incompatible(format!(
            "model {model} only removes: it takes no prompt or embedding"
        )));
    }
    Ok(())
}

impl Generator for RemovalGenerator {
    fn model(&self) -> &ModelIdentity {
        &self.model
    }

    fn runtime(&self) -> &RuntimeIdentity {
        &self.runtime
    }

    fn placement(&self) -> &Placement {
        &self.placement
    }

    fn sampler(&self) -> &str {
        SAMPLER
    }

    fn generate(
        &self,
        request: &GenerateRequest<'_>,
        progress: &mut dyn FnMut(StepProgress),
        cancel: &Cancel,
    ) -> Result<Generated, Error> {
        admit(request, &self.model.id)?;
        cancel.check()?;
        #[cfg(luxforge_sdcpp)]
        {
            use crate::native;
            let rgb: Vec<u8> = request
                .image
                .iter()
                .map(|value| (value * 255.0).round().clamp(0.0, 255.0) as u8)
                .collect();
            let mask: Vec<u8> = request
                .mask
                .iter()
                .map(|coverage| if *coverage > 0.0 { 255 } else { 0 })
                .collect();
            let _one = one_at_a_time(request.share_gpu);
            cancel.check()?;
            let answer = self
                .context
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .remove_watched(
                    &native::Removal {
                        rgb: &rgb,
                        mask: &mask,
                        width: request.width,
                        height: request.height,
                        prompt: REMOVAL_PROMPT,
                        seed: request.seed as i64,
                    },
                    &|| cancel.check().is_err(),
                );
            // A cancelled removal answers cancelled, never a partial or late candidate.
            cancel.check()?;
            let removed = answer.map_err(Error::render)?;
            progress(StepProgress { step: 1, steps: 1 });
            let unit = |codes: Vec<u8>| codes.iter().map(|&v| f32::from(v) / 255.0).collect();
            let generated = Generated {
                width: request.width,
                height: request.height,
                image: unit(removed.rgb),
                changed: Some(unit(removed.alpha)),
                provenance: self.provenance(request),
            };
            generated.check(request)?;
            Ok(generated)
        }
        #[cfg(not(luxforge_sdcpp))]
        {
            let _ = progress;
            Err(Error::not_ready(
                "this build of luxforge-diffusion compiles no runtime",
            ))
        }
    }
}
