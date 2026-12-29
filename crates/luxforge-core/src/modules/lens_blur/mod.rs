//! Lens blur (`docs/design/lens-blur.md`): what is away from the focus blurred by its distance,
//! from a depth map a local model finds.
mod depth;
mod gpu;
mod model;
mod unit;

/// The unit's GPU program, which [`super::GPU_PROGRAMS`] lists.
pub(crate) use gpu::PROGRAM as LENS_BLUR_PROGRAM;
#[cfg(test)]
pub(crate) use gpu::functions as gpu_functions;

use super::{
    ActionDescriptor, ActionInput, ActionPlan, CanvasInteraction, CapabilityModule, CompileStage,
    Control, EffectDescriptor, EffectStage, LayerReport, LayerUpdate, ModuleDescriptor, NewLayer,
    ParameterDescriptor, Processing, ResetAction, SpatialOperation, StageContext, ToolModule,
};
use crate::{
    ArtifactId, EFFECT_FORMAT, Error,
    artifacts::PreparedArtifact,
    capabilities::{
        context::ModuleContext,
        descriptor::{ReadBoundary, TaskApply, TaskDescriptor},
    },
};
use depth::DepthMap;
use serde_json::{Map, Value, json};
use std::{path::Path, sync::Arc};

pub(crate) const LENS_BLUR_MODULE: &str = "luxforge.lensblur";
/// The module's one effect: a restoration layer after Detail.
pub const LENS_BLUR_EFFECT: &str = "luxforge.lensblur.depth";
const SET: &str = "set-lens-blur";
const RESET: &str = "reset-lens-blur";
const TASK: &str = "find-depth";
/// The read-only query a pick on the photo runs.
const FOCUS_AT: &str = "lens-blur-focus";
const DEPTH: &str = "depth";
const AMOUNT: &str = "amount";
const FOCUS: &str = "focus";
const RANGE: &str = "range";
/// The numbers of a layer, with what each is when its depth is first applied. The depth map holds
/// the subject at one half, which is Focus 50.
const FIELDS: [(&str, f64); 3] = [(AMOUNT, 50.0), (FOCUS, 50.0), (RANGE, 10.0)];

/// A stored layer. The neutral payload, `{}`, holds none.
#[derive(Clone, Debug, PartialEq)]
struct Stored {
    depth: ArtifactId,
    /// In [`FIELDS`]' order.
    values: [f64; 3],
}

impl Stored {
    fn read(effect_id: &str, format: u32, payload: &Value) -> Result<Option<Self>, Error> {
        if effect_id != LENS_BLUR_EFFECT {
            return Err(Error::unavailable_effect(effect_id, &[]));
        }
        if format != EFFECT_FORMAT {
            return Err(Error::incompatible(format!(
                "unsupported lens blur format {format}"
            )));
        }
        let invalid = || {
            Error::validation(
                "a lens blur's payload is {} or exactly its depth, amount, focus and range",
            )
        };
        let fields = payload.as_object().ok_or_else(invalid)?;
        if fields.is_empty() {
            return Ok(None);
        }
        let depth = fields.get(DEPTH).and_then(Value::as_str);
        let (Some(depth), 4) = (depth, fields.len()) else {
            return Err(invalid());
        };
        let mut values = [0.0; 3];
        for (value, (name, _)) in values.iter_mut().zip(FIELDS) {
            *value = fields
                .get(name)
                .and_then(Value::as_f64)
                .filter(|value| (0.0..=100.0).contains(value))
                .ok_or_else(invalid)?;
        }
        Ok(Some(Self {
            depth: ArtifactId::parse(depth)?,
            values,
        }))
    }

    fn payload(&self) -> Value {
        let mut fields = Map::from_iter([(DEPTH.to_owned(), self.depth.as_str().into())]);
        fields.extend(
            FIELDS
                .iter()
                .zip(self.values)
                .map(|((name, _), value)| ((*name).to_owned(), value.into())),
        );
        Value::Object(fields)
    }

