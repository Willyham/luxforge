//! One Generative tier job: read the picked objects' artifacts and the photograph once, then make
//! each candidate in turn from consecutive seeds, reserving it before it is made and publishing it
//! as soon as it is, with progress per step and cancellation at every step boundary.
use super::{
    fill::{self, Context, Coverage},
    models::RegionFinder,
    module::{FillRequest, GENERATIVE_TIER, MAX_SEED},
    picked::PickedObject,
};
use crate::{
    Error,
    artifacts::candidates::{CandidatePatch, CandidateShape, MAX_CANDIDATE_LABEL, PatchColour},
    capabilities::{context::ModuleContext, read::MAX_MODULE_READ_PIXELS},
    inference::{Conditioning, GenerateRequest, Generated, Generator},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    hash::{BuildHasher, RandomState},
    sync::{Arc, Mutex},
};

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

/// The most of the object a fill may bring back ([`Context::brought_back`]) before it is taken for
/// one that drew it back in. On the photographs it was set on, such fills brought back 0.25 and
/// more, and good ones 0.15 at most.
const REDRAWN: f32 = 0.2;

/// The fills one candidate may take: the first, and others from the next seeds while each drew the
/// object back in. The hardest photograph it was set on drew it back twice running.
const ATTEMPTS: u32 = 3;

/// What a finder answered for one square, kept so Regenerate on the same region neither runs nor
/// loads it again.
#[derive(Debug)]
pub(crate) struct Found {
    key: [u8; 32],
    generated: Arc<Generated>,
}

/// The module's finder's last answers, newest last: one region's two at most.
pub(crate) type LastFound = Mutex<Vec<Found>>;

/// A model's finder while one request uses it: loaded at the first square it has no answer for,
/// after the generator is released, and released when dropped, so the two never share the memory.
struct Finder<'a> {
    finder: RegionFinder,
    generator: &'static str,
    context: &'a ModuleContext,
    last: &'a LastFound,
    loaded: Option<Arc<dyn Generator>>,
}

impl Finder<'_> {
    /// Its answer over `square`: the one it gave before, or its one step run now.
    fn answer(&mut self, square: &Context) -> Result<Arc<Generated>, Error> {
        let mut hash = Sha256::new();
        hash.update(self.finder.file.version.as_bytes());
        for value in square.model_image.iter().chain(&square.model_mask) {
            hash.update(value.to_le_bytes());
        }
        let key: [u8; 32] = hash.finalize().into();
        let lock = || {
            self.last
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
        };
        if let Some(found) = lock().iter().find(|found| found.key == key) {
            return Ok(found.generated.clone());
        }
        self.context
            .progress(Some(0.0), "finding the object and its shadow");
        let model = match &self.loaded {
            Some(model) => model.clone(),
            None => {
                self.context.release(self.generator);
                let model = self.context.generator(self.finder.runtime)?;
                self.loaded.insert(model).clone()
            }
        };
        let n = square.plan.n as u32;
        let generated = Arc::new(model.generate(
            &GenerateRequest {
                width: n,
                height: n,
                image: &square.model_image,
                mask: &square.model_mask,
                conditioning: Conditioning::None,
                cleared: None,
                // One seed, so the same region always finds the same object.
                seed: 0,
                steps: 1,
                share_gpu: true,
            },
            &mut |_| (),
            self.context.cancel(),
        )?);
        self.context.checkpoint()?;
        let mut last = lock();
        if last.len() >= 2 {
            last.remove(0);
        }
        last.push(Found {
            key,
            generated: generated.clone(),
        });
        Ok(generated)
    }
}

