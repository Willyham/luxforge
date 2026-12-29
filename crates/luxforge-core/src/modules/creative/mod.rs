//! Creative profiles (`docs/design/creative-profiles.md`): a colour table read from a `.cube` file,
//! applied after every other colour adjustment, at an amount.
//!
//! The table is a derived artifact of the catalog, which `preset.import-lut` publishes together
//! with the preset that applies it. The module owns one colour layer that names the artifact, what
//! the person calls the profile and the amount.
pub(crate) mod cube;
mod unit;

/// The unit's GPU program, which [`super::GPU_PROGRAMS`] lists.
pub(crate) use unit::PROGRAM as CREATIVE_PROGRAM;

use super::{
    ActionDescriptor, ActionInput, ActionPlan, CapabilityModule, ColorOperation, CompileStage,
    Control, EffectDescriptor, EffectStage, LayerReport, LayerUpdate, ModuleDescriptor, NewLayer,
    ParameterDescriptor, Processing, ResetAction, StageContext, ToolModule,
};
use crate::{ArtifactId, EFFECT_FORMAT, Error, artifacts::PreparedArtifact};
use cube::Cube;
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub(crate) const CREATIVE_MODULE: &str = "luxforge.creative";
/// The module's one effect: the last colour layer.
pub const CREATIVE_EFFECT: &str = "luxforge.creative.profile";
pub(crate) const SET: &str = "set-creative-profile";
const RESET: &str = "reset-creative-profile";
const PROFILE: &str = "profile";
const NAME: &str = "name";
const AMOUNT: &str = "amount";
const FULL_AMOUNT: f64 = 100.0;
const MAX_AMOUNT: f64 = 200.0;
/// A profile applied without a name.
const UNNAMED: &str = "Profile";

/// What `preset.import-lut` stores in the preset of a published table.
pub(crate) fn settings(profile: &ArtifactId, name: &str) -> Map<String, Value> {
    let fields = json!({PROFILE: profile.as_str(), NAME: name, AMOUNT: FULL_AMOUNT});
    Map::from_iter([(SET.to_owned(), fields)])
}

/// Whether a preset's settings apply a table, which only the catalog that imported it holds.
pub(crate) fn holds_profile(settings: &Map<String, Value>) -> bool {
    settings
        .get(SET)
        .and_then(|fields| fields.get(PROFILE)?.as_str())
        .is_some_and(|profile| !profile.is_empty())
}

/// A stored profile. The neutral payload, `{}`, holds none.
#[derive(Clone, Debug, PartialEq)]
struct Stored {
    profile: ArtifactId,
    name: String,
    amount: f64,
}

impl Stored {
    fn read(effect_id: &str, format: u32, payload: &Value) -> Result<Option<Self>, Error> {
        if effect_id != CREATIVE_EFFECT {
            return Err(Error::unavailable_effect(effect_id, &[]));
        }
        if format != EFFECT_FORMAT {
            return Err(Error::incompatible(format!(
                "unsupported creative profile format {format}"
            )));
        }
        let invalid = || {
            Error::validation(
                "a creative profile's payload is {} or exactly its profile, name and amount",
            )
        };
        let fields = payload.as_object().ok_or_else(invalid)?;
        if fields.is_empty() {
            return Ok(None);
        }
        let text = |name: &str| fields.get(name).and_then(Value::as_str);
        let amount = fields.get(AMOUNT).and_then(Value::as_f64);
        let (Some(profile), Some(name), Some(amount), 3) =
            (text(PROFILE), text(NAME), amount, fields.len())
        else {
            return Err(invalid());
        };
        if name.is_empty()
            || name.chars().count() > super::MAX_PRESET_NAME
            || name.chars().any(char::is_control)
            || !(0.0..=MAX_AMOUNT).contains(&amount)
        {
            return Err(invalid());
        }
        Ok(Some(Self {
            profile: ArtifactId::parse(profile)?,
            name: name.to_owned(),
            amount,
        }))
    }

    fn values(stored: Option<&Self>) -> Map<String, Value> {
        let values = match stored {
            Some(stored) => stored.payload(),
            None => json!({PROFILE: "", NAME: "", AMOUNT: 0.0}),
        };
        values.as_object().cloned().unwrap_or_default()
    }

    fn payload(&self) -> Value {
        json!({PROFILE: self.profile.as_str(), NAME: self.name, AMOUNT: self.amount})
    }
}