    fn values(stored: Option<&Self>) -> Map<String, Value> {
        let values = match stored {
            Some(stored) => stored.payload(),
            None => json!({DEPTH: "", AMOUNT: 0.0, FOCUS: 50.0, RANGE: 10.0}),
        };
        values.as_object().cloned().unwrap_or_default()
    }
}

/// The lens blur module.
#[derive(Debug)]
pub(crate) struct LensBlurModule {
    descriptor: ModuleDescriptor,
}

impl LensBlurModule {
    pub(crate) fn new() -> Self {
        let number = |name: &str, default: f64, notes: &str| {
            ParameterDescriptor::number(name, 0.0, 100.0)
                .default(default)
                .step(1.0)
                .precision(0)
                .notes(notes)
        };
        let set = ActionDescriptor {
            patch: true,
            preset: false,
            parameters: vec![
                ParameterDescriptor::artifact(DEPTH)
                    .notes("the depth map task.find-depth published of this photograph"),
                number(
                    AMOUNT,
                    0.0,
                    "how much blur what is farthest from the focus takes: at 100 a disc of 1.5% \
                     of the photo's diagonal in radius. A depth applied without an amount is at 50",
                ),
                number(
                    FOCUS,
                    50.0,
                    "the nearness that is sharp, from 0 the farthest to 100 the nearest; 50 is the \
                     subject found in the middle of the frame",
                ),
                number(
                    RANGE,
                    10.0,
                    "how much of the depth around the focus stays sharp",
                ),
            ],
            ..ActionDescriptor::new(
                SET,
                "Set lens blur",
                "blurs what is away from the focus by its distance, in the photo's one lens blur \
                 layer. Needs a depth map: run task.find-depth and send its artifact as depth once. \
                 A field not sent keeps its stored value; a set that changes nothing is a reported \
                 no-op",
            )
        };
        let reset = ActionDescriptor {
            preset: false,
            ..ActionDescriptor::new(
                RESET,
                "Reset lens blur",
                "takes the lens blur and its depth map off, keeping its layer's identity; a no-op \
                 without one",
            )
        };
        let focus_at = ActionDescriptor {
            parameters: ["x", "y"]
                .map(|name| {
                    ParameterDescriptor::pixel_coordinate(name).notes(format!(
                        "the {name} coordinate, in pixels of the stage the lens blur receives. Map \
                         a rendered pixel to it with render.locate"
                    ))
                })
                .into(),
            ..ActionDescriptor::new(
                FOCUS_AT,
                "Focus at a point",
                "reads how near the photo's depth map says a content pixel is and returns it as \
                 focus, for set-lens-blur. Refused without a lens blur and outside the photo; \
                 nothing is committed",
            )
        };
        let slider = |field: &str, label: &str| {
            Control::number(SET, field, label)
                .enabled_when(DEPTH, [""; 0])
                .into()
        };
        Self {
            descriptor: ModuleDescriptor {
                id: LENS_BLUR_MODULE.into(),
                title: "Lens blur".into(),
                toolset: crate::Toolset::Adjustments,
                hint: Some("Blur what is in front of and behind the subject".into()),
                effects: vec![EffectDescriptor {
                    order: 10,
                    single: true,
                    artifacts: true,
                    ..EffectDescriptor::new(LENS_BLUR_EFFECT, EffectStage::Restoration)
                }],
                actions: vec![set, reset],
                queries: vec![focus_at],
                controls: vec![
                    Control::task(TASK, "Add lens blur").one_step().into(),
                    slider(AMOUNT, "Amount"),
                    slider(FOCUS, "Focus"),
                    slider(RANGE, "Focus range"),
                    Control::picker("Pick focus").into(),
                ],
                canvas: Some(CanvasInteraction::SampleApply {
                    query: FOCUS_AT.into(),
                    x: "x".into(),
                    y: "y".into(),
                    action: SET.into(),
                    title: "Pick focus".into(),
                    shortcut: None,
                    icon: None,
                    drag: false,
                }),
                reset: Some(ResetAction {
                    action: RESET.into(),
                    preset: Map::new(),
                }),
                collapsed: true,
                resources: vec![model::MODEL.descriptor()],
                capabilities: model::capabilities(),
                tasks: vec![TaskDescriptor {
                    id: TASK.into(),
                    title: "Find depth".into(),
                    notes: "Finds how far away each part of this photograph is with a depth model \
                        that runs on this computer, over the repair stage's output reduced to at \
                        most 1024 px on its long side, and publishes it as a depth-map artifact: \
                        16-bit nearness, row-major, the subject in the middle of the frame at one \
                        half. Apply it with edit.set-lens-blur as depth. The photograph is not \
                        locked. Result: {artifact, width, height}."
                        .into(),
                    asset: true,
                    profile: false,
                    uses: vec![model::RUNTIME.into()],
                    parameters: Vec::new(),
                    apply: Some(TaskApply {
                        action: SET.into(),
                        parameter: DEPTH.into(),
                    }),
                    reads: Some(ReadBoundary::RepairOutput),
                    flags: Vec::new(),
                }],
                ..ModuleDescriptor::default()
            },
        }
    }
}

