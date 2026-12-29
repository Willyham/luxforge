//! The text typed into every generated control, and the rules that read it back. Validation always
//! runs against the declared parameter, never against a parsed copy, so an invalid field keeps what
//! was typed and commits nothing.
use crate::state::control_tree::walk;
use crate::state::number::{NumberSpec, number_text};
use crate::state::tools::ControlOwner;
use luxforge_core::{
    ActionDescriptor, Control, ModuleDescriptor, ParameterDescriptor, ParameterKind, check_value,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The channels of a color parameter, in declared order.
pub(crate) const CHANNELS: [&str; 3] = ["R", "G", "B"];

/// The text typed into each generated field, by (action id, parameter name).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fields(BTreeMap<(String, String), String>);

impl Fields {
    /// Seed every declared field from its parameter's default, else from the limit it accepts.
    ///
    /// The host's own `mask.*` controls are seeded beside the modules', from the same declarations
    /// through the same walk: they are declared with the same types, so a mask's amount field and a
    /// gradient endpoint arrive here exactly as a module's slider does.
    pub(crate) fn seeded(modules: &[ModuleDescriptor]) -> Self {
        let mut fields = Self::default();
        for module in modules {
            seed_controls(ControlOwner::Module(module), &module.controls, &mut fields);
            // A variant's control edits its providing module's parameter, seeded from that
            // module's declarations: on a RAW photo Temperature is `set-raw`'s, in kelvin.
            for control in walk(&module.controls) {
                for variant in control.variants() {
                    let (Some(provider), Some(control)) = (
                        modules
                            .iter()
                            .find(|provider| provider.id == variant.module),
                        variant.control.as_deref(),
                    ) else {
                        continue;
                    };
                    seed_controls(
                        ControlOwner::Module(provider),
                        std::slice::from_ref(control),
                        &mut fields,
                    );
                }
            }
        }
        seed_controls(
            ControlOwner::Host,
            luxforge_core::mask::commands::controls(),
            &mut fields,
        );
        fields
    }

    pub(crate) fn get(&self, action: &str, parameter: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|((declared, name), _)| declared == action && name == parameter)
            .map(|(_, text)| text.as_str())
    }

    pub(crate) fn set(&mut self, action: &str, parameter: &str, text: String) {
        self.0
            .insert((action.to_owned(), parameter.to_owned()), text);
    }

    pub(crate) fn get_value(
        &self,
        action: &str,
        parameter: &ParameterDescriptor,
    ) -> Result<Value, String> {
        parse_field(
            parameter,
            self.get(action, &parameter.name).unwrap_or_default(),
        )
    }

    pub(crate) fn set_value(
        &mut self,
        action: &str,
        parameter: &ParameterDescriptor,
        value: &Value,
    ) -> Result<(), String> {
        let text = value_text(parameter, value)?;
        self.set(action, &parameter.name, text);
        Ok(())
    }

    /// Correlated evidence: what every generated control held when a frame was captured.
    pub(crate) fn summary(&self) -> Value {
        Value::Object(
            self.0
                .iter()
                .map(|((action, parameter), text)| {
                    (format!("{action}.{parameter}"), Value::from(text.clone()))
                })
                .collect(),
        )
    }
}

fn seed_controls(owner: ControlOwner<'_>, controls: &[Control], fields: &mut Fields) {
    for control in walk(controls) {
        let mut seed = |action: &str, parameter: &str| {
            if let Some(declared) = owner.parameter(action, parameter) {
                fields.set(action, parameter, seed_text(declared));
            }
        };
        match control {
            // The field that enables it is read as any field is, whether or not a control shows it.
            Control::Number(number) => {
                if let Some(condition) = &number.enabled_when {
                    seed(&number.action, &condition.parameter);
                }
                seed(&number.action, &number.parameter);
            }
            Control::Color(color) => seed(&color.action, &color.parameter),
            Control::Toggle(toggle) => seed(&toggle.action, &toggle.parameter),
            Control::Choice(choice) => seed(&choice.action, &choice.parameter),
            Control::QueryChoice(choice) => {
                for name in &choice.shared {
                    if let Some(parameter) = owner.parameter(&choice.action, name) {
                        fields.set(
                            &choice.action,
                            name,
                            if parameter.default.is_some() {
                                seed_text(parameter)
                            } else {
                                String::new()
                            },
                        );
                    }
                }
            }
            Control::Curve(curve) => {
                for channel in &curve.channels {
                    seed(&curve.action, &channel.parameter);
                }
            }
            // A band's edges and shoulders are its own number fields, seeded as any field is.
            Control::Range(range) => {
                for parameter in [
                    Some(&range.low),
                    Some(&range.high),
                    range.low_feather.as_ref(),
                    range.high_feather.as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    seed(&range.action, parameter);
                }
            }
            // A wheel's hue, saturation and luminance are its own number fields too.
            Control::Wheel(wheel) => {
                for parameter in wheel.parameters() {
                    seed(&wheel.action, parameter);
                }
            }
            Control::Stored(stored) => seed(&stored.action, &stored.parameter),
            // A group's swatch shows three fields no control does.
            Control::Group(luxforge_core::GroupControl {
                swatch: Some(swatch),
                ..
            }) => {
                for parameter in [&swatch.hue, &swatch.chroma, &swatch.lightness] {
                    seed(&swatch.action, parameter);
                }
            }
            // A one-step task reads which result, and which version of it, the photo holds.
            Control::Task(control) if control.one_step => {
                if let ControlOwner::Module(module) = owner
                    && let Some(apply) = module
                        .task(&control.task)
                        .and_then(|task| task.apply.as_ref())
                {
                    seed(&apply.action, &apply.parameter);
                    if let Some(choice) = &control.choice {
                        seed(&apply.action, &choice.parameter);
                    }
                }
            }
            // None carries a field of its own: a group's fields are its children's, an action
            // button submits the fields already seeded, a picker only enters its module's canvas
            // mode, a preset row submits a library preset's own settings, name and identity, and any
            // other task sends the open asset and a profile.
            Control::Group(_)
            | Control::View(_)
            | Control::Action(_)
            | Control::Picker(_)
            | Control::Presets(_)
            | Control::Task(_) => {}
        }
    }
}

/// One action's declared parameter, wherever the registered modules declare that action.
pub(crate) fn declared<'a>(
    modules: &'a [ModuleDescriptor],
    action: &str,
    parameter: &str,
) -> Option<&'a ParameterDescriptor> {
    crate::state::tools::declared_action(modules, action)?.parameter(parameter)
}