impl Drop for Finder<'_> {
    fn drop(&mut self) {
        if self.loaded.take().is_some() {
            self.context.release(self.finder.runtime);
        }
    }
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
///
/// A removal by a model with a finder runs that first, over the scene around the region: what it
/// changed past the region (the object's shadow, its reflection) joins the region. Its picture of
/// all that cleared, made again close up where the first saw the photo reduced, is what the
/// generator starts from, never seeing the object. A fill that still strays from it as only a
/// redrawn object does is made again from the next seed, the closer of the two published.
pub(crate) fn run(
    request: &FillRequest,
    objects: &[PickedObject],
    context: &ModuleContext,
    last: &LastFound,
    hold: &dyn Fn(&ModuleContext),
) -> Result<Value, Error> {
    let model = request.model;
    let count = request.candidates;
    let first = request.seed.unwrap_or_else(drawn_seed);
    if let Some(encoder) = model.text_encoder
        && request.prompt.is_some()
        && model.prompt_runtime.is_none()
    {
        // The host granted the request only with the text encoder installed. A model with a
        // Replace runtime holds the encoder in that runtime's slot instead.
        context.resource_path(encoder.resource)?;
    }
    let prompt = request.prompt.is_some();
    // Remove and Replace each hold their own copy of the generator: the other's goes first.
    if model.prompt_runtime.is_some()
        && let Some(encoder) = model.text_encoder
    {
        context.release_resource(if prompt {
            model.generator.resource
        } else {
            encoder.resource
        });
    }

    context.progress(Some(0.0), "reading the photo");
    let mut reader = context.stage_reader()?;
    let stage = reader.stage();
    let coverage = region(request, objects, stage, context)?
        .ok_or_else(|| Error::validation("the selection covers no pixel of the photo"))?;
    let removed: Vec<Value> = objects
        .iter()
        .map(|object| json!({"artifact": object.artifact, "prompt": object.prompt}))
        .collect();
    let region_bounds = coverage.bounds();
    let mut prepare = |coverage: Coverage, share: f64, side: &dyn Fn(u32) -> u32| {
        let crop = fill::crop::plan_crop(coverage.bounds(), stage, share);
        Context::prepare(
            coverage,
            stage,
            share,
            side(crop.side) as usize,
            MAX_MODULE_READ_PIXELS,
            &mut |region| reader.read(region).map(|read| read.linear),
            &|| context.checkpoint(),
        )
    };
    let mut finder = model.finder.filter(|_| !prompt).map(|finder| Finder {
        finder,
        generator: model.runtime,
        context,
        last,
        loaded: None,
    });
    let found = match &mut finder {
        Some(finder) => {
            let RegionFinder { context_share, .. } = finder.finder;
            let wide = prepare(coverage.clone(), context_share, &|crop| {
                finder.finder.side_for(crop)
            })?;
            let answer = finder.answer(&wide)?;
            Some((wide, answer))
        }
        None => None,
    };
    // Everything the finder took away, as far as one candidate holds it: past that the region.
    let whole = match &found {
        Some((wide, answer)) => match &answer.changed {
            Some(changed) => wide
                .found(changed)?
                .filter(|whole| context.reserve_candidate(shape(whole.bounds())).is_ok()),
            None => None,
        },
        None => None,
    };
    let prepared = prepare(
        whole.unwrap_or_else(|| coverage.clone()),
        fill::crop::CONTEXT_SHARE,
        &|crop| model.side_for(crop),
    )?;
    drop(reader);
    let bounds = prepared.coverage.bounds();
    let cleared = match (&mut finder, &found) {
        (Some(finder), Some((wide, answer))) => {
            let close = prepared.plan.scale < wide.plan.scale
                && wide.plan.scale > 1.0
                && finder.finder.runs_at(prepared.plan.n as u32);
            Some(if close {
                prepared.cleared(&prepared, &finder.answer(&prepared)?.image)
            } else {
                prepared.cleared(wide, &answer.image)
            })
        }
        _ => None,
    };
    drop(finder);

    context.progress(Some(0.0), "loading the model");
    let generator = context.generator(model.runtime_for(prompt))?;
    let conditioning = match &request.prompt {
        Some(prompt) => Conditioning::Prompt(prompt),
        None => Conditioning::None,
    };
    let label = label(request.prompt.as_deref());
    let mut published = Vec::with_capacity(count as usize);
    let mut seeds = Vec::with_capacity(count as usize);
    let mut next = first;
    let n = prepared.plan.n as u32;
    for index in 0..count as usize {
        let number = index + 1;
        context.progress(
            Some(index as f64 / f64::from(count)),
            &format!("candidate {number} of {count}"),
        );
        // Admitted before anything of it is made.
        let reservation = context.reserve_candidate(shape(bounds))?;
        let mut best: Option<(f32, u64, Generated)> = None;
        for attempt in 0..ATTEMPTS {
            let seed = next;
            next = next.wrapping_add(1) & MAX_SEED;
            let again = if attempt == 0 { "" } else { ", trying again" };
            let generated = generator.generate(
                &GenerateRequest {
                    width: n,
                    height: n,
                    image: &prepared.model_image,
                    mask: &prepared.model_mask,
                    conditioning,
                    cleared: cleared.as_deref(),
                    seed,
                    steps: if cleared.is_some() {
                        model.refining_steps
                    } else {
                        model.steps
                    },
                    share_gpu: true,
                },
                &mut |step| {
                    context.progress(
                        Some((index as f64 + step.fraction()) / f64::from(count)),
                        &format!(
                            "candidate {number} of {count}{again}, step {} of {}",
                            step.step, step.steps
                        ),
                    );
                },
                context.cancel(),
            )?;
            context.checkpoint()?;
            let off = cleared.as_ref().map_or(0.0, |cleared| {
                prepared.brought_back(&generated.image, cleared)
            });
            if best.as_ref().is_none_or(|(least, ..)| off < *least) {
                best = Some((off, seed, generated));
            }
            if off <= REDRAWN {
                break;
            }
        }
        let (off, seed, generated) =
            best.ok_or_else(|| Error::internal("a candidate made no attempt"))?;
        seeds.push(seed);
        // A Replace composites over the region's own edge, without the seam correction.
        let finished = prepared.finish_with(&generated.image, seed, !prompt)?;
        let mut provenance = generated.provenance.fields();
        provenance.insert("tier".into(), json!(GENERATIVE_TIER));
        provenance.insert("encoding".into(), json!(fill::encode::ENCODING));
        provenance.insert("encoding_scale".into(), json!(prepared.encoding.scale));
        provenance.insert("model_side".into(), json!(prepared.plan.n));
        provenance.insert(
            "blend".into(),
            json!(if prompt { "none" } else { "seam-and-detail" }),
        );
        if let Some((_, answer)) = &found {
            provenance.insert(
                "object_brought_back".into(),
                json!((f64::from(off) * 100.0).round() / 100.0),
            );
            let finder = &answer.provenance.fields();
            for (field, key) in [("finder", "model"), ("finder_sha256", "model_sha256")] {
                if let Some(value) = finder.get(key) {
                    provenance.insert(field.into(), value.clone());
                }
            }
        }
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
        "next_seed": next,
        "rect": [region_bounds.x0, region_bounds.y0, region_bounds.width, region_bounds.height],
        "prompt": request.prompt.is_some(),
    }))
}
