//! One Generative tier job: read the picked objects' artifacts and the photograph once, then make
//! each candidate in turn from consecutive seeds, reserving it before it is made and publishing it
//! as soon as it is, with progress per step and cancellation at every step boundary.
use super::{
    fill::{self, Context, Coverage},
    module::{FillRequest, GENERATIVE_TIER, MAX_SEED},
    picked::PickedObject,
};
use crate::{
    Error,
    artifacts::candidates::{CandidatePatch, CandidateShape, MAX_CANDIDATE_LABEL, PatchColour},
    capabilities::{context::ModuleContext, read::MAX_MODULE_READ_PIXELS},
    inference::{Conditioning, GenerateRequest},
};
use serde_json::{Value, json};
use std::hash::{BuildHasher, RandomState};

/// The label a fill without a prompt carries.
pub(crate) const FILL_LABEL: &str = "Generative fill";

/// The label a candidate carries: `Generative fill`, or `Replace "<prompt>"` with the prompt cut
/// with an ellipsis to fit the label's 32 characters.
pub(crate) fn label(prompt: Option<&str>) -> String {
    let Some(prompt) = prompt else {
        return FILL_LABEL.into();
    };
    // `Replace "` and the closing quote take ten characters.
    let room = MAX_CANDIDATE_LABEL - 10;
    let quoted: String = if prompt.chars().count() <= room {
        prompt.into()
    } else {
        let mut cut: String = prompt.chars().take(room - 1).collect();
        cut.truncate(cut.trim_end().len());
        cut.push('…');
        cut
    };
    format!("Replace \"{quoted}\"")
}

/// A seed no earlier request is likely to have used, within the seeds a request may name.
fn drawn_seed() -> u64 {
    RandomState::new().hash_one(std::time::SystemTime::now()) & MAX_SEED
}

/// Whether one candidate shows the model its square mirrored. A single-step model answers nearly
/// the same picture from every seed, so consecutive candidates differ by what it is shown.
fn mirrored(steps: u32, seed: u64) -> bool {
    steps == 1 && seed % 2 == 1
}

/// Each row of a `channels`-interleaved picture `width` pixels wide, reversed.
fn mirror(values: &[f32], width: usize, channels: usize) -> Vec<f32> {
    values
        .chunks_exact(width * channels)
        .flat_map(|row| row.chunks_exact(channels).rev().flatten().copied())
        .collect()
}

/// The region of one request over `stage`: the strokes' coverage joined by maximum with each
/// picked object's removal region, whose artifact is read here, on the lane, one at a time and
/// released before the next. `None` when it covers no pixel.
fn region(
    request: &FillRequest,
    objects: &[PickedObject],
    stage: crate::modules::Stage,
    context: &ModuleContext,
) -> Result<Option<Coverage>, Error> {
    let mut rasters = Vec::with_capacity(objects.len());
    for object in objects {
        let artifact = context.artifact(&object.artifact)?;
        let (width, height) = crate::mask::check_alpha(
            &artifact.kind,
            artifact.width,
            artifact.height,
            artifact.bytes.len() as u64,
        )
        .map_err(|reason| {
            Error::validation(format!("object artifact {} {reason}", object.artifact))
        })?;
        rasters.push((artifact, width, height));
    }
    let rasters: Vec<(&[u8], u32, u32)> = rasters
        .iter()
        .map(|(artifact, width, height)| (&artifact.bytes[..], *width, *height))
        .collect();
    request
        .selection
        .region(stage, &rasters, &|| context.checkpoint())
}

/// What a candidate whose patch covers `bounds` is reserved at.
fn shape(bounds: crate::modules::Region) -> CandidateShape {
    let (preview_width, preview_height) = fill::preview_size(bounds.width, bounds.height);
    CandidateShape {
        width: bounds.width,
        height: bounds.height,
        preview_width,
        preview_height,
    }
}