/// A field starts at the declared default; without one it starts at the lowest accepted value.
pub(crate) fn seed_text(parameter: &ParameterDescriptor) -> String {
    match &parameter.kind {
        ParameterKind::Integer { min, .. } => parameter
            .default
            .as_ref()
            .and_then(Value::as_i64)
            .unwrap_or(*min)
            .to_string(),
        ParameterKind::Number { min, .. } => number_spec(parameter).format(
            parameter
                .default
                .as_ref()
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite())
                .unwrap_or(*min),
        ),
        ParameterKind::Color => parameter
            .default
            .as_ref()
            .and_then(Value::as_array)
            .filter(|channels| channels.len() == CHANNELS.len())
            .map(|channels| {
                channels
                    .iter()
                    .map(|channel| channel.as_u64().unwrap_or_default().to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_else(|| "0,0,0".into()),
        ParameterKind::Enum { options } => parameter
            .default
            .as_ref()
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| options.first().cloned())
            .unwrap_or_default(),
        ParameterKind::Boolean => parameter
            .default
            .as_ref()
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .to_string(),
        // An artifact identity has no default and nothing sensible to seed.
        ParameterKind::Artifact => String::new(),
        ParameterKind::Artifacts { .. } => "[]".into(),
        ParameterKind::Curve {
            fixed_x,
            points_min,
            ..
        } => parameter
            .default
            .as_ref()
            .map(Value::to_string)
            .unwrap_or_else(|| {
                let xs = fixed_x.clone().unwrap_or_else(|| {
                    (0..*points_min)
                        .map(|index| index as f64 / (*points_min - 1) as f64)
                        .collect()
                });
                Value::Array(xs.into_iter().map(|x| serde_json::json!([x, x])).collect())
                    .to_string()
            }),
        ParameterKind::String { .. } | ParameterKind::Text { .. } => parameter
            .default
            .as_ref()
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default(),
        ParameterKind::Settings => parameter
            .default
            .as_ref()
            .map(Value::to_string)
            .unwrap_or_else(|| "{}".into()),
        ParameterKind::SettingsOrigin => parameter
            .default
            .as_ref()
            .map(Value::to_string)
            .unwrap_or_else(|| "null".into()),
        // Only a host method declares a structured value, and no panel field edits one.
        ParameterKind::Json => parameter
            .default
            .as_ref()
            .map(Value::to_string)
            .unwrap_or_else(|| "null".into()),
        // A path has no seed to start from: nothing here draws one, and an empty list is what a
        // field shows until a gesture or a client supplies one.
        ParameterKind::Points { .. } => parameter
            .default
            .as_ref()
            .map(Value::to_string)
            .unwrap_or_else(|| "[]".into()),
        // A setting's endpoint and secret never have a default: a destination is the person's
        // choice, and a secret is never shown.
        ParameterKind::Endpoint { .. } | ParameterKind::Secret { .. } => String::new(),
        // An identity names an object the panel's own selection supplies; nothing types one.
        ParameterKind::Identity { .. } => parameter
            .default
            .as_ref()
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default(),
    }
}

/// The spec of a parameter this module has already matched as a number.
fn number_spec(parameter: &ParameterDescriptor) -> NumberSpec {
    NumberSpec::of(parameter).expect("a number parameter has a number spec")
}

fn range_message(name: &str, min: i64, max: i64) -> String {
    format!("{name} must be an integer within {min}..={max}")
}

fn number_range_message(name: &str, min: f64, max: f64) -> String {
    format!(
        "{name} must be a number from {} to {}",
        number_text(min),
        number_text(max)
    )
}

/// One field's text read as the value its parameter declares, or the message naming what it needs.
pub(crate) fn parse_field(parameter: &ParameterDescriptor, text: &str) -> Result<Value, String> {
    let name = &parameter.name;
    match &parameter.kind {
        ParameterKind::Integer { min, max } => text
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|value| (min..=max).contains(&value))
            .map(Value::from)
            .ok_or_else(|| range_message(name, *min, *max)),
        ParameterKind::Number { min, max } => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && (min..=max).contains(&value))
            .map(Value::from)
            .ok_or_else(|| number_range_message(name, *min, *max)),
        ParameterKind::Color => parse_color(text)
            .map(|rgb| Value::from(rgb.to_vec()))
            .ok_or_else(|| format!("{name} must be three channels 0..=255")),
        ParameterKind::Enum { options } => options
            .iter()
            .find(|option| *option == text.trim())
            .map(|option| Value::from(option.clone()))
            .ok_or_else(|| format!("{name} must be one of {}", options.join(", "))),
        ParameterKind::Boolean => text
            .trim()
            .parse::<bool>()
            .map(Value::from)
            .map_err(|_| format!("{name} must be a boolean")),
        ParameterKind::Artifact => luxforge_core::ArtifactId::parse(text.trim())
            .map(|id| Value::from(id.as_str()))
            .map_err(|_| format!("{name} must be an artifact identity")),
        ParameterKind::Artifacts { .. } => serde_json::from_str::<Value>(text.trim())
            .map_err(|_| format!("{name} must be a JSON list of artifact identities"))
            .and_then(|value| {
                check_value(parameter, &value)
                    .map_err(|error| error.detail)
                    .map(|_| value)
            }),
        ParameterKind::Curve { .. } => serde_json::from_str::<Value>(text.trim())
            .map_err(|_| format!("{name} must be a JSON curve point list"))
            .and_then(|value| {
                check_value(parameter, &value)
                    .map_err(|error| error.detail)
                    .map(|_| value)
            }),
        // Text is taken as typed, untrimmed: the parameter's own check decides what it accepts.
        ParameterKind::String { .. }
        | ParameterKind::Text { .. }
        | ParameterKind::Identity { .. } => {
            let value = Value::from(text);
            check_value(parameter, &value)
                .map_err(|error| error.detail)
                .map(|_| value)
        }
        ParameterKind::Json => {
            serde_json::from_str::<Value>(text.trim()).map_err(|_| format!("{name} must be JSON"))
        }
        ParameterKind::Settings => serde_json::from_str::<Value>(text.trim())
            .map_err(|_| format!("{name} must be a JSON settings object"))
            .and_then(|value| {
                check_value(parameter, &value)
                    .map_err(|error| error.detail)
                    .map(|_| value)
            }),
        ParameterKind::SettingsOrigin => serde_json::from_str::<Value>(text.trim())
            .map_err(|_| format!("{name} must be a JSON origin object"))
            .and_then(|value| {
                check_value(parameter, &value)
                    .map_err(|error| error.detail)
                    .map(|_| value)
            }),
        // No panel widget edits a path: a path is drawn on the canvas, so this exists only so a
        // path a client posted can be shown and read back through the same generic check.
        ParameterKind::Points { .. } => serde_json::from_str::<Value>(text.trim())
            .map_err(|_| format!("{name} must be a JSON list of [x, y] positions"))
            .and_then(|value| {
                check_value(parameter, &value)
                    .map_err(|error| error.detail)
                    .map(|_| value)
            }),
        ParameterKind::Endpoint { .. } => {
            let value = Value::from(text.trim());
            check_value(parameter, &value)
                .map_err(|error| error.detail)
                .map(|_| value)
        }
        // A secret is typed into its own masked field and sent only by `set-secret`.
        ParameterKind::Secret { .. } => Err(format!("{name} is a secret and is set on its own")),
    }
}

