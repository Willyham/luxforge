//! AI noise reduction (`docs/design/ai-denoise.md`): a RAW photo developed from a copy of its
//! sensor data that a local model cleaned.
mod frame;
mod model;

pub(crate) use frame::decode_cleaned_frame;

use super::{
    ActionDescriptor, ActionInput, ActionPlan, CapabilityModule, CompileStage, Control,
    EffectDescriptor, EffectStage, ExactGeometry, LayerReport, LayerUpdate, ModuleDescriptor,
    NewLayer, ParameterDescriptor, Processing, ResetAction, StageContext, ToolModule,
};
use crate::{
    ArtifactId, Cleaned, EFFECT_FORMAT, Error, Layer, Recipe, SourceTag,
    artifacts::PreparedArtifact,
    capabilities::{
        context::ModuleContext,
        descriptor::{ReadBoundary, TaskApply, TaskDescriptor},
    },
};
use model::{BEST, FAST, Model};
use serde_json::{Map, Value, json};
use std::{path::Path, sync::Arc};

pub(crate) const DENOISE_MODULE: &str = "luxforge.denoise";
/// The module's one effect: a source-stage layer after the RAW development it is read with.
pub const DENOISE_EFFECT: &str = "luxforge.denoise.frame";
const SET: &str = "set-ai-denoise";
const RESET: &str = "reset-ai-denoise";
const FAST_NAME: &str = "fast";
const BEST_NAME: &str = "best";
const QUALITY: &str = "quality";
const AMOUNT: &str = "amount";
/// The amount of a frame first applied without one: a fifth of the noise stays, as grain.
const FIRST_AMOUNT: u8 = 80;

/// The two qualities, each with its model and the task that runs it.
const QUALITIES: [(&str, &str, &Model); 2] = [
    (FAST_NAME, "clean-noise-fast", &FAST),
    (BEST_NAME, "clean-noise-best", &BEST),
];

/// A stored layer. The neutral payload, `{}`, holds none.
#[derive(Clone, Debug, PartialEq)]
struct Stored {
    /// The cleaned frame of each quality that was made, in [`QUALITIES`]' order.
    frames: [Option<ArtifactId>; 2],
    /// Which of them the photo is developed from; that one is held.
    quality: usize,
    amount: u8,
}

fn quality_named(name: &str) -> Option<usize> {
    QUALITIES.iter().position(|(held, ..)| *held == name)
}

impl Stored {
    fn read(effect_id: &str, format: u32, payload: &Value) -> Result<Option<Self>, Error> {
        if effect_id != DENOISE_EFFECT {
            return Err(Error::unavailable_effect(effect_id, &[]));
        }
        if format != EFFECT_FORMAT {
            return Err(Error::incompatible(format!(
                "unsupported AI noise reduction format {format}"
            )));
        }
        let invalid = || {
            Error::validation(
                "an AI noise reduction's payload is {} or exactly its quality, its amount and \
                 the cleaned frames it holds, the quality's own among them",
            )
        };
        let fields = payload.as_object().ok_or_else(invalid)?;
        if fields.is_empty() {
            return Ok(None);
        }
        let mut frames = [None, None];
        for (frame, (name, ..)) in frames.iter_mut().zip(QUALITIES) {
            if let Some(held) = fields.get(name) {
                *frame = Some(ArtifactId::parse(held.as_str().ok_or_else(invalid)?)?);
            }
        }
        let quality = fields
            .get(QUALITY)
            .and_then(Value::as_str)
            .and_then(quality_named)
            .ok_or_else(invalid)?;
        let amount = fields
            .get(AMOUNT)
            .and_then(Value::as_u64)
            .filter(|amount| *amount <= 100)
            .ok_or_else(invalid)?;
        if frames[quality].is_none()
            || frames[0] == frames[1]
            || fields.len() != 2 + frames.iter().flatten().count()
        {
            return Err(invalid());
        }
        Ok(Some(Self {
            frames,
            quality,
            amount: amount as u8,
        }))
    }

    fn of(layer: &Layer) -> Result<Option<Self>, Error> {
        Self::read(&layer.effect_id, layer.effect_format, &layer.payload)
    }