/// The creative profile module.
#[derive(Debug)]
pub(crate) struct CreativeModule {
    descriptor: ModuleDescriptor,
}

impl CreativeModule {
    pub(crate) fn new() -> Self {
        let set = ActionDescriptor {
            patch: true,
            parameters: vec![
                ParameterDescriptor::string(PROFILE, 80).default("").notes(
                    "the artifact of an imported table, as the preset that preset.import-lut \
                     stores names it; empty for none",
                ),
                ParameterDescriptor::string(NAME, super::MAX_PRESET_NAME)
                    .default("")
                    .notes("what the profile is called, shown in the section and in history"),
                ParameterDescriptor::number(AMOUNT, 0.0, MAX_AMOUNT)
                    .default(0.0)
                    .step(1.0)
                    .precision(0)
                    .notes(
                        "how much of the profile applies: 0 none, 100 the profile as it was made, \
                         past 100 extrapolated. A profile set without an amount is at 100, and an \
                         amount without a profile is refused",
                    ),
            ],
            ..ActionDescriptor::new(
                SET,
                "Set profile",
                "sets the photo's creative profile, a colour table applied after every other colour \
                 adjustment, in its one layer. A field not sent keeps its stored value; an empty \
                 profile takes the profile off; a set that changes nothing is a reported no-op",
            )
        };
        let reset = ActionDescriptor {
            preset: false,
            ..ActionDescriptor::new(
                RESET,
                "Reset profile",
                "takes the creative profile off, keeping its layer's identity; a no-op without one",
            )
        };
        Self {
            descriptor: ModuleDescriptor {
                id: CREATIVE_MODULE.into(),
                title: "Profile".into(),
                toolset: crate::Toolset::Adjustments,
                hint: Some("A creative look from a .cube file, imported in Presets".into()),
                effects: vec![EffectDescriptor {
                    order: 30,
                    single: true,
                    artifacts: true,
                    ..EffectDescriptor::new(CREATIVE_EFFECT, EffectStage::Color)
                }],
                actions: vec![set, reset],
                controls: vec![
                    Control::stored(SET, NAME, "Profile")
                        .carries([PROFILE])
                        .empty("None. Import a .cube file in Presets")
                        .into(),
                    Control::number(SET, AMOUNT, "Amount")
                        .enabled_when(NAME, [""; 0])
                        .into(),
                ],
                reset: Some(ResetAction {
                    action: RESET.into(),
                    preset: Map::new(),
                }),
                collapsed: true,
                ..ModuleDescriptor::default()
            },
        }
    }
}