/// One authoritative recipe or API value as this parameter's editable field text.
pub(crate) fn value_text(parameter: &ParameterDescriptor, value: &Value) -> Result<String, String> {
    check_value(parameter, value).map_err(|error| error.detail)?;
    Ok(match &parameter.kind {
        ParameterKind::Integer { .. } => value.as_i64().unwrap().to_string(),
        ParameterKind::Number { .. } => number_spec(parameter).format(value.as_f64().unwrap()),
        ParameterKind::Enum { .. } => value.as_str().unwrap().to_owned(),
        ParameterKind::Color => value
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(","),
        ParameterKind::Boolean => value.as_bool().unwrap().to_string(),
        ParameterKind::Artifact => value.as_str().unwrap().to_owned(),
        ParameterKind::Curve { .. }
        | ParameterKind::Artifacts { .. }
        | ParameterKind::Points { .. }
        | ParameterKind::Settings
        | ParameterKind::SettingsOrigin
        | ParameterKind::Json => value.to_string(),
        ParameterKind::String { .. }
        | ParameterKind::Text { .. }
        | ParameterKind::Endpoint { .. }
        | ParameterKind::Identity { .. } => value.as_str().unwrap().to_owned(),
        // No plain value of a secret passes the check above.
        ParameterKind::Secret { .. } => unreachable!("a secret has no plain value"),
    })
}

fn parse_color(text: &str) -> Option<[u8; 3]> {
    let mut channels = text.split(',');
    let mut rgb = [0u8; 3];
    for slot in rgb.iter_mut() {
        *slot = channels.next()?.trim().parse().ok()?;
    }
    channels.next().is_none().then_some(rgb)
}

pub(crate) fn channel_text(value: &str, index: usize) -> &str {
    value.split(',').nth(index).unwrap_or_default().trim()
}

/// One channel of a color field replaced, keeping the other two as typed.
pub(crate) fn replace_channel(current: &str, index: usize, text: &str) -> String {
    let mut channels: Vec<&str> = (0..CHANNELS.len())
        .map(|channel| channel_text(current, channel))
        .collect();
    let trimmed = text.trim();
    if let Some(slot) = channels.get_mut(index) {
        *slot = trimmed;
    }
    channels.join(",")
}

/// A control label carries the parameter's declared unit, e.g. `X (px)`, for the kinds whose
/// value cannot: an enum's chips or a colour's channels. A slider shows the unit after its value.
pub(crate) fn labelled(label: &str, parameter: &ParameterDescriptor) -> String {
    match &parameter.unit {
        Some(unit) => format!("{label} ({unit})"),
        None => label.to_owned(),
    }
}

/// A stable widget identity per generated field, so focus survives a redraw.
pub(crate) fn field_id(action: &str, parameter: &str, channel: Option<&str>) -> String {
    match channel {
        Some(channel) => format!("luxforge.field.{action}.{parameter}.{channel}"),
        None => format!("luxforge.field.{action}.{parameter}"),
    }
}

pub(crate) fn undeclared_label(action: &str, parameter: &str) -> String {
    format!("Unsupported control: {action} declares no parameter {parameter}")
}

/// The request fields for one action.
///
/// A **patch** action sends exactly the fields it was given and nothing else: a generated control
/// submits its own parameter, and a reset or action control submits its declared preset. Filling
/// the other declared parameters would turn one slider's move into a patch over the whole module,
/// which is the difference between "set Exposure" and "set every Basic field to whatever the panel
/// happens to show".
///
/// Every other action keeps sending every parameter it declares: preset values merged over the
/// parsed field text, preset wins, so crop and pixel requests are unchanged. A parameter with a
/// declared default is left out so the host applies that default, and so is an identity: it names
/// the object the request addresses, which the caller's selection adds as the request's target.
/// A blank optional input without a default stays absent, so leaving a focal override blank
/// preserves the source's EXIF value rather than parsing a synthetic override.
pub(crate) fn action_params(
    action: &ActionDescriptor,
    preset: &Map<String, Value>,
    fields: &Fields,
) -> Result<Map<String, Value>, String> {
    if action.patch {
        return Ok(preset.clone());
    }
    let mut params = Map::new();
    for parameter in &action.parameters {
        if parameter.kind.is_identity() {
            continue;
        }
        if let Some(value) = preset.get(&parameter.name) {
            params.insert(parameter.name.clone(), value.clone());
        } else if let Some(text) = fields.get(&action.id, &parameter.name) {
            if text.trim().is_empty() && !parameter.required && parameter.default.is_none() {
                continue;
            }
            params.insert(parameter.name.clone(), parse_field(parameter, text)?);
        } else if parameter.default.is_none() && parameter.required {
            return Err(format!("{} requires {}", action.title, parameter.name));
        }
    }
    Ok(params)
}

/// What one generated control submits when it is released, or when Enter is pressed in its field.
///
/// A control of a patch action submits its own parameter alone, read from the field exactly as it
/// is displayed; every other control keeps submitting the preset of the first control that invokes
/// the action, which [`action_params`] then merges over the remaining fields.
pub(crate) fn submit_preset(
    modules: &[ModuleDescriptor],
    action: &str,
    parameter: Option<&str>,
    fields: &Fields,
) -> Result<Map<String, Value>, String> {
    let declared = crate::state::tools::declared_action(modules, action)
        .ok_or_else(|| format!("No module declares the action {action}"))?;
    if declared.patch {
        let Some(parameter) = parameter else {
            // A patch action reached without a field is a control that carries its own preset,
            // such as a group reset; the preset is the whole request.
            return Ok(control_preset_of(modules, action));
        };
        let declared = declared
            .parameter(parameter)
            .ok_or_else(|| undeclared_label(action, parameter))?;
        let text = fields.get(action, parameter).unwrap_or_default();
        let value = parse_field(declared, text)?;
        return Ok([(parameter.to_owned(), value)].into_iter().collect());
    }
    Ok(control_preset_of(modules, action))
}