    fn payload(&self) -> Value {
        let mut fields = Map::from_iter([
            (QUALITY.to_owned(), QUALITIES[self.quality].0.into()),
            (AMOUNT.to_owned(), self.amount.into()),
        ]);
        for (frame, (name, ..)) in self.frames.iter().zip(QUALITIES) {
            if let Some(frame) = frame {
                fields.insert(name.to_owned(), frame.as_str().into());
            }
        }
        Value::Object(fields)
    }

    fn values(stored: Option<&Self>) -> Map<String, Value> {
        let mut values = Map::from_iter([
            (QUALITY.to_owned(), FAST_NAME.into()),
            (AMOUNT.to_owned(), 0.into()),
            (FAST_NAME.to_owned(), "".into()),
            (BEST_NAME.to_owned(), "".into()),
        ]);
        if let Some(Value::Object(held)) = stored.map(Self::payload) {
            values.extend(held);
        }
        values
    }
}

/// The AI noise reduction layer of a recipe, which the RAW development reads.
pub(crate) fn cleaned_layer(recipe: &Recipe) -> Result<Option<&Layer>, Error> {
    let mut held = recipe
        .layers
        .iter()
        .filter(|layer| layer.effect_id == DENOISE_EFFECT);
    let layer = held.next();
    if held.next().is_some() {
        return Err(Error::incompatible(
            "a photo holds at most one AI noise reduction",
        ));
    }
    Ok(layer)
}

/// The cleaned frame a recipe asks to be developed from, and how much of it: `None` without one
/// and at an amount of nothing.
pub(crate) fn cleaned_of(recipe: &Recipe) -> Result<Option<Cleaned>, Error> {
    let Some(stored) = cleaned_layer(recipe)?
        .map(Stored::of)
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    let [fast, best] = stored.frames;
    let frame = if stored.quality == 0 { fast } else { best };
    Ok(frame.filter(|_| stored.amount > 0).map(|frame| Cleaned {
        frame,
        amount: stored.amount,
    }))
}

/// The AI noise reduction module.
#[derive(Debug)]
pub(crate) struct DenoiseModule {
    descriptor: ModuleDescriptor,
}