/// Run one request: `{tier, model, candidates, seeds, next_seed, rect, prompt}` once every
/// candidate is published. `objects` are the selections its `object-artifacts` name, resolved
/// against the photograph as it is now. Its generations share the GPU, running their GPU work in
/// slices.
pub(crate) fn run(
    request: &FillRequest,
    objects: &[PickedObject],
    context: &ModuleContext,
    hold: &dyn Fn(&ModuleContext),
) -> Result<Value, Error> {
    let model = request.model;
    let count = request.candidates;
    // A drawn seed is even: a first Generate shows the model the scene as it is.
    let first = request.seed.unwrap_or_else(|| drawn_seed() & !1);
    // Consecutive seeds stay within the seeds a request may name.
    let seeds: Vec<u64> = (0..u64::from(count))
        .map(|i| first.wrapping_add(i) & MAX_SEED)
        .collect();
    if let Some(encoder) = model.text_encoder
        && request.prompt.is_some()
        && model.prompt_runtime.is_none()
    {
        // The host granted the request only with the text encoder installed. A model with a
        // Replace runtime holds the encoder in that runtime's slot instead.
        context.resource_path(encoder.resource)?;
    }
    let prompt = request.prompt.is_some();

    context.progress(Some(0.0), "reading the photo");
    let mut reader = context.stage_reader()?;
    let stage = reader.stage();
    let coverage = region(request, objects, stage, context)?
        .ok_or_else(|| Error::validation("the selection covers no pixel of the photo"))?;
    let removed: Vec<Value> = objects
        .iter()
        .map(|object| json!({"artifact": object.artifact, "prompt": object.prompt}))
        .collect();
    let crop = fill::crop::plan_crop(coverage.bounds(), stage, model.context_share);
    let side = model.side_for(crop.side);
    let prepared = Context::prepare(
        coverage,
        stage,
        model.context_share,
        side as usize,
        MAX_MODULE_READ_PIXELS,
        &mut |region| reader.read(region).map(|read| read.linear),
        &|| context.checkpoint(),
    )?;
    drop(reader);
    let bounds = prepared.coverage.bounds();

    context.progress(Some(0.0), "loading the model");
    let generator = context.generator(model.runtime_for(prompt))?;
    let conditioning = match &request.prompt {
        Some(prompt) => Conditioning::Prompt(prompt),
        None => Conditioning::None,
    };
    let label = label(request.prompt.as_deref());
    let mut published = Vec::with_capacity(count as usize);
    for (index, &seed) in seeds.iter().enumerate() {
        let number = index + 1;
        context.progress(
            Some(index as f64 / f64::from(count)),
            &format!("candidate {number} of {count}"),
        );
        // Admitted before anything of it is made.
        let mut reservation = context.reserve_candidate(shape(prepared.coverage.bounds()))?;
        // One pass of the model over `input`, the first or the second of `passes`.
        let run = |input: &Context, pass: u32, passes: u32| {
            let n = input.plan.n as u32;
            let turned = mirrored(model.steps, seed).then(|| {
                (
                    mirror(&input.model_image, n as usize, 3),
                    mirror(&input.model_mask, n as usize, 1),
                )
            });
            let (image, mask) = match &turned {
                Some((image, mask)) => (image, mask),
                None => (&input.model_image, &input.model_mask),
            };
            let generation = GenerateRequest {
                width: n,
                height: n,
                image,
                mask,
                conditioning,
                seed,
                steps: model.steps,
                share_gpu: true,
            };
            let mut generated = generator.generate(
                &generation,
                &mut |step| {
                    let done = (f64::from(pass) + step.fraction()) / f64::from(passes);
                    context.progress(
                        Some((index as f64 + done) / f64::from(count)),
                        &format!(
                            "candidate {number} of {count}, step {} of {}",
                            pass * step.steps + step.step,
                            passes * step.steps
                        ),
                    );
                },
                context.cancel(),
            )?;
            if turned.is_some() {
                generated.image = mirror(&generated.image, n as usize, 3);
                generated.changed = generated
                    .changed
                    .map(|changed| mirror(&changed, n as usize, 1));
            }
            context.checkpoint()?;
            Ok::<_, Error>(generated)
        };
        let passes = if model.detail_pass { 2 } else { 1 };
        let mut generated = run(&prepared, 0, passes)?;
        // What the model took away past the region, as far as one candidate holds it: past that the
        // patch keeps to the region.
        let widened = match &generated.changed {
            Some(changed) => {
                let mut reader = context.stage_reader()?;
                prepared.widened(
                    changed,
                    MAX_MODULE_READ_PIXELS,
                    &mut |region| reader.read(region).map(|read| read.linear),
                    &|| context.checkpoint(),
                )?
            }
            None => None,
        };
        let filled = match &widened {
            Some(widened) if widened.coverage.bounds() == bounds => widened,
            Some(widened) => {
                drop(reservation);
                match context.reserve_candidate(shape(widened.coverage.bounds())) {
                    Ok(larger) => {
                        reservation = larger;
                        widened
                    }
                    Err(_) => {
                        reservation = context.reserve_candidate(shape(bounds))?;
                        &prepared
                    }
                }
            }
            None => &prepared,
        };
        // The first pass saw enough of the scene to tell what belongs to the object, at a coarser
        // scale for it; a second over all of that, close up, fills it at the photo's detail.
        let close = if model.detail_pass {
            let mut reader = context.stage_reader()?;
            filled.close_up(
                stage,
                &|side| model.side_for(side),
                MAX_MODULE_READ_PIXELS,
                &mut |region| reader.read(region).map(|read| read.linear),
                &|| context.checkpoint(),
            )?
        } else {
            None
        };
        if let Some(close) = &close {
            generated = run(close, 1, passes)?;
        }
        let filled = close.as_ref().unwrap_or(filled);
        // A Replace composites over the region's own edge, without the seam correction.
        let finished = filled.finish_with(&generated.image, seed, !prompt)?;
        let mut provenance = generated.provenance.fields();
        provenance.insert("tier".into(), json!(GENERATIVE_TIER));
        provenance.insert("encoding".into(), json!(fill::encode::ENCODING));
        if mirrored(model.steps, seed) {
            provenance.insert("mirrored".into(), json!(true));
        }
        provenance.insert("encoding_scale".into(), json!(filled.encoding.scale));
        provenance.insert("model_side".into(), json!(filled.plan.n));
        provenance.insert(
            "blend".into(),
            json!(if prompt { "none" } else { "seam-and-detail" }),
        );
        if !removed.is_empty() {
            provenance.insert("objects".into(), json!(removed));
        }
        let number = reservation.publish(CandidatePatch {
            rect: finished.rect,
            colour: PatchColour::LinearSrgb(&finished.linear),
            coverage: &finished.coverage,
            preview: &finished.preview,
            preview_width: finished.preview_width,
            preview_height: finished.preview_height,
            label: &label,
            provenance,
        })?;
        published.push(number);
        hold(context);
    }
    context.progress(Some(1.0), "published");
    Ok(json!({
        "tier": GENERATIVE_TIER,
        "model": model.id,
        "candidates": published,
        "seeds": seeds,
        "next_seed": first.wrapping_add(u64::from(count)) & MAX_SEED,
        "rect": [bounds.x0, bounds.y0, bounds.width, bounds.height],
        "prompt": request.prompt.is_some(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_single_step_model_mirrors_and_only_on_odd_seeds() {
        assert_eq!([4, 5].map(|seed| mirrored(1, seed)), [false, true]);
        assert_eq!([4, 5].map(|seed| mirrored(4, seed)), [false, false]);
    }

    #[test]
    fn mirroring_reverses_each_row_and_keeps_each_pixels_channels() {
        let picture = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        let turned = mirror(&picture, 2, 2);
        assert_eq!(turned, [3.0, 4.0, 1.0, 2.0, 7.0, 8.0, 5.0, 6.0]);
        assert_eq!(mirror(&turned, 2, 2), picture);
    }
}