impl ToolModule for LensBlurModule {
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
        let layer = context.own_layer(LENS_BLUR_EFFECT)?.map(|(_, layer)| layer);
        let current = layer
            .map(|layer| Stored::read(&layer.effect_id, layer.effect_format, &layer.payload))
            .transpose()?
            .flatten();
        let next = if input.action_id == RESET {
            None
        } else {
            let sent = input.parameters.get(DEPTH).and_then(Value::as_str);
            let depth = match (sent, &current) {
                (Some(sent), _) => ArtifactId::parse(sent)?,
                (None, Some(current)) => current.depth.clone(),
                (None, None) => {
                    return Err(Error::validation(
                        "there is no depth to blur by; run Find depth first",
                    ));
                }
            };
            let values = std::array::from_fn(|i| {
                let (name, first) = FIELDS[i];
                let sent = input.parameters.get(name).and_then(Value::as_f64);
                sent.unwrap_or(current.as_ref().map_or(first, |current| current.values[i]))
            });
            Some(Stored { depth, values })
        };
        if next == current {
            return Ok(ActionPlan::NoOp);
        }
        let (payload, artifacts) = match next {
            Some(next) => (next.payload(), vec![next.depth]),
            None => (json!({}), Vec::new()),
        };
        Ok(match layer {
            Some(layer) => ActionPlan::Update(
                LayerUpdate::new(layer.id.clone(), payload).with_artifacts(artifacts),
            ),
            None => ActionPlan::Commit(
                NewLayer::new(LENS_BLUR_EFFECT, payload).with_artifacts(artifacts),
            ),
        })
    }

    /// The focus that makes a picked point sharp: the depth map's nearness there.
    fn query(
        &self,
        query_id: &str,
        parameters: &Map<String, Value>,
        context: &StageContext<'_>,
    ) -> Result<Value, Error> {
        if query_id != FOCUS_AT {
            return Err(Error::validation(format!("unknown query {query_id}")));
        }
        let none = || Error::validation("there is no depth to focus by; add lens blur first");
        let (index, layer) = context.own_layer(LENS_BLUR_EFFECT)?.ok_or_else(none)?;
        let stored = Stored::read(&layer.effect_id, layer.effect_format, &layer.payload)?
            .ok_or_else(none)?;
        let stage = context.stage_before(index)?;
        let at = |name: &str, size: u32| {
            parameters
                .get(name)
                .and_then(Value::as_i64)
                .filter(|at| (0..i64::from(size)).contains(at))
                .map(|at| ((at as f64 + 0.5) / f64::from(size)) as f32)
                .ok_or_else(|| Error::validation("the picked point is outside the photo"))
        };
        let (u, v) = (at("x", stage.width)?, at("y", stage.height)?);
        let artifact = context.questions.artifact(&stored.depth).ok_or_else(|| {
            Error::validation(format!("depth map {} is not ready to read", stored.depth))
        })?;
        let near = f64::from(DepthMap::of(&artifact)?.at(u, v));
        Ok(json!({FOCUS: (near * 100.0).round()}))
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
                None => "Lens blur (neutral)".into(),
                Some(Stored { values, .. }) => format!(
                    "Lens blur {:.0}, focus {:.0}, range {:.0}",
                    values[0], values[1], values[2]
                ),
            },
            neutral: stored.as_ref().is_none_or(|stored| stored.values[0] == 0.0),
            values: Stored::values(stored.as_ref()),
        })
    }

    fn label(&self, action: &ActionDescriptor, input: &ActionInput) -> String {
        let sent = |name: &str| input.parameters.get(name);
        let mut named = FIELDS
            .iter()
            .zip(["amount", "focus", "range"])
            .filter_map(|((name, _), label)| Some((label, sent(name)?.as_f64()?)));
        match (sent(DEPTH), named.next(), named.next()) {
            (Some(_), ..) => "Lens blur".into(),
            (None, Some((label, value)), None) => format!("Lens blur {label} {value:.0}"),
            _ => action.title.clone(),
        }
    }

    /// No depth is no unit. A stored one needs its map, which only
    /// [`CapabilityModule::compile_bound`] receives.
    fn compile(
        &self,
        effect_id: &str,
        format: u32,
        payload: &Value,
        _: CompileStage,
    ) -> Result<Processing, Error> {
        match Stored::read(effect_id, format, payload)? {
            None => Ok(Processing::Spatial(SpatialOperation::neutral())),
            Some(stored) => Err(Error::validation(format!(
                "a lens blur is applied with the bytes of artifact {}",
                stored.depth
            ))),
        }
    }

    fn capabilities(&self) -> Option<&dyn CapabilityModule> {
        Some(self)
    }
}