impl DenoiseModule {
    pub(crate) fn new() -> Self {
        let frame = |name: &str, task: &str| {
            ParameterDescriptor::artifact(name).notes(format!(
                "the cleaned frame task.{task} published of this photograph; sending it also \
                 selects its quality"
            ))
        };
        let set = ActionDescriptor {
            patch: true,
            preset: false,
            parameters: vec![
                frame(FAST_NAME, QUALITIES[0].1),
                frame(BEST_NAME, QUALITIES[1].1),
                ParameterDescriptor::enumeration(QUALITY, [FAST_NAME, BEST_NAME])
                    .default(FAST_NAME)
                    .notes("which cleaned frame the photo is developed from, of those it holds"),
                ParameterDescriptor::integer(AMOUNT, 0, 100)
                    .default(0)
                    .notes(
                        "how much of the noise the cleaned frame takes away; 0 develops the photo \
                         as it was. A frame applied without an amount is at 80",
                    ),
            ],
            ..ActionDescriptor::new(
                SET,
                "Set AI noise reduction",
                "develops a RAW photo from a copy of its sensor data a model cleaned, before white \
                 balance and every other edit. Needs a cleaned frame: run task.clean-noise-fast or \
                 task.clean-noise-best and send its artifact once. A field not sent keeps its \
                 stored value; a set that changes nothing is a reported no-op",
            )
        };
        let reset = ActionDescriptor {
            preset: false,
            ..ActionDescriptor::new(
                RESET,
                "Reset AI noise reduction",
                "develops the photo from its own sensor data again and lets go of its cleaned \
                 frames, keeping the layer's identity; a no-op without one",
            )
        };
        let task = |(name, id, model): (&str, &str, &Model), title: &str, notes: &str| {
            TaskDescriptor {
                id: id.into(),
                title: title.into(),
                notes: format!(
                    "Cleans the noise out of this RAW photograph's sensor data with {notes} that \
                     runs on this computer, and publishes the result as a cleaned-frame artifact: \
                     camera RGB before white balance over the whole sensor. Apply it with \
                     edit.{SET} as {name}. The photograph is not locked, and no edit made later \
                     needs it run again. Refused for a photograph that is not a RAW from a Bayer or \
                     X-Trans sensor. Result: {{artifact, width, height}}."
                ),
                asset: true,
                profile: false,
                uses: vec![model.runtime.into()],
                parameters: Vec::new(),
                apply: Some(TaskApply {
                    action: SET.into(),
                    parameter: name.into(),
                }),
                reads: Some(ReadBoundary::Sensor),
                flags: Vec::new(),
            }
        };
        let reset_action = ResetAction {
            action: RESET.into(),
            preset: Map::new(),
        };
        Self {
            descriptor: ModuleDescriptor {
                id: DENOISE_MODULE.into(),
                title: "AI noise reduction".into(),
                toolset: crate::Toolset::Adjustments,
                hint: Some("Clean high ISO noise and keep the detail".into()),
                effects: vec![EffectDescriptor {
                    order: 10,
                    single: true,
                    artifacts: true,
                    sources: vec![SourceTag::Raw],
                    ..EffectDescriptor::new(DENOISE_EFFECT, EffectStage::Source)
                }],
                actions: vec![set, reset],
                // The controls are Detail's: they follow its own noise reduction.
                controls: vec![
                    Control::group(
                        "AI noise reduction",
                        vec![
                            Control::task(QUALITIES[0].1, "Reduce noise")
                                .one_step()
                                .choice(
                                    QUALITY,
                                    FAST_NAME,
                                    "Fast",
                                    "Quick, and good for most photos.",
                                )
                                .into(),
                            Control::task(QUALITIES[1].1, "Reduce noise")
                                .one_step()
                                .choice(
                                    QUALITY,
                                    BEST_NAME,
                                    "Best quality",
                                    "Keeps more detail, most of all on Fujifilm photos, and takes \
                             several times longer.",
                                )
                                .into(),
                            Control::number(SET, AMOUNT, "Amount").into(),
                        ],
                    )
                    .section(Some(super::detail::DETAIL_MODULE.into()))
                    .reset(reset_action.clone())
                    .into(),
                ],
                reset: Some(reset_action),
                resources: vec![FAST.file.descriptor(), BEST.file.descriptor()],
                capabilities: model::capabilities(),
                tasks: vec![
                    task(
                        QUALITIES[0],
                        "Reduce noise, Fast",
                        "RawNIND, a quick model that suits most photos,",
                    ),
                    task(
                        QUALITIES[1],
                        "Reduce noise, Best quality",
                        "Okeinla, a larger model that takes several times longer and keeps more \
                         detail, most of all on Fujifilm's X-Trans,",
                    ),
                ],
                ..ModuleDescriptor::default()
            },
        }
    }
}