impl ToolModule for CreativeModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }

    fn parse(
        &self,
        action_id: &str,
        parameters: &Map<String, Value>,
    ) -> Result<ActionInput, Error> {
        match action_id {
            SET => {
                let profile = parameters.get(PROFILE).and_then(Value::as_str);
                if let Some(profile) = profile.filter(|profile| !profile.is_empty()) {
                    ArtifactId::parse(profile)?;
                }
            }
            RESET => {}
            other => return Err(Error::validation(format!("unknown action {other}"))),
        }
        Ok(ActionInput {
            action_id: action_id.into(),
            parameters: parameters.clone(),
        })
    }

    fn plan(&self, input: &ActionInput, context: &StageContext<'_>) -> Result<ActionPlan, Error> {
        let layer = context.own_layer(CREATIVE_EFFECT)?.map(|(_, layer)| layer);
        let current = layer
            .map(|layer| Stored::read(&layer.effect_id, layer.effect_format, &layer.payload))
            .transpose()?
            .flatten();
        let text = |name: &str| input.parameters.get(name).and_then(Value::as_str);
        let sent_amount = input.parameters.get(AMOUNT).and_then(Value::as_f64);
        let next = match (input.action_id.as_str(), text(PROFILE)) {
            (RESET, _) | (SET, Some("")) => None,
            (SET, sent) => {
                let sent = sent.map(ArtifactId::parse).transpose()?;
                let kept = current
                    .as_ref()
                    .filter(|current| sent.as_ref().is_none_or(|id| *id == current.profile));
                let Some(profile) = sent.or_else(|| kept.map(|kept| kept.profile.clone())) else {
                    if sent_amount.unwrap_or(0.0) == 0.0 {
                        return Ok(ActionPlan::NoOp);
                    }
                    return Err(Error::validation(
                        "there is no profile to set an amount on; apply one from Presets first",
                    ));
                };
                let name = text(NAME)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .or(kept.map(|kept| kept.name.as_str()));
                Some(Stored {
                    profile,
                    name: name.unwrap_or(UNNAMED).to_owned(),
                    amount: sent_amount
                        .or(current.as_ref().map(|current| current.amount))
                        .unwrap_or(FULL_AMOUNT),
                })
            }
            (other, _) => return Err(Error::validation(format!("unknown action {other}"))),
        };
        if next == current {
            return Ok(ActionPlan::NoOp);
        }
        let (payload, artifacts) = match next {
            Some(next) => (next.payload(), vec![next.profile]),
            None => (json!({}), Vec::new()),
        };
        Ok(match layer {
            Some(layer) => ActionPlan::Update(
                LayerUpdate::new(layer.id.clone(), payload).with_artifacts(artifacts),
            ),
            None => ActionPlan::Commit(
                NewLayer::new(CREATIVE_EFFECT, payload).with_artifacts(artifacts),
            ),
        })
    }

    fn validate_payload(&self, effect_id: &str, format: u32, payload: &Value) -> Result<(), Error> {
        Stored::read(effect_id, format, payload).map(drop)
    }

    /// `Profile Kodak 2383`, with its amount when it is not 100, or `Profile (neutral)`.
    fn describe(
        &self,
        effect_id: &str,
        format: u32,
        payload: &Value,
    ) -> Result<LayerReport, Error> {
        let stored = Stored::read(effect_id, format, payload)?;
        Ok(LayerReport {
            summary: match &stored {
                None => "Profile (neutral)".into(),
                Some(stored) if stored.amount == FULL_AMOUNT => format!("Profile {}", stored.name),
                Some(stored) => format!("Profile {}, amount {:.0}", stored.name, stored.amount),
            },
            neutral: stored.as_ref().is_none_or(|stored| stored.amount == 0.0),
            values: Stored::values(stored.as_ref()),
        })
    }

    fn label(&self, action: &ActionDescriptor, input: &ActionInput) -> String {
        let text = |name: &str| input.parameters.get(name).and_then(Value::as_str);
        let amount = input.parameters.get(AMOUNT).and_then(Value::as_f64);
        match (input.action_id.as_str(), text(PROFILE), text(NAME), amount) {
            (SET, Some(""), ..) => "Profile off".into(),
            (SET, _, Some(name), _) if !name.is_empty() => format!("Profile {name}"),
            (SET, None, _, Some(amount)) => format!("Profile amount {amount:.0}"),
            _ => action.title.clone(),
        }
    }

    /// No profile, and in a CPU compile amount 0, is no unit. A profile needs its table, which only
    /// [`CapabilityModule::compile_bound`] receives.
    fn compile(
        &self,
        effect_id: &str,
        format: u32,
        payload: &Value,
        _: CompileStage,
    ) -> Result<Processing, Error> {
        match Stored::read(effect_id, format, payload)? {
            None => Ok(Processing::Color(ColorOperation::neutral())),
            Some(stored) => Err(Error::validation(format!(
                "a creative profile is applied with the bytes of artifact {}",
                stored.profile
            ))),
        }
    }

    fn capabilities(&self) -> Option<&dyn CapabilityModule> {
        Some(self)
    }
}

/// One unit that looks every colour up in `cube`, which `id` stands for: a soft proof's
/// ([`crate::proof`]), whose table is no artifact.
pub(crate) fn table_operation(id: &str, cube: &Arc<Cube>) -> ColorOperation {
    ColorOperation::new(vec![Arc::new(unit::Profile::new(
        id,
        cube.clone(),
        FULL_AMOUNT,
    ))])
}

impl CapabilityModule for CreativeModule {
    /// One unit looking the colour up in the table of the artifact the payload names.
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
                "a creative profile binds exactly the artifact it names",
            ));
        };
        if artifact.id != stored.profile {
            return Err(Error::validation(format!(
                "a creative profile names {} but binds {}",
                stored.profile, artifact.id
            )));
        }
        let cube = Cube::of(artifact)?;
        if stored.amount == 0.0 && !at.gpu_shape {
            return Ok(Processing::Color(ColorOperation::neutral()));
        }
        Ok(Processing::Color(ColorOperation::new(vec![Arc::new(
            unit::Profile::new(stored.profile.as_str(), cube, stored.amount),
        )])))
    }
}

#[cfg(test)]
mod tests;