/// The preset of the first generated control that invokes this action, if any.
fn control_preset_of(modules: &[ModuleDescriptor], action: &str) -> Map<String, Value> {
    modules
        .iter()
        .find_map(|module| control_preset(&module.controls, action))
        .cloned()
        .unwrap_or_default()
}

/// What resetting one field runs — a double-click on its label or rail, or its field's own reset —
/// as the action and the parameters it is sent with.
///
/// A number control that declares its own reset runs exactly that: an action of its module with
/// fixed parameters, such as RAW's custom temperature and tint returning the development to As
/// shot. Otherwise the field returns to its declared default, which runs as one action exactly
/// where one field is already a whole request — a patch action's field, which the module merges,
/// or the only parameter its action declares. An action with a second parameter has no way to send
/// one field alone, so the reset only refills the text there, as it has always done. A non-patch
/// action's default is the value that is sent, so a parameter that declares none cannot be reset
/// this way either; `seed_text` would invent its minimum, and inventing a value to commit is not a
/// reset.
pub(crate) fn field_reset(
    modules: &[ModuleDescriptor],
    action: &str,
    parameter: &str,
) -> Option<(String, Map<String, Value>)> {
    if let Some(reset) = crate::state::tools::declared_field_reset(modules, action, parameter) {
        return Some((reset.action.clone(), reset.preset.clone()));
    }
    let declared = crate::state::tools::declared_action(modules, action)?;
    if !declared.patch && !crate::state::tools::drafts_alone(modules, action, parameter) {
        return None;
    }
    let declared = declared.parameter(parameter)?;
    if !crate::state::tools::is_patch(modules, action) && declared.default.is_none() {
        return None;
    }
    let value = parse_field(declared, &seed_text(declared)).ok()?;
    Some((
        action.to_owned(),
        [(parameter.to_owned(), value)].into_iter().collect(),
    ))
}

