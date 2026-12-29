//! Optional offline distortion correction. A selection freezes profile terms and source eligibility;
//! every later evaluation reads only the layer payload. A new RAW import whose distortion is known
//! to be uncorrected selects its detected profile once, as an ordinary entry
//! ([`ToolModule::first_open`]).
pub(crate) mod answer;
pub(crate) mod index;
pub(crate) mod payload;
pub(crate) mod pinned;
pub(crate) mod products;
pub(crate) mod report;
pub(crate) mod resolve;

use super::{
    ActionDescriptor, ActionInput, ActionPlan, Control, EffectDescriptor, EffectStage,
    ExactGeometry, LayerEdit, LayerReport, LayerUpdate, ModuleDescriptor, NewLayer,
    ParameterDescriptor, Processing, QueryChoiceControl, ResetAction, StageContext, ToolModule,
    WarpStep,
};
use crate::{EFFECT_FORMAT, Error, Layer, SourceOptics};
use serde_json::{Map, Value, json};

pub const LENS_EFFECT: &str = "luxforge.lens.distortion";
/// The lens module's identity, by which the host skips its first-open action when the person
/// turned off lens correction for new RAW photos ([`crate::EditorService::set_auto_lens_profile`]).
pub(crate) const LENS_MODULE: &str = "luxforge.lens";
const SELECT: &str = "select-lens-profile";
const RESET: &str = "reset-lens-profile";
/// The section's reset: the profile, and the lens fields the global Detail layer holds, which the
/// section draws ([`super::detail::LENS_FIELDS`]).
const RESET_ALL: &str = "reset-lens-correction";
const QUERY: &str = "lens-profiles";
fn acknowledgement_parameter() -> ParameterDescriptor {
    ParameterDescriptor::boolean("assume-uncorrected")
        .default(false)
        .notes("acknowledge that this selection assumes no existing distortion correction")
}
fn focal_parameter() -> ParameterDescriptor {
    ParameterDescriptor::number("focal", 0.5, 2000.0)
        .unit("mm")
        .notes("a focal length supplied explicitly when EXIF has none")
}
fn payload(effect: &str, format: u32, value: &Value) -> Result<payload::Payload, Error> {
    if effect != LENS_EFFECT {
        return Err(Error::unavailable_effect(effect, &[]));
    }
    if format != EFFECT_FORMAT {
        return Err(Error::incompatible("Unsupported Lens correction format"));
    }
    payload::parse(value)
}
#[derive(Debug)]
pub(crate) struct LensModule {
    descriptor: ModuleDescriptor,
}
impl LensModule {
    pub(crate) fn new() -> Self {
        index::load_in_background();
        Self {
            descriptor: ModuleDescriptor {
                id: LENS_MODULE.into(),
                title: "Lens correction".into(),
                toolset: crate::Toolset::Adjustments,
                hint: Some("What the lens did to the photo, undone".into()),
                collapsed: true,
                effects: vec![EffectDescriptor {
                    order: 2,
                    single: true,
                    ..EffectDescriptor::new(LENS_EFFECT, EffectStage::Geometry)
                }],
                actions: vec![
                    ActionDescriptor {
                        preset: false,
                        parameters: vec![
                            ParameterDescriptor::string("profile", 32).required(true),
                            focal_parameter(),
                            acknowledgement_parameter(),
                        ],
                        ..ActionDescriptor::new(
                            SELECT,
                            "Select lens profile",
                            "resolves an offline profile against this photo and freezes its terms; a new RAW import whose distortion is known uncorrected selects its detected profile once, as a system entry",
                        )
                    },
                    ActionDescriptor {
                        preset: false,
                        ..ActionDescriptor::new(
                            RESET,
                            "Clear lens profile",
                            "clears the selected profile while keeping the lens layer identity",
                        )
                    },
                    ActionDescriptor {
                        preset: false,
                        ..ActionDescriptor::new(
                            RESET_ALL,
                            "Reset Lens correction",
                            "clears the selected profile, and the colour fringe, lens vignetting and defringe fields of the global Detail layer, as one entry; every other Detail field keeps its value",
                        )
                    },
                ],
                queries: vec![ActionDescriptor {
                    preset: false,
                    parameters: vec![
                        ParameterDescriptor::string("text", 64).default(""),
                        ParameterDescriptor::integer("page", 0, 99).default(0),
                        focal_parameter(),
                        acknowledgement_parameter(),
                    ],
                    ..ActionDescriptor::new(
                        QUERY,
                        "Lens profiles",
                        "the photo's applied and detected profiles in status, and the compatible offline profiles whose maker or model contains text (none for empty text), with eligibility and reasons, at most 50 per page",
                    )
                }],
                controls: vec![Control::QueryChoice(QueryChoiceControl {
                    label: "Profile".into(),
                    query: QUERY.into(),
                    text: "text".into(),
                    page: "page".into(),
                    action: SELECT.into(),
                    key: "profile".into(),
                    shared: vec!["focal".into()],
                })],
                reset: Some(ResetAction {
                    action: RESET_ALL.into(),
                    preset: Map::new(),
                }),
                ..ModuleDescriptor::default()
            },
        }
    }
    fn input(
        &self,
        context: &StageContext<'_>,
        parameters: &Map<String, Value>,
    ) -> Result<(SourceOptics, resolve::ResolveInput), Error> {
        let optics = context.optics()?;
        let index = context
            .own_layer(LENS_EFFECT)?
            .map_or_else(|| context.insertion_index_for(LENS_EFFECT), |(i, _)| i);
        let stage = context.stage_before(index)?;
        let input = resolve_input(
            &optics,
            stage,
            parameters.get("focal").and_then(Value::as_f64),
        );
        Ok((optics, input))
    }
}
/// What profile resolution reads of a photo: its optical identity at the stage the lens layer
/// reads, with a focal length supplied explicitly when there is one.
fn resolve_input(
    optics: &SourceOptics,
    stage: super::Stage,
    focal_override: Option<f64>,
) -> resolve::ResolveInput {
    let identity = &optics.identity;
    resolve::ResolveInput {
        make: identity.make.clone().unwrap_or_default(),
        model: identity.model.clone().unwrap_or_default(),
        lens_model: identity.lens_model.clone(),
        focal_mm: identity.focal_mm,
        focal_35mm: identity.focal_35mm,
        focal_override,
        stage,
    }
}
/// The profile first-open detection selects for a photo with `optics` whose lens layer reads
/// `stage`: its detected profile when the source is known not to correct distortion and the
/// profile applies as it stands, else none. What [`ToolModule::first_open`] selects, and what a
/// panorama merge bakes into its frames (`crate::merge::panorama::frames`).
pub(crate) fn first_open_profile(
    index: &index::LensIndex,
    optics: &SourceOptics,
    stage: super::Stage,
) -> Option<String> {
    if optics.ledger.distortion.status != luxforge_raw::OpticalStatus::KnownUnapplied {
        return None;
    }
    resolve::detect(index, &resolve_input(optics, stage, None))
        .detected
        .filter(|detected| detected.eligible)
        .map(|detected| detected.key)
}
/// Profile `key` resolved against a photo with `optics` at `stage` and frozen, as its selection
/// with no acknowledgement freezes it.
pub(crate) fn frozen_profile(
    index: &index::LensIndex,
    optics: &SourceOptics,
    stage: super::Stage,
    key: &str,
) -> Result<payload::Profile, Error> {
    let resolution = resolve::resolve(index, key, &resolve_input(optics, stage, None))?;
    payload::Profile::from_resolution(resolution, optics, false)
}
/// The distortion mapping a frozen `profile` compiles to at `stage`.
pub(crate) fn warp_step(
    profile: &payload::Profile,
    stage: super::Stage,
) -> Result<WarpStep, Error> {
    WarpStep::radial(
        match profile.model {
            index::DistortionModel::Poly3 => super::RadialModel::Poly3,
            index::DistortionModel::Poly5 => super::RadialModel::Poly5,
            index::DistortionModel::PtLens => super::RadialModel::PtLens,
        },
        profile.terms,
        profile.normalization.unit_scale,
        stage,
    )
}
impl ToolModule for LensModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }
    fn parse(
        &self,
        action_id: &str,
        parameters: &Map<String, Value>,
    ) -> Result<ActionInput, Error> {
        if self.descriptor.action(action_id).is_none() {
            return Err(Error::validation(format!("unknown action {action_id}")));
        }
        Ok(ActionInput {
            action_id: action_id.into(),
            parameters: parameters.clone(),
        })
    }
    fn plan(&self, input: &ActionInput, context: &StageContext<'_>) -> Result<ActionPlan, Error> {
        let existing = context.own_layer(LENS_EFFECT)?.map(|(_, layer)| layer);
        if input.action_id == RESET_ALL {
            let mut edits = Vec::new();
            if let Some(layer) = existing
                && payload(&layer.effect_id, layer.effect_format, &layer.payload)
                    .is_ok_and(|payload| payload.profile.is_some())
            {
                edits.push(LayerEdit::Update(LayerUpdate::new(
                    layer.id.clone(),
                    json!({"profile":null}),
                )));
            }
            if let Some((_, layer)) = context.own_layer(super::DETAIL_EFFECT)?
                && let Some(held) = layer.payload.as_object()
            {
                let mut kept = held.clone();
                kept.retain(|name, _| !super::detail::LENS_FIELDS.contains(&name.as_str()));
                if kept.len() < held.len() {
                    edits.push(LayerEdit::Update(LayerUpdate::new(
                        layer.id.clone(),
                        Value::Object(kept),
                    )));
                }
            }
            return Ok(if edits.is_empty() {
                ActionPlan::NoOp
            } else {
                ActionPlan::Edits(edits)
            });
        }
        let new = match input.action_id.as_str() {
            RESET => {
                if existing.is_none()
                    || existing.is_some_and(|l| {
                        payload(&l.effect_id, l.effect_format, &l.payload)
                            .is_ok_and(|p| p.profile.is_none())
                    })
                {
                    return Ok(ActionPlan::NoOp);
                }
                json!({"profile":null})
            }
            SELECT => {
                let index = index::shared()?;
                let (optics, request) = self.input(context, &input.parameters)?;
                let key = input
                    .parameters
                    .get("profile")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::validation("profile is required"))?;
                let resolution = resolve::resolve(&index, key, &request)?;
                let profile = payload::Profile::from_resolution(
                    resolution,
                    &optics,
                    input
                        .parameters
                        .get("assume-uncorrected")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                )?;
                serde_json::to_value(payload::Payload {
                    profile: Some(profile),
                })
                .map_err(|e| Error::internal(e.to_string()))?
            }
            action => return Err(Error::validation(format!("unknown action {action}"))),
        };
        if let Some(layer) = existing {
            if layer.payload == new {
                Ok(ActionPlan::NoOp)
            } else {
                Ok(ActionPlan::Update(LayerUpdate::new(layer.id.clone(), new)))
            }
        } else {
            Ok(ActionPlan::Commit(NewLayer::new(LENS_EFFECT, new)))
        }
    }
    fn validate_payload(&self, effect: &str, format: u32, value: &Value) -> Result<(), Error> {
        payload(effect, format, value).map(|_| ())
    }
    fn describe(&self, effect: &str, format: u32, value: &Value) -> Result<LayerReport, Error> {
        match payload(effect, format, value)?.profile {
            None => Ok(LayerReport {
                summary: "Off".into(),
                neutral: true,
                ..LayerReport::default()
            }),
            Some(profile) => {
                let mut values = Map::from_iter([
                    ("profile".into(), json!(profile.key)),
                    (
                        "assume-uncorrected".into(),
                        json!(profile.optics.acknowledged.is_some()),
                    ),
                ]);
                if profile.focal.source == payload::FocalSource::Override {
                    values.insert("focal".into(), json!(profile.focal.mm));
                }
                Ok(LayerReport {
                    summary: format!("{} at {} mm", profile.lens.model, profile.focal.mm),
                    values,
                    neutral: false,
                })
            }
        }
    }
    fn planned_label(
        &self,
        input: &ActionInput,
        _before: &[Layer],
        layers: &[Layer],
        fallback: &str,
    ) -> String {
        if input.action_id == RESET {
            return "Clear lens profile".into();
        }
        if input.action_id == RESET_ALL {
            return "Reset Lens correction".into();
        }
        layers
            .iter()
            .find(|layer| layer.effect_id == LENS_EFFECT)
            .and_then(|l| payload(&l.effect_id, l.effect_format, &l.payload).ok())
            .and_then(|p| p.profile)
            .map(|p| {
                if p.camera.fixed_mount {
                    format!("Lens profile {}", p.lens.model)
                } else {
                    format!("Lens profile {} at {} mm", p.lens.model, p.focal.mm)
                }
            })
            .unwrap_or_else(|| fallback.into())
    }
    fn query(
        &self,
        query_id: &str,
        parameters: &Map<String, Value>,
        context: &StageContext<'_>,
    ) -> Result<Value, Error> {
        if query_id != QUERY {
            return Err(Error::validation(format!("unknown query {query_id}")));
        }
        let index = index::shared()?;
        let (optics, input) = self.input(context, parameters)?;
        let applied = context
            .own_layer(LENS_EFFECT)?
            .and_then(|(_, l)| payload(&l.effect_id, l.effect_format, &l.payload).ok())
            .and_then(|p| p.profile);
        Ok(answer::answer(
            &index,
            &optics,
            &input,
            applied.as_ref(),
            &answer::Request {
                text: parameters.get("text").and_then(Value::as_str).unwrap_or(""),
                page: parameters.get("page").and_then(Value::as_u64).unwrap_or(0) as usize,
                assume: parameters
                    .get("assume-uncorrected")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
        ))
    }
    /// Select the detected profile of a new photo whose source is known not to correct
    /// distortion (a RAW mosaic or a DNG without a distortion warp), when it applies as it stands.
    /// A JPEG's in-camera correction is unknown, so it is offered instead, never applied.
    fn first_open(&self, context: &StageContext<'_>) -> Result<Option<ActionInput>, Error> {
        if context.own_layer(LENS_EFFECT)?.is_some() {
            return Ok(None);
        }
        let optics = context.optics()?;
        if optics.ledger.distortion.status != luxforge_raw::OpticalStatus::KnownUnapplied {
            return Ok(None);
        }
        let index = index::shared()?;
        let (optics, input) = self.input(context, &Map::new())?;
        Ok(
            first_open_profile(&index, &optics, input.stage).map(|key| ActionInput {
                action_id: SELECT.into(),
                parameters: Map::from_iter([("profile".into(), Value::String(key))]),
            }),
        )
    }
    fn await_first_open(&self) {
        index::wait_ready();
    }
    fn compile(
        &self,
        effect: &str,
        format: u32,
        value: &Value,
        at: crate::CompileStage,
    ) -> Result<Processing, Error> {
        let stage = at.stage;
        match payload(effect, format, value)?.profile {
            None => Ok(Processing::ExactGeometry(ExactGeometry::identity(
                stage.width,
                stage.height,
            ))),
            Some(profile) => Ok(Processing::Warp(warp_step(&profile, stage)?)),
        }
    }
}
#[cfg(test)]
mod tests;