impl ToolModule for DenoiseModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }

    fn parse(
        &self,
        action_id: &str,
        parameters: &Map<String, Value>,
    ) -> Result<ActionInput, Error> {
        if ![SET, RESET].contains(&action_id) {
            return Err(Error::validation(format!("unknown action {action_id}")));
        }
        Ok(ActionInput {
            action_id: action_id.into(),
            parameters: parameters.clone(),
        })
    }

    fn plan(&self, input: &ActionInput, context: &StageContext<'_>) -> Result<ActionPlan, Error> {
        let layer = context.own_layer(DENOISE_EFFECT)?.map(|(_, layer)| layer);
        let current = layer.map(Stored::of).transpose()?.flatten();
        let next = if input.action_id == RESET {
            None
        } else {
            let text = |name: &str| input.parameters.get(name).and_then(Value::as_str);
            let mut frames = current
                .as_ref()
                .map_or([None, None], |current| current.frames.clone());
            let mut quality = current.as_ref().map(|current| current.quality);
            for (index, (name, ..)) in QUALITIES.into_iter().enumerate() {
                if let Some(sent) = text(name) {
                    frames[index] = Some(ArtifactId::parse(sent)?);
                    quality = Some(index);
                }
            }
            let quality = text(QUALITY)
                .and_then(quality_named)
                .or(quality)
                .unwrap_or(0);
            if frames[quality].is_none() {
                let (name, task, _) = QUALITIES[quality];
                return Err(Error::validation(format!(
                    "this photo has no {name} noise reduction yet; run task.{task} first"
                )));
            }
            if frames[0] == frames[1] {
                return Err(Error::validation(
                    "one cleaned frame cannot be both qualities",
                ));
            }
            let amount = input
                .parameters
                .get(AMOUNT)
                .and_then(Value::as_f64)
                .map(|amount| amount.round().clamp(0.0, 100.0) as u8)
                .or(current.as_ref().map(|current| current.amount))
                .unwrap_or(FIRST_AMOUNT);
            Some(Stored {
                frames,
                quality,
                amount,
            })
        };
        if next == current {
            return Ok(ActionPlan::NoOp);
        }
        let (payload, artifacts) = match next {
            Some(next) => (
                next.payload(),
                next.frames.into_iter().flatten().collect::<Vec<_>>(),
            ),
            None => (json!({}), Vec::new()),
        };
        Ok(match layer {
            Some(layer) => ActionPlan::Update(
                LayerUpdate::new(layer.id.clone(), payload).with_artifacts(artifacts),
            ),
            None => {
                ActionPlan::Commit(NewLayer::new(DENOISE_EFFECT, payload).with_artifacts(artifacts))
            }
        })
    }

    fn validate_payload(&self, effect_id: &str, format: u32, payload: &Value) -> Result<(), Error> {
        Stored::read(effect_id, format, payload).map(drop)
    }

    fn describe(
        &self,
        effect_id: &str,
        format: u32,
        payload: &Value,
    ) -> Result<LayerReport, Error> {
        let stored = Stored::read(effect_id, format, payload)?;
        Ok(LayerReport {
            summary: match &stored {
                None => "AI noise reduction (neutral)".into(),
                Some(stored) => format!(
                    "AI noise reduction {}, {}",
                    stored.amount, QUALITIES[stored.quality].0
                ),
            },
            neutral: stored.as_ref().is_none_or(|stored| stored.amount == 0),
            values: Stored::values(stored.as_ref()),
        })
    }

    fn label(&self, action: &ActionDescriptor, input: &ActionInput) -> String {
        let sent = |name: &str| input.parameters.get(name);
        let quality = |name: &str| {
            if name == BEST_NAME {
                "best quality"
            } else {
                "fast"
            }
        };
        if sent(BEST_NAME).is_some() {
            return "AI noise reduction, best quality".into();
        }
        if sent(FAST_NAME).is_some() {
            return "AI noise reduction, fast".into();
        }
        match (
            sent(AMOUNT).and_then(Value::as_f64),
            sent(QUALITY).and_then(Value::as_str),
        ) {
            (Some(amount), None) => format!("AI noise reduction {amount:.0}"),
            (None, Some(name)) => format!("AI noise reduction, {}", quality(name)),
            _ => action.title.clone(),
        }
    }

    /// The RAW development reads the cleaned frame before any layer is evaluated, so at compile
    /// the layer is the identity of its stage, as the RAW development's own is.
    fn compile(
        &self,
        effect_id: &str,
        format: u32,
        payload: &Value,
        at: CompileStage,
    ) -> Result<Processing, Error> {
        Stored::read(effect_id, format, payload)?;
        Ok(Processing::ExactGeometry(ExactGeometry::identity(
            at.stage.width,
            at.stage.height,
        )))
    }

    fn capabilities(&self) -> Option<&dyn CapabilityModule> {
        Some(self)
    }
}

impl CapabilityModule for DenoiseModule {
    fn compile_bound(
        &self,
        effect_id: &str,
        format: u32,
        payload: &Value,
        at: CompileStage,
        _: &[Arc<PreparedArtifact>],
        _: &crate::path::StrokeTable,
    ) -> Result<Processing, Error> {
        self.compile(effect_id, format, payload, at)
    }

    fn validate_resource(&self, resource_id: &str, path: &Path) -> Result<(), Error> {
        let (.., model) = QUALITIES
            .into_iter()
            .find(|(.., model)| model.file.resource == resource_id)
            .ok_or_else(|| Error::validation(format!("unknown resource {resource_id}")))?;
        super::ai::formats::check(path, model.file.format)
            .map_err(|reason| Error::incompatible(format!("the noise reduction model {reason}")))
    }

    fn run_task(
        &self,
        task_id: &str,
        _: &Map<String, Value>,
        context: &ModuleContext,
    ) -> Result<Value, Error> {
        let (.., model) = QUALITIES
            .into_iter()
            .find(|(_, id, _)| *id == task_id)
            .ok_or_else(|| Error::validation(format!("unknown task {task_id}")))?;
        let (artifact, width, height) = model::clean(context, model)?;
        Ok(json!({"artifact": artifact, "width": width, "height": height}))
    }
}

#[cfg(test)]
mod tests;