fn control_preset<'a>(controls: &'a [Control], action: &str) -> Option<&'a Map<String, Value>> {
    walk(controls).find_map(|control| match control {
        Control::Action(button) if button.action == action => Some(&button.preset),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_choice_optional_blank_input_stays_absent_from_selection() {
        let action = ActionDescriptor {
            parameters: vec![
                ParameterDescriptor::new("key", ParameterKind::String { max_length: 32 })
                    .required(true),
                ParameterDescriptor::number("focal", 0.5, 2000.0),
            ],
            ..ActionDescriptor::new("select-choice", "Select choice", "test")
        };
        let mut fields = Fields::default();
        fields.set("select-choice", "focal", String::new());
        let preset = Map::from_iter([("key".into(), Value::String("one".into()))]);
        assert_eq!(action_params(&action, &preset, &fields).unwrap(), preset);
        fields.set("select-choice", "focal", "35".into());
        assert_eq!(
            action_params(&action, &preset, &fields).unwrap()["focal"],
            35.0
        );
        fields.set("select-choice", "focal", "invalid".into());
        assert!(action_params(&action, &preset, &fields).is_err());
    }
    use crate::state::tools::{declared_action, point_pick};
    use serde_json::json;

    fn decimals_for(parameter: &ParameterDescriptor) -> usize {
        number_spec(parameter).decimals
    }

    fn format_number(parameter: &ParameterDescriptor, value: f64) -> String {
        number_spec(parameter).format(value)
    }

    #[test]
    fn boolean_color_and_curve_fields_reflect_exact_authoritative_values() {
        let descriptor = crate::state::testing::controls_descriptor();
        let action = descriptor.action("fixture-set").unwrap();
        let mut fields = Fields::seeded(std::slice::from_ref(&descriptor));
        for (name, value, expected_text) in [
            ("enabled", json!(true), "true"),
            ("rgb", json!([12, 34, 56]), "12,34,56"),
            (
                "master",
                json!([[0.0, 0.0], [0.25, 0.37], [1.0, 1.0]]),
                "[[0.0,0.0],[0.25,0.37],[1.0,1.0]]",
            ),
        ] {
            let parameter = action.parameter(name).unwrap();
            fields.set_value(&action.id, parameter, &value).unwrap();
            assert_eq!(fields.get(&action.id, name), Some(expected_text));
            assert_eq!(fields.get_value(&action.id, parameter).unwrap(), value);
        }
        let curve = action.parameter("master").unwrap();
        assert!(
            fields
                .set_value(
                    &action.id,
                    curve,
                    &json!([[0.0, 0.0], [0.0, 0.5], [1.0, 1.0]])
                )
                .is_err()
        );
        assert_eq!(
            fields.get_value(&action.id, curve).unwrap(),
            json!([[0.0, 0.0], [0.25, 0.37], [1.0, 1.0]])
        );
    }

    /// The descriptors a developer run of the desktop would fetch through `module.list`, and the
    /// point fixture no registry serves.
    fn descriptors() -> Vec<ModuleDescriptor> {
        crate::state::testing::descriptors()
    }

    fn parameter_of<'a>(
        modules: &'a [ModuleDescriptor],
        action: &str,
        name: &str,
    ) -> &'a ParameterDescriptor {
        declared_action(modules, action)
            .and_then(|declared| declared.parameter(name))
            .expect("the declared parameter")
    }

    /// A declared number parameter: the kind the crop module's angle and rectangle use.
    fn number_parameter(default: Option<Value>) -> ParameterDescriptor {
        ParameterDescriptor {
            name: "angle".into(),
            kind: ParameterKind::Number {
                min: -45.0,
                max: 45.0,
            },
            required: true,
            default,
            unit: Some("deg".into()),
            step: None,
            precision: None,
            soft_min: None,
            soft_max: None,
            fine_step: None,
            zero: None,
            notes: "test".into(),
        }
    }

    /// The same parameter with the hints a module can declare for it.
    fn hinted(
        default: Option<Value>,
        step: Option<f64>,
        precision: Option<u8>,
    ) -> ParameterDescriptor {
        ParameterDescriptor {
            step,
            precision,
            ..number_parameter(default)
        }
    }

    #[test]
    fn fields_are_seeded_from_declared_defaults_and_limits() {
        let modules = descriptors();
        let fields = Fields::seeded(&modules);
        let (action, x, y) =
            point_pick(&modules).expect("the point fixture declares a canvas pick");
        assert_eq!(
            fields.get(action, x),
            Some("0"),
            "integers seed at their min"
        );
        assert_eq!(fields.get(action, y), Some("0"));
        let color = declared_action(&modules, action)
            .expect("the declared action")
            .parameters
            .iter()
            .find(|parameter| matches!(parameter.kind, ParameterKind::Color))
            .expect("the point action declares a color");
        assert_eq!(fields.get(action, &color.name), Some("0,0,0"));
        // The host's own mask controls are seeded from the same declarations through the same
        // walk, so a gradient endpoint and a mask's amount are fields exactly as a module's are.
        assert_eq!(fields.get("mask.set-amount", "amount"), Some("0"));
        assert_eq!(fields.get("mask.set-component-mode", "mode"), Some("add"));
        assert_eq!(fields.get("mask.set-linear", "x0"), Some("-1.00"));
        for (name, expected) in [
            ("sharpening", "0"),
            ("radius", "1.0"),
            ("sharpen-detail", "25"),
            ("sharpen-masking", "0"),
            ("luminance", "0"),
            ("luminance-detail", "50"),
            ("colour", "0"),
            ("colour-detail", "50"),
            ("red-shift", "0.0"),
            ("vignetting", "0"),
            ("vignetting-midpoint", "50"),
            ("purple-fringe", "0"),
            ("purple-fringe-from", "30"),
            ("purple-fringe-to", "70"),
            ("green-fringe", "0"),
            ("green-fringe-from", "40"),
            ("green-fringe-to", "60"),
        ] {
            assert_eq!(fields.get("set-detail", name), Some(expected), "{name}");
        }
        // A curve field seeds its declared default points: the Tone curve's identity.
        assert_eq!(
            fields.get("set-curve", "luminance"),
            Some("[[0.0,0.0],[1.0,1.0]]")
        );
        // Only declared fields exist: an action driven by presets alone has none, and every
        // declared number, integer, colour and curve parameter of a built-in has exactly one.
        assert_eq!(
            fields
                .summary()
                .as_object()
                .expect("an object")
                .keys()
                .collect::<Vec<_>>(),
            [
                "mask.set-amount.amount",
                "mask.set-colour-range.refine",
                "mask.set-component-invert.invert",
                "mask.set-component-mode.mode",
                "mask.set-invert.invert",
                "mask.set-linear.x0",
                "mask.set-linear.x1",
                "mask.set-linear.y0",
                "mask.set-linear.y1",
                "mask.set-luminance-range.high",
                "mask.set-luminance-range.high_feather",
                "mask.set-luminance-range.low",
                "mask.set-luminance-range.low_feather",
                "mask.set-model.feather",
                "mask.set-model.threshold",
                "mask.set-radial.angle",
                "mask.set-radial.feather",
                "mask.set-radial.radius_x",
                "mask.set-radial.radius_y",
                "mask.set-radial.x",
                "mask.set-radial.y",
                "select-controls-choice.show-disabled",
                "select-lens-profile.focal",
                "set-ai-denoise.amount",
                "set-ai-denoise.best",
                "set-ai-denoise.fast",
                "set-ai-denoise.quality",
                "set-basic.blacks",
                "set-basic.contrast",
                "set-basic.exposure",
                "set-basic.highlights",
                "set-basic.saturation",
                "set-basic.shadows",
                "set-basic.temperature",
                "set-basic.tint",
                "set-basic.vibrance",
                "set-basic.whites",
                "set-controls.amount",
                "set-controls.coordinate",
                "set-controls.count",
                "set-controls.enabled",
                "set-controls.master",
                "set-controls.mode",
                "set-controls.mode-chips",
                "set-controls.mode-menu",
                "set-controls.red",
                "set-controls.rgb",
                "set-controls.rgb-fields",
                "set-controls.wheel-hue",
                "set-controls.wheel-luminance",
                "set-controls.wheel-saturation",
                "set-creative-profile.amount",
                "set-creative-profile.name",
                "set-curve.blue",
                "set-curve.green",
                "set-curve.luminance",
                "set-curve.red",
                "set-curve.region-darks",
                "set-curve.region-highlight-split",
                "set-curve.region-highlights",
                "set-curve.region-lights",
                "set-curve.region-midtone-split",
                "set-curve.region-shadow-split",
                "set-curve.region-shadows",
                "set-detail.blue-shift",
                "set-detail.blue-shift-curve",
                "set-detail.colour",
                "set-detail.colour-detail",
                "set-detail.green-fringe",
                "set-detail.green-fringe-from",
                "set-detail.green-fringe-to",
                "set-detail.luminance",
                "set-detail.luminance-detail",
                "set-detail.purple-fringe",
                "set-detail.purple-fringe-from",
                "set-detail.purple-fringe-to",
                "set-detail.radius",
                "set-detail.red-shift",
                "set-detail.red-shift-curve",
                "set-detail.sharpen-detail",
                "set-detail.sharpen-masking",
                "set-detail.sharpening",
                "set-detail.vignetting",
                "set-detail.vignetting-midpoint",
                "set-grain.amount",
                "set-grain.roughness",
                "set-grain.size",
                "set-lens-blur.amount",
                "set-lens-blur.depth",
                "set-lens-blur.focus",
                "set-lens-blur.range",
                "set-look.amount",
                "set-look.look",
                "set-mixer.aqua-grey",
                "set-mixer.aqua-hue",
                "set-mixer.aqua-luminance",
                "set-mixer.aqua-saturation",
                "set-mixer.black-and-white",
                "set-mixer.blue-grey",
                "set-mixer.blue-hue",
                "set-mixer.blue-luminance",
                "set-mixer.blue-saturation",
                "set-mixer.calibration-blue-hue",
                "set-mixer.calibration-blue-saturation",
                "set-mixer.calibration-green-hue",
                "set-mixer.calibration-green-saturation",
                "set-mixer.calibration-red-hue",
                "set-mixer.calibration-red-saturation",
                "set-mixer.calibration-shadow-tint",
                "set-mixer.grade-balance",
                "set-mixer.grade-blending",
                "set-mixer.grade-global-hue",
                "set-mixer.grade-global-luminance",
                "set-mixer.grade-global-saturation",
                "set-mixer.grade-highlights-hue",
                "set-mixer.grade-highlights-luminance",
                "set-mixer.grade-highlights-saturation",
                "set-mixer.grade-midtones-hue",
                "set-mixer.grade-midtones-luminance",
                "set-mixer.grade-midtones-saturation",
                "set-mixer.grade-shadows-hue",
                "set-mixer.grade-shadows-luminance",
                "set-mixer.grade-shadows-saturation",
                "set-mixer.green-grey",
                "set-mixer.green-hue",
                "set-mixer.green-luminance",
                "set-mixer.green-saturation",
                "set-mixer.magenta-grey",
                "set-mixer.magenta-hue",
                "set-mixer.magenta-luminance",
                "set-mixer.magenta-saturation",
                "set-mixer.orange-grey",
                "set-mixer.orange-hue",
                "set-mixer.orange-luminance",
                "set-mixer.orange-saturation",
                "set-mixer.purple-grey",
                "set-mixer.purple-hue",
                "set-mixer.purple-luminance",
                "set-mixer.purple-saturation",
                "set-mixer.red-grey",
                "set-mixer.red-hue",
                "set-mixer.red-luminance",
                "set-mixer.red-saturation",
                "set-mixer.yellow-grey",
                "set-mixer.yellow-hue",
                "set-mixer.yellow-luminance",
                "set-mixer.yellow-saturation",
                "set-perspective.horizontal",
                "set-perspective.rotate",
                "set-perspective.vertical",
                "set-point-colour.point-1-colour-chroma",
                "set-point-colour.point-1-colour-hue",
                "set-point-colour.point-1-colour-lightness",
                "set-point-colour.point-1-hue",
                "set-point-colour.point-1-luminance",
                "set-point-colour.point-1-range",
                "set-point-colour.point-1-saturation",
                "set-point-colour.point-2-colour-chroma",
                "set-point-colour.point-2-colour-hue",
                "set-point-colour.point-2-colour-lightness",
                "set-point-colour.point-2-hue",
                "set-point-colour.point-2-luminance",
                "set-point-colour.point-2-range",
                "set-point-colour.point-2-saturation",
                "set-point-colour.point-3-colour-chroma",
                "set-point-colour.point-3-colour-hue",
                "set-point-colour.point-3-colour-lightness",
                "set-point-colour.point-3-hue",
                "set-point-colour.point-3-luminance",
                "set-point-colour.point-3-range",
                "set-point-colour.point-3-saturation",
                "set-point-colour.point-4-colour-chroma",
                "set-point-colour.point-4-colour-hue",
                "set-point-colour.point-4-colour-lightness",
                "set-point-colour.point-4-hue",
                "set-point-colour.point-4-luminance",
                "set-point-colour.point-4-range",
                "set-point-colour.point-4-saturation",
                "set-point.rgb",
                "set-point.x",
                "set-point.y",
                "set-presence.clarity",
                "set-presence.dehaze",
                "set-presence.texture",
                // Basic's RAW variants of Temperature and Tint, seeded from the RAW module's
                // own declarations.
                "set-raw.temperature",
                "set-raw.tint",
                "set-vignette.amount",
                "set-vignette.feather",
                "set-vignette.highlights",
                "set-vignette.midpoint",
                "set-vignette.roundness"
            ],
            "{}",
            fields.summary()
        );
        assert_eq!(
            seed_text(&ParameterDescriptor {
                default: Some(json!(7)),
                ..parameter_of(&modules, action, x).clone()
            }),
            "7",
            "a declared default wins over the minimum"
        );
        assert_eq!(
            seed_text(&number_parameter(None)),
            "-45",
            "a number without a default seeds at its min"
        );
        assert_eq!(
            seed_text(&number_parameter(Some(json!(0)))),
            "0",
            "a whole number default seeds without trailing noise"
        );
        // A parameter that declares nothing is shown with the decimals of the generic step the
        // panel derives from its range, which over -45..45 is whole degrees.
        assert_eq!(seed_text(&number_parameter(Some(json!(-3.5)))), "-3.5");
        // Declaring a precision is how a module asks for the digits it cares about.
        assert_eq!(
            seed_text(&hinted(Some(json!(-3.5)), Some(0.1), Some(1))),
            "-3.5"
        );
        assert_eq!(
            seed_text(&hinted(Some(json!(-3.5)), Some(0.01), Some(2))),
            "-3.50"
        );
    }

    /// Ordinary values use the declared decimals without float noise. A value reached through a
    /// fine step shows the extra digits it needs, so its field remains editable without losing it.
    #[test]
    fn a_declared_parameters_value_is_shown_with_the_decimals_it_declares() {
        // A declared precision wins outright.
        let declared = hinted(None, Some(0.01), Some(2));
        assert_eq!(decimals_for(&declared), 2);
        assert_eq!(format_number(&declared, 0.001), "0.001");
        assert_eq!(
            parse_field(&declared, &format_number(&declared, 0.001)),
            Ok(json!(0.001))
        );
        for (value, text) in [
            (1.7000000000000002, "1.70"),
            (0.0, "0.00"),
            (-3.5, "-3.50"),
            (-0.0, "0.00"),
            (-0.004, "-0.004"),
            (-0.006, "-0.006"),
        ] {
            assert_eq!(format_number(&declared, value), text, "{value}");
        }
        // Without a precision the declared step decides: 0.5 is one decimal, 10 is none.
        assert_eq!(decimals_for(&hinted(None, Some(0.5), None)), 1);
        assert_eq!(format_number(&hinted(None, Some(0.5), None), 2.25), "2.25");
        assert_eq!(decimals_for(&hinted(None, Some(10.0), None)), 0);
        assert_eq!(format_number(&hinted(None, Some(10.0), None), 40.0), "40");
        assert_eq!(decimals_for(&hinted(None, Some(0.001), None)), 3);
        // Without either, the generic step over the range does: 90 degrees give whole degrees.
        assert_eq!(decimals_for(&number_parameter(None)), 0);
        assert_eq!(format_number(&number_parameter(None), -0.4), "-0.4");
        // An integer parameter is an integer whatever else it says.
        let modules = descriptors();
        let (action, x, _) = point_pick(&modules).expect("a canvas pick");
        let coordinate = parameter_of(&modules, action, x);
        assert_eq!(decimals_for(coordinate), 0);
        assert_eq!(format_number(coordinate, 12.0), "12");
        // A step no control could use asks for no decimals rather than endless ones.
        assert_eq!(decimals_for(&hinted(None, Some(1.0 / 3.0), None)), 6);
        assert_eq!(decimals_for(&hinted(None, Some(f64::NAN), None)), 0);
    }

    /// Every number parameter a registered module puts behind a generated control declares its
    /// own step and precision, so no slider on screen falls back to the generic rule. Parameters
    /// the host drives itself (the crop frame's rectangle and angle, which the crop panel edits)
    /// are not generated controls and are not covered by this.
    #[test]
    fn every_generated_number_control_of_a_built_in_names_its_step_and_precision() {
        let modules = descriptors();
        let mut checked = 0;
        for module in &modules {
            for control in walk(&module.controls) {
                let Control::Number(number) = control else {
                    continue;
                };
                let (action, parameter) = (&number.action, &number.parameter);
                let declared = ControlOwner::Module(module)
                    .parameter(action, parameter)
                    .expect("a generated control names a declared parameter");
                if !matches!(declared.kind, ParameterKind::Number { .. }) {
                    continue;
                }
                assert!(
                    declared.step.is_some() && declared.precision.is_some(),
                    "{action}.{parameter} declares no step or precision"
                );
                checked += 1;
            }
        }
        assert!(checked >= 10, "only {checked} generated number controls");
    }

    #[test]
    fn field_text_is_validated_against_the_declared_parameter() {
        let modules = descriptors();
        let (action, x, _) = point_pick(&modules).expect("a canvas pick");
        let coordinate = parameter_of(&modules, action, x);
        assert_eq!(parse_field(coordinate, " 12 ").unwrap(), json!(12));
        for text in ["", "1.5", "-1", "16384", "twelve"] {
            let message = parse_field(coordinate, text).expect_err(text);
            assert!(message.contains("0..=16383"), "{text}: {message}");
        }
        let color = declared_action(&modules, action)
            .expect("the declared action")
            .parameters
            .iter()
            .find(|parameter| matches!(parameter.kind, ParameterKind::Color))
            .expect("a color parameter");
        assert_eq!(parse_field(color, "255,0,0").unwrap(), json!([255, 0, 0]));
        for text in ["255,0", "256,0,0", "255,0,0,0", "a,b,c", ""] {
            let message = parse_field(color, text).expect_err(text);
            assert!(message.contains("0..=255"), "{text}: {message}");
        }
        let angle = number_parameter(None);
        for (text, expected) in [
            (" -3.5 ", json!(-3.5)),
            ("0", json!(0.0)),
            ("45", json!(45.0)),
        ] {
            assert_eq!(parse_field(&angle, text).unwrap(), expected, "{text}");
        }
        for text in ["", "45.1", "-45.1", "three", "1e400", "nan", "inf"] {
            let message = parse_field(&angle, text).expect_err(text);
            assert_eq!(
                message, "angle must be a number from -45 to 45",
                "{text}: {message}"
            );
        }
        let choice = modules
            .iter()
            .flat_map(|module| module.actions.iter())
            .flat_map(|action| action.parameters.iter())
            .find(|parameter| matches!(parameter.kind, ParameterKind::Enum { .. }))
            .expect("the crop module declares an enum");
        let ParameterKind::Enum { options } = &choice.kind else {
            unreachable!("filtered above")
        };
        assert_eq!(
            parse_field(choice, &options[0]).unwrap(),
            json!(options[0].clone())
        );
        let message = parse_field(choice, "sideways").expect_err("an undeclared option");
        assert!(message.contains(&options[0]), "{message}");
    }

    #[test]
    fn colour_channels_are_edited_one_at_a_time() {
        assert_eq!(channel_text("1,2,3", 1), "2");
        assert_eq!(channel_text("1,2", 2), "");
        assert_eq!(replace_channel("1,2,3", 1, " 200 "), "1,200,3");
        assert_eq!(replace_channel("", 0, "5"), "5,,");
    }

    #[test]
    fn action_parameters_merge_presets_over_field_values() {
        let modules = descriptors();
        let (action, x, y) = point_pick(&modules).expect("a canvas pick");
        let declared = declared_action(&modules, action).expect("the declared action");
        let mut fields = Fields::seeded(&modules);
        fields.set(action, x, "4".into());
        fields.set(action, y, "5".into());
        let params = action_params(declared, &Map::new(), &fields).unwrap();
        assert_eq!(params[x], json!(4));
        assert_eq!(params[y], json!(5));
        let preset = json!({ x: 9 }).as_object().expect("an object").clone();
        let params = action_params(declared, &preset, &fields).unwrap();
        assert_eq!(params[x], json!(9), "the preset wins over the field");
        assert_eq!(params[y], json!(5));
        fields.set(action, x, "nine".into());
        let message = action_params(declared, &Map::new(), &fields)
            .expect_err("an unparsable field stops the request");
        assert!(message.contains("0..=16383"), "{message}");
        assert!(
            action_params(declared, &preset, &fields).is_ok(),
            "a preset supplies the parameter the field cannot"
        );
    }

    #[test]
    fn an_action_runs_only_when_every_required_parameter_is_supplied() {
        let modules = descriptors();
        let fields = Fields::seeded(&modules);
        let runnable = |action: &str, preset: &Map<String, Value>| {
            action_params(
                declared_action(&modules, action).expect("the declared action"),
                preset,
                &fields,
            )
            .is_ok()
        };
        for module in &modules {
            for control in &module.controls {
                let Control::Group(group) = control else {
                    continue;
                };
                for child in &group.controls {
                    if let Control::Action(button) = child {
                        let (action, preset) = (&button.action, &button.preset);
                        assert!(
                            runnable(action, preset),
                            "{action} is not runnable from its declared control"
                        );
                        // A patch runs with whichever fields it is sent, so only another
                        // action's button needs its preset.
                        let patch = declared_action(&modules, action).is_some_and(|a| a.patch);
                        assert!(
                            preset.is_empty() || patch || !runnable(action, &Map::new()),
                            "{action} needs its preset to run"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn enter_in_a_field_runs_the_first_control_that_invokes_the_action() {
        let modules = descriptors();
        let fields = Fields::seeded(&modules);
        let (action, x, _) = point_pick(&modules).expect("a canvas pick");
        assert_eq!(
            submit_preset(&modules, action, Some(x), &fields),
            Ok(Map::new()),
            "the pixel action is not a patch, so its fields all travel together"
        );
        // The crop module's controls are action buttons rather than fields, which is the
        // shape this submit rule is about; Basic's are sliders of a patch action.
        let choice = modules
            .iter()
            .find(|module| module.id == "luxforge.crop")
            .expect("the crop module");
        let Some(Control::Group(group)) = choice.controls.first() else {
            unreachable!("transform controls are grouped")
        };
        let Control::Action(button) = &group.controls[0] else {
            unreachable!("the first transform control invokes an action")
        };
        assert_eq!(
            submit_preset(&modules, &button.action, None, &fields).as_ref(),
            Ok(&button.preset)
        );
        assert!(submit_preset(&modules, "no-such-action", None, &fields).is_err());
    }

    /// The generic submit rule, proved on the descriptors the desktop actually fetches: a control
    /// of a patch action submits its own parameter alone, a reset control of one submits its
    /// declared preset alone, and every other control keeps sending the action's whole parameter
    /// list, so crop and pixel requests are unchanged.
    #[test]
    fn a_patch_actions_control_submits_its_own_field_and_nothing_else() {
        let modules = descriptors();
        let mut fields = Fields::seeded(&modules);
        // The first patch a JPEG shows; the RAW development's applies only to a RAW photo.
        let patch = modules
            .iter()
            .filter(|module| module.applies_to(luxforge_core::SourceTag::Jpeg))
            // A section's slider: Corrections' operation edit is a patch with no control.
            .filter(|module| !module.controls.is_empty())
            .flat_map(|module| module.actions.iter())
            .find(|action| {
                action.patch
                    && matches!(
                        action.parameters.first().map(|field| &field.kind),
                        Some(luxforge_core::ParameterKind::Number { .. })
                    )
            })
            .expect("a built-in declares a field patch");
        let parameter = patch.parameters.first().expect("a declared field");
        fields.set(&patch.id, &parameter.name, "1.25".into());

        let preset = submit_preset(&modules, &patch.id, Some(&parameter.name), &fields).unwrap();
        assert_eq!(
            preset,
            json!({ parameter.name.clone(): 1.25 })
                .as_object()
                .cloned()
                .unwrap(),
            "a slider of a patch action submits its own parameter only"
        );
        assert_eq!(
            action_params(patch, &preset, &fields).unwrap(),
            preset,
            "and the request is exactly that patch, with no declared default filled in"
        );

        // A reset control of the same action submits its declared preset and nothing else.
        let reset = modules
            .iter()
            .flat_map(|module| group_resets(&module.controls))
            .find(|reset| reset.action == patch.id)
            .expect("the patch action declares a group reset");
        assert_eq!(
            action_params(patch, &reset.preset, &fields).unwrap(),
            reset.preset,
            "a group reset submits its preset alone"
        );
        assert!(
            !reset.preset.is_empty(),
            "a group reset names the fields it neutralizes"
        );

        // An unreadable field stops the submit with the range it needs, and mutates nothing.
        fields.set(&patch.id, &parameter.name, "sideways".into());
        let message = submit_preset(&modules, &patch.id, Some(&parameter.name), &fields)
            .expect_err("an unparsable field commits nothing");
        assert!(message.contains(&parameter.name), "{message}");

        // Every non-patch action still sends its whole declared parameter list.
        let (action, x, y) = point_pick(&modules).expect("a canvas pick");
        let declared = declared_action(&modules, action).expect("the declared action");
        assert!(!declared.patch);
        let fields = Fields::seeded(&modules);
        let preset = submit_preset(&modules, action, Some(x), &fields).unwrap();
        let params = action_params(declared, &preset, &fields).unwrap();
        for name in [x, y] {
            assert!(
                params.contains_key(name),
                "{action} must keep sending {name}: {params:?}"
            );
        }
    }

    /// A double-click on a patch action's label is one action setting that field to its default.
    #[test]
    fn a_double_click_resets_one_field_of_a_patch_action() {
        let modules = descriptors();
        // The first patch a JPEG shows; the RAW development's fields reset to As shot instead.
        let patch = modules
            .iter()
            .filter(|module| module.applies_to(luxforge_core::SourceTag::Jpeg))
            // A section's slider: Corrections' operation edit is a patch with no control.
            .filter(|module| !module.controls.is_empty())
            .flat_map(|module| module.actions.iter())
            .find(|action| {
                action.patch
                    && matches!(
                        action.parameters.first().map(|field| &field.kind),
                        Some(luxforge_core::ParameterKind::Number { .. })
                    )
            })
            .expect("a built-in declares a field patch");
        let parameter = patch.parameters.first().expect("a declared field");
        let (action, preset) = field_reset(&modules, &patch.id, &parameter.name)
            .expect("a patch action resets one field as one action");
        assert_eq!(action, patch.id);
        assert_eq!(preset.len(), 1);
        assert_eq!(
            preset[&parameter.name],
            parameter.default.clone().expect("a declared default")
        );
        // A non-patch action cannot send one field alone, so the double-click only refills text.
        let (action, x, _) = point_pick(&modules).expect("a canvas pick");
        assert_eq!(field_reset(&modules, action, x), None);
    }

    /// A number control that declares its own reset runs that action with its preset, and no
    /// field default; the same field without the declaration resets to its default again.
    #[test]
    fn a_declared_field_reset_runs_its_own_action() {
        let mut descriptor = crate::state::testing::controls_descriptor();
        // The declared reset sends another field, never the Amount default.
        let reset = luxforge_core::ResetAction {
            action: "fixture-set".into(),
            preset: json!({"mode": "two"}).as_object().unwrap().clone(),
        };
        let (action, parameter) = declare_amount_reset(&mut descriptor, Some(reset.clone()));
        let modules = [descriptor.clone()];
        assert_eq!(
            field_reset(&modules, &action, &parameter),
            Some((reset.action.clone(), reset.preset.clone()))
        );
        declare_amount_reset(&mut descriptor, None);
        let modules = [descriptor];
        let (sent, preset) = field_reset(&modules, &action, &parameter)
            .expect("a patch field resets to its default");
        assert_eq!(sent, action);
        assert_eq!(preset.keys().collect::<Vec<_>>(), [&parameter]);
    }

    /// Set the controls fixture's Amount slider's declared field reset, returning its field.
    pub(crate) fn declare_amount_reset(
        descriptor: &mut ModuleDescriptor,
        declared: Option<luxforge_core::ResetAction>,
    ) -> (String, String) {
        fn walk(
            controls: &mut [Control],
            declared: &Option<luxforge_core::ResetAction>,
        ) -> Option<(String, String)> {
            controls.iter_mut().find_map(|control| match control {
                Control::Group(luxforge_core::GroupControl { controls, .. }) => {
                    walk(controls, declared)
                }
                Control::Number(luxforge_core::NumberControl {
                    action,
                    parameter,
                    reset,
                    ..
                }) if parameter == "amount" => {
                    *reset = declared.clone();
                    Some((action.clone(), parameter.clone()))
                }
                _ => None,
            })
        }
        let field = walk(&mut descriptor.controls, &declared).expect("the Amount slider");
        descriptor
            .validate()
            .expect("the fixture validates with its reset");
        field
    }

    /// Every group reset a module's controls declare, in order.
    fn group_resets(controls: &[Control]) -> Vec<luxforge_core::ResetAction> {
        walk(controls)
            .filter_map(|control| match control {
                Control::Group(luxforge_core::GroupControl { reset, .. }) => reset.clone(),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_control_naming_an_undeclared_parameter_is_named_not_dropped() {
        assert_eq!(
            undeclared_label("act", "z"),
            "Unsupported control: act declares no parameter z"
        );
    }
}