impl CapabilityModule for LensBlurModule {
    fn compile_bound(
        &self,
        effect_id: &str,
        format: u32,
        payload: &Value,
        at: CompileStage,
        artifacts: &[Arc<PreparedArtifact>],
        _: &crate::path::StrokeTable,
    ) -> Result<Processing, Error> {
        let stored = Stored::read(effect_id, format, payload)?;
        let (Some(stored), [artifact]) = (stored, artifacts) else {
            return Err(Error::validation(
                "a lens blur binds exactly the depth map it names",
            ));
        };
        if artifact.id != stored.depth {
            return Err(Error::validation(format!(
                "a lens blur names {} but binds {}",
                stored.depth, artifact.id
            )));
        }
        let map = DepthMap::of(artifact)?;
        let unit = unit::LensBlur::new(
            stored.depth.as_str(),
            map,
            stored.values,
            at.stage,
            at.gpu_shape,
        );
        Ok(Processing::Spatial(match unit {
            Some(unit) => SpatialOperation::new(vec![Arc::new(unit)])?,
            None => SpatialOperation::neutral(),
        }))
    }

    fn validate_resource(&self, resource_id: &str, path: &Path) -> Result<(), Error> {
        if resource_id != model::MODEL.resource {
            return Err(Error::validation(format!("unknown resource {resource_id}")));
        }
        super::ai::formats::check(path, model::MODEL.format)
            .map_err(|reason| Error::incompatible(format!("the depth model {reason}")))
    }

    fn run_task(
        &self,
        task_id: &str,
        _: &Map<String, Value>,
        context: &ModuleContext,
    ) -> Result<Value, Error> {
        if task_id != TASK {
            return Err(Error::validation(format!("unknown task {task_id}")));
        }
        let (artifact, width, height) = model::find_depth(context)?;
        Ok(json!({"artifact": artifact, "width": width, "height": height}))
    }
}

#[cfg(test)]
mod tests;
