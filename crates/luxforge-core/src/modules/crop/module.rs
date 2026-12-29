//! Crop, transform and straighten: exact orientation and one crop layer of a stack.
//!
//! Crop actions plan against the crop layer's own input stage, which is the stage produced by the
//! layers before it, and commit a payload that [`CropPayload::output_rect`] has accepted. Exact
//! transforms compose orientation and carry the crop through it. Planning is pure geometry over
//! immutable stages: it never rasterizes and never samples a pixel. Only the module's one query,
//! which suggests a straightening angle ([`level`]), reads the picture.
use super::geometry::{BoxRect, CropPayload, CropStage, MAX_ANGLE, MIN_ANGLE};
use super::level;
use super::transform::{self, ORIENTATION_EFFECT, TRANSFORM_ACTION};
#[cfg(test)]
use crate::ErrorKind;
use crate::{
    EFFECT_FORMAT, Error, Layer, Orientation,
    modules::{
        ActionDescriptor, ActionInput, ActionPlan, Availability, CanvasInteraction,
        EffectDescriptor, EffectStage, ExactGeometry, LayerReport, LayerUpdate, ModuleDescriptor,
        NewLayer, ParameterDescriptor, Processing, Resample, ResetAction, Stage, StageContext,
        ToolModule, decode_parameters, label_value,
    },
};
use serde::Deserialize;
use serde_json::{Map, Value};

/// The crop module's one geometry effect: straightening and a rectangle over the crop layer's own
/// input stage.
pub const CROP_EFFECT: &str = "luxforge.geometry.crop";

impl Layer {
    /// The one crop layer of a stack, for a stack assembled directly.
    pub fn crop(payload: CropPayload) -> Self {
        Self::new(CROP_EFFECT, crop_value(payload))
    }
}

fn crop_value(payload: CropPayload) -> Value {
    serde_json::to_value(payload).expect("crop payload is serializable")
}

pub(super) const CROP_ACTION: &str = "crop";
pub(super) const CROP_FIT_ACTION: &str = "crop-fit";
pub(super) const CROP_RESET_ACTION: &str = "crop-reset";
/// The crop's order within the geometry stage: after the orientation's default `0`.
const CROP_ORDER: u16 = 10;

/// Keep the current ratio: the existing crop's output ratio, or the input stage's without one.
const FREE: &str = "free";
/// The crop layer's input stage ratio, which already reflects preceding quarter turns.
const ORIGINAL: &str = "original";
/// `aspect-width` over `aspect-height`.
const CUSTOM: &str = "custom";
/// The named presets, as width over height.
const PRESETS: [(&str, f64); 5] = [
    ("1:1", 1.0),
    ("3:2", 1.5),
    ("4:3", 4.0 / 3.0),
    ("5:4", 1.25),
    ("16:9", 16.0 / 9.0),
];

/// The smallest and largest custom ratio side. A ratio is a shape, not a size, so the bounds only
/// keep the quotient finite and usable.
const MIN_ASPECT_SIDE: f64 = 0.001;
const MAX_ASPECT_SIDE: f64 = 100_000.0;

/// What one option of `crop-fit`'s `aspect` enum names. The vocabulary is spelled here once, for
/// the module's own planning and for a client that offers the declared options as ratio presets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CropAspect {
    /// No ratio of its own. `crop-fit` keeps the ratio it finds — the existing crop's output ratio,
    /// or the input stage's without one — and a frame editor offering the options as a ratio lock
    /// reads it as the lock open.
    Free,
    /// The crop layer's input stage ratio, which already reflects preceding quarter turns.
    Original,
    /// `aspect-width` over `aspect-height`, given beside it.
    Custom,
    /// One named `W:H` preset, as width over height.
    Ratio(f64),
}

impl CropAspect {
    /// The option that names no ratio: what a frame editor shows chosen while its ratio is free.
    pub const FREE: &'static str = FREE;
    /// The option whose ratio is given beside it: what a frame editor shows chosen once it locks a
    /// ratio no named option has.
    pub const CUSTOM: &'static str = CUSTOM;

    /// What a declared `aspect` option names, or `None` for one this module does not declare.
    pub fn parse(option: &str) -> Option<Self> {
        match option {
            FREE => Some(Self::Free),
            ORIGINAL => Some(Self::Original),
            CUSTOM => Some(Self::Custom),
            name => PRESETS
                .iter()
                .find(|(preset, _)| *preset == name)
                .map(|(_, ratio)| Self::Ratio(*ratio)),
        }
    }
}

fn aspect_options() -> Vec<String> {
    let mut options = vec![FREE.to_owned(), ORIGINAL.to_owned()];
    options.extend(PRESETS.iter().map(|(name, _)| (*name).to_owned()));
    options.push(CUSTOM.to_owned());
    options
}

fn angle_parameter() -> ParameterDescriptor {
    ParameterDescriptor::number("angle", MIN_ANGLE, MAX_ANGLE)
        .default(0.0)
        .step(0.5)
        .fine_step(0.05)
        .unit("deg")
        .notes("straightening angle, positive turns the image clockwise on screen")
}

fn rectangle_parameter(name: &str, notes: &str) -> ParameterDescriptor {
    ParameterDescriptor::number(name, 0.0, 1.0)
        .required(true)
        .unit("box")
        .notes(notes)
}

fn aspect_side(name: &str) -> ParameterDescriptor {
    ParameterDescriptor::number(name, MIN_ASPECT_SIDE, MAX_ASPECT_SIDE).notes(format!(
        "the {name} of a custom ratio; required with aspect custom and rejected with any other aspect"
    ))
}

fn center_parameter(name: &str) -> ParameterDescriptor {
    ParameterDescriptor::number(name, 0.0, 1.0).unit("box").notes(format!(
        "{name} of the fitted rectangle's center, normalized to the rotated box at angle; both center-x and center-y or neither"
    ))
}

#[derive(Debug)]
pub(crate) struct CropModule {
    descriptor: ModuleDescriptor,
}

impl Default for CropModule {
    fn default() -> Self {
        Self::new()
    }
}

impl CropModule {
    pub(crate) fn new() -> Self {
        Self {
            descriptor: ModuleDescriptor {
                id: "luxforge.crop".into(),
                title: "Crop, transform, straighten".into(),
                toolset: crate::Toolset::Adjustments,
                locked: Some(crate::ModuleLock::new("Every photo's geometry")),
                hint: Some("Frame, rotate, mirror and angle".into()),
                effects: vec![
                    transform::effect(),
                    EffectDescriptor {
                        // Later than the orientation's default order, so the host places every
                        // transform ahead of the crop and the crop's input stage carries them all.
                        order: CROP_ORDER,
                        single: true,
                        ..EffectDescriptor::new(CROP_EFFECT, EffectStage::Geometry)
                    },
                ],
                actions: vec![
                    transform::action(),
                    ActionDescriptor {
                        parameters: vec![
                            angle_parameter(),
                            rectangle_parameter(
                                "x",
                                "left edge, as a fraction of the rotated box width at angle, measured from the box's left edge",
                            ),
                            rectangle_parameter(
                                "y",
                                "top edge, as a fraction of the rotated box height at angle, measured from the box's top edge",
                            ),
                            rectangle_parameter(
                                "width",
                                "width as a fraction of the rotated box width at angle; x + width may not exceed 1",
                            ),
                            rectangle_parameter(
                                "height",
                                "height as a fraction of the rotated box height at angle; y + height may not exceed 1",
                            ),
                        ],
                        ..ActionDescriptor::new(
                            CROP_ACTION,
                            "Crop",
                            "sets the straightening angle and the crop rectangle of the stack's one crop layer, updating it in place or appending it; a rectangle that would need an empty corner is rejected",
                        )
                    },
                    ActionDescriptor {
                        parameters: vec![
                            ParameterDescriptor::enumeration("aspect", aspect_options())
                                .default(FREE)
                                .notes(
                                    "free keeps the existing crop's ratio, or the input stage's \
                                     without a crop; original is the input stage ratio",
                                ),
                            aspect_side("aspect-width"),
                            aspect_side("aspect-height"),
                            angle_parameter(),
                            center_parameter("center-x"),
                            center_parameter("center-y"),
                        ],
                        ..ActionDescriptor::new(
                            CROP_FIT_ACTION,
                            "Fit crop to a ratio",
                            "commits the largest covered rectangle with the chosen ratio about the chosen center",
                        )
                    },
                    ActionDescriptor::new(
                        CROP_RESET_ACTION,
                        "Reset crop",
                        "returns an existing crop layer to the neutral payload; a no-op without one",
                    ),
                ],
                // The section's reset is the same API action the header button calls.
                queries: vec![ActionDescriptor::new(
                    level::SUGGEST_ANGLE,
                    "Suggest a straightening angle",
                    "finds the angle that levels the longest near-horizontal and near-vertical lines of the stage the crop layer receives, within 15 degrees either way. Answers outcome found with the angle crop and crop-fit take, or outcome no-line where no line is long enough, and the renderer that drew the stage as renderer {record, reason}. Commits nothing",
                )],
                controls: transform::controls(),
                reset: Some(ResetAction {
                    action: CROP_RESET_ACTION.into(),
                    preset: Map::new(),
                }),
                canvas: Some(CanvasInteraction::CropFrame {
                    effect: CROP_EFFECT.into(),
                    action: CROP_ACTION.into(),
                    angle: "angle".into(),
                    x: "x".into(),
                    y: "y".into(),
                    width: "width".into(),
                    height: "height".into(),
                    fit_action: CROP_FIT_ACTION.into(),
                    aspect: "aspect".into(),
                    level: Some(level::SUGGEST_ANGLE.into()),
                    title: "Crop".into(),
                    shortcut: Some("R".into()),
                    icon: Some("crop".into()),
                }),
                developer: false,
                collapsed: true,
                layout: crate::ModuleLayout::Stacked,
                availability: Availability::Available,
                ..ModuleDescriptor::default()
            },
        }
    }
}

fn stored(pairs: impl IntoIterator<Item = (&'static str, Value)>) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// The `crop` request: exactly the persisted payload, whose own rule refuses a rectangle that
/// leaves the rotated box.
fn crop_payload(parameters: &Map<String, Value>) -> Result<CropPayload, Error> {
    let payload: CropPayload = decode_parameters(CROP_ACTION, parameters)?;
    payload.validate()?;
    Ok(payload)
}

/// The `crop-fit` fields as the generic check admitted them: each in its declared range, `aspect`
/// one of its declared options, and `aspect` and `angle` defaulted.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct FitFields {
    aspect: String,
    aspect_width: Option<f64>,
    aspect_height: Option<f64>,
    angle: f64,
    center_x: Option<f64>,
    center_y: Option<f64>,
}

/// The `crop-fit` request after the cross-parameter checks that the generic schema cannot express.
#[derive(Clone, Debug, PartialEq)]
struct FitRequest {
    aspect: String,
    kind: CropAspect,
    custom: Option<(f64, f64)>,
    angle: f64,
    center: Option<(f64, f64)>,
}

impl FitRequest {
    fn parse(parameters: &Map<String, Value>) -> Result<Self, Error> {
        let fields: FitFields = decode_parameters(CROP_FIT_ACTION, parameters)?;
        let aspect = fields.aspect;
        let kind = CropAspect::parse(&aspect).ok_or_else(|| {
            Error::validation(format!(
                "invalid parameters for action crop-fit: aspect {aspect}"
            ))
        })?;
        let custom = match (
            kind == CropAspect::Custom,
            fields.aspect_width,
            fields.aspect_height,
        ) {
            (true, Some(width), Some(height)) => Some((width, height)),
            (true, _, _) => {
                return Err(Error::validation(
                    "action crop-fit needs both aspect-width and aspect-height when aspect is custom",
                ));
            }
            (false, None, None) => None,
            (false, _, _) => {
                return Err(Error::validation(format!(
                    "action crop-fit accepts aspect-width and aspect-height only when aspect is custom, not with aspect {aspect}"
                )));
            }
        };
        let center = match (fields.center_x, fields.center_y) {
            (None, None) => None,
            (Some(x), Some(y)) => Some((x, y)),
            _ => {
                return Err(Error::validation(
                    "action crop-fit needs both center-x and center-y or neither",
                ));
            }
        };
        Ok(Self {
            aspect,
            kind,
            custom,
            angle: fields.angle,
            center,
        })
    }

    fn parameters(&self) -> Map<String, Value> {
        let mut parameters = stored([
            ("aspect", Value::from(self.aspect.as_str())),
            ("angle", Value::from(self.angle)),
        ]);
        if let Some((width, height)) = self.custom {
            parameters.insert("aspect-width".into(), Value::from(width));
            parameters.insert("aspect-height".into(), Value::from(height));
        }
        if let Some((x, y)) = self.center {
            parameters.insert("center-x".into(), Value::from(x));
            parameters.insert("center-y".into(), Value::from(y));
        }
        parameters
    }

    /// Width over height for the committed rectangle.
    fn ratio(&self, input: Stage, existing: Option<&CropPayload>) -> Result<f64, Error> {
        let stage_ratio = f64::from(input.width) / f64::from(input.height);
        match self.kind {
            CropAspect::Free => match existing {
                // The existing crop's own output ratio, which its own angle defines.
                Some(payload) => {
                    let rect = payload.output_rect(&input_stage(input, payload.angle))?;
                    Ok(f64::from(rect.width) / f64::from(rect.height))
                }
                None => Ok(stage_ratio),
            },
            CropAspect::Original => Ok(stage_ratio),
            CropAspect::Custom => {
                let (width, height) = self.custom.ok_or_else(|| {
                    Error::validation("aspect custom has no aspect-width and aspect-height")
                })?;
                Ok(width / height)
            }
            CropAspect::Ratio(ratio) => Ok(ratio),
        }
    }
}

fn input_stage(stage: Stage, angle: f64) -> CropStage {
    CropStage {
        width: stage.width,
        height: stage.height,
        angle,
    }
}

fn box_rect(payload: &CropPayload, stage: &CropStage) -> BoxRect {
    let (box_width, box_height) = stage.bounding_box();
    BoxRect {
        x: payload.x * box_width,
        y: payload.y * box_height,
        width: payload.width * box_width,
        height: payload.height * box_height,
    }
}

pub(crate) fn payload(effect_id: &str, format: u32, payload: &Value) -> Result<CropPayload, Error> {
    if effect_id != CROP_EFFECT {
        return Err(Error::unavailable_effect(effect_id, &[]));
    }
    if format != EFFECT_FORMAT {
        return Err(Error::incompatible(format!(
            "unsupported effect format {format}"
        )));
    }
    serde_json::from_value(payload.clone())
        .map_err(|error| Error::validation(format!("invalid crop payload: {error}")))
}

/// The crop of a stage of `from`'s size as a stage of `to`'s size takes it: the same payload where
/// the two are one shape, else the same angle, centre, ratio (stood on end when one stage is upright
/// and the other is not) and share of the picture, trimmed to what the stage covers.
pub(crate) fn transferred(
    crop: &CropPayload,
    from: Stage,
    to: Stage,
) -> Result<CropPayload, Error> {
    let shape = |stage: Stage| f64::from(stage.width) / f64::from(stage.height);
    let (source, target) = (input_stage(from, crop.angle), input_stage(to, crop.angle));
    if (shape(from) / shape(to) - 1.0).abs() < 0.01 && crop.output_rect(&target).is_ok() {
        return Ok(*crop);
    }
    let rect = crop.output_rect(&source)?;
    let mut ratio = f64::from(rect.width) / f64::from(rect.height);
    if (shape(from) > 1.0) != (shape(to) > 1.0) {
        ratio = ratio.recip();
    }
    let (box_width, box_height) = target.bounding_box();
    let area = crop.width * crop.height * box_width * box_height;
    let height = (area / ratio).sqrt();
    let center = (
        (crop.x + crop.width / 2.0) * box_width,
        (crop.y + crop.height / 2.0) * box_height,
    );
    let fitted = target.fit_about_center(BoxRect::from_center(center, height * ratio, height));
    Ok(fitted.normalized(&target))
}

/// Validate coverage on the input stage and choose between updating the existing crop layer,
/// appending one and reporting a no-op. The coverage error is the one the caller sees.
fn commit(
    new: CropPayload,
    stage: &CropStage,
    existing: Option<(&Layer, CropPayload)>,
) -> Result<ActionPlan, Error> {
    new.output_rect(stage)?;
    match existing {
        Some((_, current)) if current == new => Ok(ActionPlan::NoOp),
        Some((layer, _)) => Ok(ActionPlan::Update(LayerUpdate::new(
            layer.id.clone(),
            crop_value(new),
        ))),
        None if new.is_neutral() => Ok(ActionPlan::NoOp),
        None => Ok(ActionPlan::Commit(NewLayer::new(
            CROP_EFFECT,
            crop_value(new),
        ))),
    }
}

impl ToolModule for CropModule {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.descriptor
    }

    fn parse(
        &self,
        action_id: &str,
        parameters: &Map<String, Value>,
    ) -> Result<ActionInput, Error> {
        let parameters = match action_id {
            TRANSFORM_ACTION => return transform::parse(action_id, parameters),
            CROP_ACTION => {
                let payload = crop_payload(parameters)?;
                stored([
                    ("angle", Value::from(payload.angle)),
                    ("x", Value::from(payload.x)),
                    ("y", Value::from(payload.y)),
                    ("width", Value::from(payload.width)),
                    ("height", Value::from(payload.height)),
                ])
            }
            CROP_FIT_ACTION => FitRequest::parse(parameters)?.parameters(),
            CROP_RESET_ACTION => Map::new(),
            _ => return Err(Error::validation(format!("unknown action {action_id}"))),
        };
        Ok(ActionInput {
            action_id: action_id.to_owned(),
            parameters,
        })
    }

    fn plan(&self, input: &ActionInput, context: &StageContext<'_>) -> Result<ActionPlan, Error> {
        if transform::is_action(&input.action_id) {
            return transform::plan(input, context);
        }
        // The stack's one crop layer. Two of them would each claim their own input stage, so the
        // host refuses to guess which one an action addresses.
        let located = context.own_layer(CROP_EFFECT)?;
        // A crop layer acts on the stage the layers before it produce, not on the final stage.
        let (stage, existing) = match located {
            Some((index, layer)) => (
                context.stage_before(index)?,
                Some((
                    layer,
                    payload(&layer.effect_id, layer.effect_format, &layer.payload)?,
                )),
            ),
            None => (context.stage()?, None),
        };
        let current = existing.as_ref().map(|(_, payload)| payload);
        match input.action_id.as_str() {
            CROP_ACTION => {
                let new = crop_payload(&input.parameters)?;
                commit(new, &input_stage(stage, new.angle), existing)
            }
            CROP_FIT_ACTION => {
                let request = FitRequest::parse(&input.parameters)?;
                let ratio = request.ratio(stage, current)?;
                let target = input_stage(stage, request.angle);
                let (box_width, box_height) = target.bounding_box();
                let center = match (request.center, current) {
                    (Some((x, y)), _) => (x * box_width, y * box_height),
                    // The existing crop's center addresses one input point; keep that point.
                    (None, Some(payload)) => {
                        let reference = input_stage(stage, payload.angle);
                        let (x, y) = box_rect(payload, &reference).center();
                        let (u, v) = reference.to_input(x, y);
                        target.to_box(u, v)
                    }
                    (None, None) => (box_width / 2.0, box_height / 2.0),
                };
                // Larger than any rectangle that fits, so fitting clamps it down to the largest
                // covered rectangle of this ratio about this center.
                let extent = 2.0 * (box_width + box_height);
                let fitted =
                    target.fit_about_center(BoxRect::from_center(center, ratio * extent, extent));
                commit(fitted.normalized(&target), &target, existing)
            }
            CROP_RESET_ACTION => match existing {
                Some((_, current)) if current.is_neutral() => Ok(ActionPlan::NoOp),
                Some((layer, _)) => Ok(ActionPlan::Update(LayerUpdate::new(
                    layer.id.clone(),
                    crop_value(CropPayload::NEUTRAL),
                ))),
                None => Ok(ActionPlan::NoOp),
            },
            action_id => Err(Error::validation(format!("unknown action {action_id}"))),
        }
    }

    fn query(
        &self,
        query_id: &str,
        _parameters: &Map<String, Value>,
        context: &StageContext<'_>,
    ) -> Result<Value, Error> {
        match query_id {
            level::SUGGEST_ANGLE => level::query(context),
            _ => Err(Error::validation(format!("unknown query {query_id}"))),
        }
    }

    fn validate_payload(&self, effect_id: &str, format: u32, value: &Value) -> Result<(), Error> {
        if effect_id == ORIENTATION_EFFECT {
            return transform::validate_payload(effect_id, format, value);
        }
        payload(effect_id, format, value)?.validate()
    }

    /// `Whole image`, or the frame's size and angle; the frame this layer holds, named exactly as
    /// the `crop` action's parameters are, so a client can seed its controls from the displayed
    /// entry without parsing the payload itself; and neutral for the whole image, unstraightened,
    /// the payload `crop-reset` writes.
    fn describe(&self, effect_id: &str, format: u32, value: &Value) -> Result<LayerReport, Error> {
        if effect_id == ORIENTATION_EFFECT {
            return transform::describe(effect_id, format, value);
        }
        let crop = payload(effect_id, format, value)?;
        crop.validate()?;
        let neutral = crop.is_neutral();
        let summary = if neutral {
            "Whole image".into()
        } else {
            let percent = |fraction: f64| (fraction * 100.0).round();
            let angle = crop.angle;
            let straightened = if angle == 0.0 {
                String::new()
            } else {
                format!(" at {angle}°")
            };
            format!(
                "{}% × {}%{straightened}",
                percent(crop.width),
                percent(crop.height)
            )
        };
        Ok(LayerReport {
            summary,
            values: stored([
                ("angle", Value::from(crop.angle)),
                ("x", Value::from(crop.x)),
                ("y", Value::from(crop.y)),
                ("width", Value::from(crop.width)),
                ("height", Value::from(crop.height)),
            ]),
            neutral,
        })
    }

    /// `Crop 7.5°` for a frame, by its angle, and `Crop 16:9` for a fit, by its aspect option.
    fn label(&self, action: &ActionDescriptor, input: &ActionInput) -> String {
        if transform::is_action(&input.action_id) {
            return transform::label(action, input);
        }
        let named = match input.action_id.as_str() {
            CROP_ACTION => input
                .parameters
                .get("angle")
                .map(|angle| match angle.as_f64() {
                    // A dragged angle is exact in the recipe and two decimals in its label.
                    Some(degrees) => match (degrees * 100.0).round() / 100.0 {
                        0.0 => "Crop".to_owned(),
                        rounded => format!("Crop {rounded}°"),
                    },
                    None => format!("Crop {}°", label_value(angle)),
                }),
            CROP_FIT_ACTION => input
                .parameters
                .get("aspect")
                .map(|aspect| format!("Crop {}", label_value(aspect))),
            _ => None,
        };
        named.unwrap_or_else(|| action.title.clone())
    }

    /// The frame selecting the same content in the turned stage ([`CropPayload::carried`]), or
    /// `None` when that is the frame already, as a whole-image crop is.
    fn carry(
        &self,
        effect_id: &str,
        format: u32,
        value: &Value,
        input: Stage,
        orientation: Orientation,
    ) -> Result<Option<Value>, Error> {
        if effect_id == ORIENTATION_EFFECT {
            return Ok(None);
        }
        let stored = payload(effect_id, format, value)?;
        let carried = stored.carried((input.width, input.height), orientation)?;
        Ok((carried != stored).then(|| crop_value(carried)))
    }

    fn compile(
        &self,
        effect_id: &str,
        format: u32,
        value: &Value,
        at: crate::CompileStage,
    ) -> Result<Processing, Error> {
        if effect_id == ORIENTATION_EFFECT {
            return transform::compile(effect_id, format, value, at);
        }
        let stage = at.stage;
        let payload = payload(effect_id, format, value)?;
        let crop_stage = input_stage(stage, payload.angle);
        // Coverage is validated again here, so a payload saved against a different stage fails
        // explicitly instead of rendering empty corners. A sub-pixel miss is the re-rounding of a
        // fitted rectangle at another scale, which is what a display proxy asks for, and is
        // shrunk back in rather than refused.
        let rect = payload.output_rect_covered(&crop_stage)?;
        if payload.angle == 0.0 {
            // The box is the input stage and the mapping is an integer translation.
            return Ok(Processing::ExactGeometry(ExactGeometry::crop(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
            )));
        }
        Ok(Processing::Resample(Resample {
            map: crate::modules::Mapping::Affine(
                crop_stage.inverse_map((rect.x as f64, rect.y as f64)),
            ),
            output_width: rect.width,
            output_height: rect.height,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BASIC_EFFECT,
        modules::{ParameterKind, check_parameters},
    };
    use serde_json::json;

    const INPUT: Stage = Stage {
        width: 480,
        height: 320,
    };
    /// A final stage that is not the crop layer's input stage, so a plan that read the final stage
    /// instead of `stage_before` would produce different numbers.
    const FINAL: Stage = Stage {
        width: 200,
        height: 100,
    };

    fn planned(action: &str, parameters: Value, layers: &[Layer]) -> Result<ActionPlan, Error> {
        let module = CropModule::new();
        let declared = module
            .descriptor()
            .action(action)
            .expect("a declared action");
        let checked = check_parameters(declared, &parameters)?;
        let input = module.parse(action, &checked)?;
        module.plan(
            &input,
            &StageContext {
                layers,
                registry: &crate::ModuleRegistry::builtin(),
                target: None,
                kind: crate::SourceTag::Jpeg,
                masks: &[],
                questions: &CropInput(layers.len()),
            },
        )
    }

    /// The crop layer, which is in a stack of this many layers, receives [`INPUT`], and a stack of
    /// layers produces [`FINAL`]; planning a crop never samples a pixel.
    struct CropInput(usize);

    impl crate::modules::StageQuestions for CropInput {
        fn stage_before(&self, index: usize) -> Result<Stage, Error> {
            match index {
                0 if self.0 == 0 => Ok(INPUT),
                index if index == self.0 => Ok(FINAL),
                index => {
                    assert!(index < self.0, "the crop layer is in the stack");
                    Ok(INPUT)
                }
            }
        }
        fn sample_before(&self, _: usize, _: u32, _: u32) -> Result<Option<[u8; 4]>, Error> {
            panic!("planning a crop never samples a pixel")
        }
    }

    fn crop_layer(payload: CropPayload) -> Layer {
        Layer::crop(payload)
    }

    fn committed(plan: ActionPlan) -> CropPayload {
        let payload = match plan {
            ActionPlan::Commit(layer) => {
                assert_eq!(layer.effect_id, CROP_EFFECT);
                layer.payload
            }
            ActionPlan::Update(update) => update.payload,
            ActionPlan::NoOp => panic!("expected a committed layer, not a no-op"),
            ActionPlan::Compose(_) => panic!("expected a committed layer, not a composite"),
            ActionPlan::Edits(_) => panic!("expected a committed layer, not several edits"),
        };
        serde_json::from_value(payload).expect("a crop payload")
    }

    fn close(actual: f64, expected: f64, what: &str) {
        assert!(
            (actual - expected).abs() <= 1e-6,
            "{what}: {actual} is not {expected}"
        );
    }

    #[test]
    fn the_descriptor_validates_and_declares_the_shape_the_desktop_codes_against() {
        let module = CropModule::new();
        let descriptor = module.descriptor();
        descriptor.validate().expect("a valid crop descriptor");
        assert_eq!(descriptor.id, "luxforge.crop");
        assert_eq!(descriptor.title, "Crop, transform, straighten");
        assert!(descriptor.collapsed, "the section starts collapsed");
        assert_eq!(
            descriptor
                .actions
                .iter()
                .map(|action| action.id.as_str())
                .collect::<Vec<_>>(),
            [
                TRANSFORM_ACTION,
                CROP_ACTION,
                CROP_FIT_ACTION,
                CROP_RESET_ACTION
            ]
        );
        let crop = descriptor.action(CROP_ACTION).expect("the crop action");
        for name in ["x", "y", "width", "height"] {
            let parameter = crop.parameter(name).expect(name);
            assert!(parameter.required, "{name} is required");
            assert_eq!(parameter.default, None, "{name} has no default");
            assert_eq!(parameter.unit.as_deref(), Some("box"));
            assert_eq!(parameter.kind, ParameterKind::Number { min: 0.0, max: 1.0 });
        }
        let angle = crop.parameter("angle").expect("angle");
        assert!(!angle.required);
        assert_eq!(angle.default, Some(Value::from(0.0)));
        assert_eq!(angle.unit.as_deref(), Some("deg"));
        // The steps a stepper and an agent move the angle by: the ±0.5° buttons and the rail's,
        // and an Option nudge's, 0.05°.
        assert_eq!((angle.step, angle.fine_step), (Some(0.5), Some(0.05)));
        assert_eq!(
            angle.kind,
            ParameterKind::Number {
                min: -45.0,
                max: 45.0
            }
        );
        let fit = descriptor
            .action(CROP_FIT_ACTION)
            .expect("the crop-fit action");
        assert_eq!(
            fit.parameter("aspect").expect("aspect").kind,
            ParameterKind::Enum {
                options: vec![
                    "free".into(),
                    "original".into(),
                    "1:1".into(),
                    "3:2".into(),
                    "4:3".into(),
                    "5:4".into(),
                    "16:9".into(),
                    "custom".into(),
                ]
            }
        );
        assert!(
            descriptor
                .action(CROP_RESET_ACTION)
                .expect("the reset action")
                .parameters
                .is_empty()
        );
        assert_eq!(
            descriptor.canvas,
            Some(CanvasInteraction::CropFrame {
                effect: CROP_EFFECT.into(),
                action: "crop".into(),
                angle: "angle".into(),
                x: "x".into(),
                y: "y".into(),
                width: "width".into(),
                height: "height".into(),
                fit_action: "crop-fit".into(),
                aspect: "aspect".into(),
                level: Some("suggest-angle".into()),
                title: "Crop".into(),
                shortcut: Some("R".into()),
                icon: Some("crop".into()),
            })
        );
        // Reset crop remains the header reset, separate from exact orientation.
        assert_eq!(
            descriptor.reset,
            Some(ResetAction {
                action: "crop-reset".into(),
                preset: Map::new(),
            })
        );
        assert_eq!(
            descriptor.hint.as_deref(),
            Some("Frame, rotate, mirror and angle")
        );
        assert!(!descriptor.developer);
    }

    #[test]
    fn a_crop_layer_describes_its_frame_angle_and_neutral_state() {
        let module = CropModule::new();
        let described = |payload: CropPayload| {
            module
                .describe(
                    CROP_EFFECT,
                    EFFECT_FORMAT,
                    &serde_json::to_value(payload).unwrap(),
                )
                .expect("a stored crop payload")
                .summary
        };
        assert_eq!(described(CropPayload::NEUTRAL), "Whole image");
        assert_eq!(
            described(CropPayload {
                angle: 0.0,
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5,
            }),
            "50% × 50%"
        );
        assert_eq!(
            described(CropPayload {
                angle: 3.5,
                x: 0.1,
                y: 0.1,
                width: 0.605,
                height: 0.8,
            }),
            "61% × 80% at 3.5°"
        );
        assert_eq!(
            module
                .describe(
                    BASIC_EFFECT,
                    crate::current_effect_format(crate::BASIC_EFFECT),
                    &json!({})
                )
                .unwrap_err()
                .kind,
            ErrorKind::Incompatible
        );
    }

    #[test]
    fn parsing_normalizes_every_action_into_its_durable_identity_and_parameters() {
        let module = CropModule::new();
        let parsed = |action: &str, parameters: Value| -> Result<ActionInput, Error> {
            let declared = module.descriptor().action(action).expect("declared");
            module.parse(action, &check_parameters(declared, &parameters)?)
        };
        let crop = parsed(
            CROP_ACTION,
            json!({"x":0.0,"y":0.25,"width":0.5,"height":0.5}),
        )
        .unwrap();
        assert_eq!(crop.action_id, "crop");
        assert_eq!(
            Value::Object(crop.parameters),
            json!({"angle":0.0,"x":0.0,"y":0.25,"width":0.5,"height":0.5}),
            "the declared angle default is stored with the rectangle"
        );
        let fit = parsed(CROP_FIT_ACTION, json!({})).unwrap();
        assert_eq!(fit.action_id, "crop-fit");
        assert_eq!(
            Value::Object(fit.parameters),
            json!({"aspect":"free","angle":0.0})
        );
        let custom = parsed(
            CROP_FIT_ACTION,
            json!({"aspect":"custom","aspect-width":5,"aspect-height":4,"angle":-7.5,"center-x":0.4,"center-y":0.6}),
        )
        .unwrap();
        assert_eq!(
            Value::Object(custom.parameters),
            json!({"aspect":"custom","angle":-7.5,"aspect-width":5.0,"aspect-height":4.0,"center-x":0.4,"center-y":0.6})
        );
        let reset = parsed(CROP_RESET_ACTION, json!({})).unwrap();
        assert_eq!(reset.action_id, "crop-reset");
        assert_eq!(Value::Object(reset.parameters), json!({}));
        assert_eq!(
            module
                .parse("crop-something", &Map::new())
                .unwrap_err()
                .detail,
            "unknown action crop-something"
        );
    }

    /// Every declared `aspect` option names exactly one thing, and nothing else is an option: the
    /// module plans with these and a client builds its ratio presets from the same reading.
    #[test]
    fn every_declared_aspect_option_reads_as_one_aspect() {
        assert_eq!(
            aspect_options()
                .iter()
                .map(|option| CropAspect::parse(option))
                .collect::<Vec<_>>(),
            [
                Some(CropAspect::Free),
                Some(CropAspect::Original),
                Some(CropAspect::Ratio(1.0)),
                Some(CropAspect::Ratio(1.5)),
                Some(CropAspect::Ratio(4.0 / 3.0)),
                Some(CropAspect::Ratio(1.25)),
                Some(CropAspect::Ratio(16.0 / 9.0)),
                Some(CropAspect::Custom),
            ]
        );
        assert_eq!(CropAspect::parse(CropAspect::FREE), Some(CropAspect::Free));
        for undeclared in ["wide", "7:5", " 3:2", "0:3", ""] {
            assert_eq!(CropAspect::parse(undeclared), None, "{undeclared:?}");
        }
    }

    #[test]
    fn cross_parameter_rules_the_schema_cannot_express_are_rejected() {
        for (case, parameters, fragment) in [
            (
                "custom without dimensions",
                json!({"aspect":"custom"}),
                "needs both aspect-width and aspect-height when aspect is custom",
            ),
            (
                "custom with one dimension",
                json!({"aspect":"custom","aspect-width":3}),
                "needs both aspect-width and aspect-height when aspect is custom",
            ),
            (
                "dimensions without custom",
                json!({"aspect":"3:2","aspect-width":3,"aspect-height":2}),
                "only when aspect is custom, not with aspect 3:2",
            ),
            (
                "dimensions with the default aspect",
                json!({"aspect-width":3,"aspect-height":2}),
                "only when aspect is custom, not with aspect free",
            ),
            (
                "one center coordinate",
                json!({"center-x":0.5}),
                "needs both center-x and center-y or neither",
            ),
            (
                "the other center coordinate",
                json!({"center-y":0.5}),
                "needs both center-x and center-y or neither",
            ),
        ] {
            let error = planned(CROP_FIT_ACTION, parameters, &[]).expect_err(case);
            assert_eq!(error.kind, ErrorKind::Validation, "{case}");
            assert!(error.detail.contains(fragment), "{case}: {error}");
        }
    }

    #[test]
    fn a_crop_appends_updates_in_place_and_reports_both_no_ops() {
        let neutral = planned(CROP_ACTION, json!({"x":0,"y":0,"width":1,"height":1}), &[]).unwrap();
        assert_eq!(neutral, ActionPlan::NoOp, "a neutral crop adds no layer");

        let half = json!({"x":0.25,"y":0.25,"width":0.5,"height":0.5});
        let payload = committed(planned(CROP_ACTION, half.clone(), &[]).unwrap());
        assert_eq!(
            payload,
            CropPayload {
                angle: 0.0,
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5
            }
        );

        let existing = crop_layer(payload);
        let layers = [existing.clone(), Layer::new(BASIC_EFFECT, json!({}))];
        assert_eq!(
            planned(CROP_ACTION, half, &layers).unwrap(),
            ActionPlan::NoOp,
            "the saved payload again is a no-op"
        );
        let plan = planned(
            CROP_ACTION,
            json!({"x":0.1,"y":0.1,"width":0.5,"height":0.5}),
            &layers,
        )
        .unwrap();
        match plan {
            ActionPlan::Update(layer) => assert_eq!(
                layer.id, existing.id,
                "an update keeps the crop layer's identity"
            ),
            other => panic!("expected an update, got {other:?}"),
        }
    }

    #[test]
    fn a_rectangle_that_would_need_an_empty_corner_is_rejected_by_name() {
        // At 45 degrees on a 480x320 stage the whole box is far larger than the rotated source.
        let error = planned(
            CROP_ACTION,
            json!({"angle":45,"x":0,"y":0,"width":1,"height":1}),
            &[],
        )
        .expect_err("the box corners are empty at 45 degrees");
        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(
            error.detail.starts_with("crop top-left corner maps to ("),
            "{error}"
        );
        assert!(
            error.detail.contains("outside the 480x320 input stage"),
            "{error}"
        );
    }

    #[test]
    fn more_than_one_crop_layer_is_refused_rather_than_guessed() {
        // The crop declares a single-layer effect, so the whole-stack compile refuses the same
        // stack with the same words before any plan sees it.
        assert!(crate::ModuleRegistry::builtin().effect_single(CROP_EFFECT));
        let layers = [
            crop_layer(CropPayload::NEUTRAL),
            crop_layer(CropPayload::NEUTRAL),
        ];
        for action in [CROP_ACTION, CROP_FIT_ACTION, CROP_RESET_ACTION] {
            let parameters = if action == CROP_ACTION {
                json!({"x":0,"y":0,"width":0.5,"height":0.5})
            } else {
                json!({})
            };
            let error = planned(action, parameters, &layers).expect_err(action);
            assert_eq!(error.kind, ErrorKind::Validation, "{action}");
            assert_eq!(
                error.detail, "ambiguous Crop, transform, straighten layers",
                "{action}"
            );
        }
    }

    #[test]
    fn crop_fit_commits_the_largest_covered_rectangle_of_the_requested_ratio() {
        let square = committed(planned(CROP_FIT_ACTION, json!({"aspect":"1:1"}), &[]).unwrap());
        let rect = square
            .output_rect(&input_stage(INPUT, 0.0))
            .expect("a covered square");
        assert_eq!((rect.width, rect.height), (320, 320));
        assert_eq!((rect.x, rect.y), (80, 0), "centred on the input stage");

        let wide = committed(planned(CROP_FIT_ACTION, json!({"aspect":"16:9"}), &[]).unwrap());
        let rect = wide.output_rect(&input_stage(INPUT, 0.0)).unwrap();
        assert_eq!((rect.width, rect.height), (480, 270));

        let custom = committed(
            planned(
                CROP_FIT_ACTION,
                json!({"aspect":"custom","aspect-width":2,"aspect-height":1}),
                &[],
            )
            .unwrap(),
        );
        let rect = custom.output_rect(&input_stage(INPUT, 0.0)).unwrap();
        assert_eq!((rect.width, rect.height), (480, 240));

        // Free and original both mean the whole 3:2 stage without a crop, which is neutral, so
        // there is nothing to append.
        for aspect in [FREE, ORIGINAL] {
            assert_eq!(
                planned(CROP_FIT_ACTION, json!({ "aspect": aspect }), &[]).unwrap(),
                ActionPlan::NoOp,
                "{aspect}"
            );
        }
    }

    #[test]
    fn crop_fit_keeps_the_existing_center_ratio_and_honours_an_explicit_center() {
        // A 60x80 rectangle at (240, 80): 3:4, centred at (270, 120) and far from maximal.
        let existing = CropPayload {
            angle: 0.0,
            x: 0.5,
            y: 0.25,
            width: 0.125,
            height: 0.25,
        };
        let layer = crop_layer(existing);
        let layers = [layer.clone()];
        // free grows it about its own center, keeping its 3:4 ratio.
        let kept = committed(planned(CROP_FIT_ACTION, json!({"aspect":"free"}), &layers).unwrap());
        let rect = kept.output_rect(&input_stage(INPUT, 0.0)).unwrap();
        assert_eq!((rect.width, rect.height), (180, 240), "the largest 3:4");
        assert_eq!(
            (
                rect.x + i64::from(rect.width) / 2,
                rect.y + i64::from(rect.height) / 2
            ),
            (270, 120),
            "the existing center is kept"
        );
        // Fitting again is idempotent: the rectangle is already the largest of its ratio here.
        assert_eq!(
            planned(
                CROP_FIT_ACTION,
                json!({"aspect":"free"}),
                &[crop_layer(kept)]
            )
            .unwrap(),
            ActionPlan::NoOp
        );

        // An explicit center is normalized to the rotated box, which at angle 0 is the stage.
        let placed = committed(
            planned(
                CROP_FIT_ACTION,
                json!({"aspect":"1:1","center-x":0.25,"center-y":0.5}),
                &layers,
            )
            .unwrap(),
        );
        let rect = placed.output_rect(&input_stage(INPUT, 0.0)).unwrap();
        assert_eq!(rect.width, rect.height);
        assert_eq!(
            (
                rect.x + i64::from(rect.width) / 2,
                rect.y + i64::from(rect.height) / 2
            ),
            (120, 160)
        );
    }

    #[test]
    fn crop_fit_at_an_angle_stays_covered_and_updates_the_existing_layer() {
        let layers = [crop_layer(CropPayload::NEUTRAL)];
        let plan = planned(
            CROP_FIT_ACTION,
            json!({"aspect":"16:9","angle":10}),
            &layers,
        )
        .unwrap();
        let payload = match &plan {
            ActionPlan::Update(layer) => {
                assert_eq!(layer.id, layers[0].id, "the crop layer keeps its identity");
                serde_json::from_value::<CropPayload>(layer.payload.clone()).unwrap()
            }
            other => panic!("expected an update, got {other:?}"),
        };
        close(payload.angle, 10.0, "the requested angle");
        let stage = input_stage(INPUT, 10.0);
        let rect = payload
            .output_rect(&stage)
            .expect("a fitted rectangle is always covered");
        // Whole-pixel extents cannot hold an irrational ratio exactly; one pixel is the bound.
        let ratio = f64::from(rect.width) / f64::from(rect.height);
        assert!(
            (ratio - 16.0 / 9.0).abs() <= 2.0 / f64::from(rect.height),
            "the fitted ratio: {ratio} is not 16:9 within a pixel of {rect:?}"
        );
        assert!(
            rect.width < 480 && rect.height < 320,
            "straightening trims the frame: {rect:?}"
        );
        // Fitting the same request again keeps the frame. Snapping the first rectangle to whole box
        // pixels moves its center by up to half a pixel on each axis, and the second fit is the
        // largest rectangle about that moved center, so the extents change by a pixel per side at
        // most. It is stable, not cumulative: refitting does not walk the frame away.
        let again = committed(
            planned(
                CROP_FIT_ACTION,
                json!({"aspect":"16:9","angle":10}),
                &[crop_layer(payload)],
            )
            .unwrap(),
        );
        let refitted = again
            .output_rect(&stage)
            .expect("a refitted rectangle is always covered");
        assert!(
            refitted.width.abs_diff(rect.width) <= 3 && refitted.height.abs_diff(rect.height) <= 3,
            "refitting did not keep the frame: {refitted:?} against {rect:?}"
        );
    }

    #[test]
    fn crop_reset_returns_an_existing_layer_to_neutral_and_is_a_no_op_otherwise() {
        assert_eq!(
            planned(CROP_RESET_ACTION, json!({}), &[]).unwrap(),
            ActionPlan::NoOp,
            "no crop layer, nothing to reset"
        );
        assert_eq!(
            planned(
                CROP_RESET_ACTION,
                json!({}),
                &[crop_layer(CropPayload::NEUTRAL)]
            )
            .unwrap(),
            ActionPlan::NoOp,
            "an already neutral crop layer"
        );
        let layer = crop_layer(CropPayload {
            angle: 3.0,
            x: 0.1,
            y: 0.1,
            width: 0.5,
            height: 0.5,
        });
        match planned(CROP_RESET_ACTION, json!({}), std::slice::from_ref(&layer)).unwrap() {
            ActionPlan::Update(updated) => {
                assert_eq!(updated.id, layer.id);
                assert_eq!(
                    serde_json::from_value::<CropPayload>(updated.payload).unwrap(),
                    CropPayload::NEUTRAL
                );
            }
            other => panic!("expected an update, got {other:?}"),
        }
    }

    #[test]
    fn a_payload_is_validated_and_compiled_against_its_own_stage() {
        let module = CropModule::new();
        let payload = json!({"angle":0.0,"x":0.25,"y":0.0,"width":0.5,"height":1.0});
        assert!(
            module
                .validate_payload(CROP_EFFECT, EFFECT_FORMAT, &payload)
                .is_ok()
        );
        for (case, effect, format, kind) in [
            (
                "wrong effect",
                BASIC_EFFECT,
                crate::current_effect_format(crate::BASIC_EFFECT),
                ErrorKind::Incompatible,
            ),
            ("wrong format", CROP_EFFECT, 99, ErrorKind::Incompatible),
        ] {
            assert_eq!(
                module
                    .validate_payload(effect, format, &payload)
                    .unwrap_err()
                    .kind,
                kind,
                "{case}"
            );
        }
        assert_eq!(
            module
                .validate_payload(
                    CROP_EFFECT,
                    EFFECT_FORMAT,
                    &json!({"angle":0.0,"x":0.0,"y":0.0,"width":1.0,"height":1.0,"extra":1})
                )
                .unwrap_err()
                .kind,
            ErrorKind::Validation,
            "unknown fields are denied"
        );

        // Angle zero is an exact integer copy of the source rectangle.
        assert_eq!(
            module
                .compile(
                    CROP_EFFECT,
                    EFFECT_FORMAT,
                    &payload,
                    crate::CompileStage::exact(INPUT)
                )
                .unwrap(),
            Processing::ExactGeometry(ExactGeometry::crop(120, 0, 240, 320))
        );
        // Any other angle is a resample whose inverse maps output centers back into the input.
        let angled = json!({"angle":10.0,"x":0.2,"y":0.2,"width":0.4,"height":0.4});
        let stage = input_stage(INPUT, 10.0);
        let rect = serde_json::from_value::<CropPayload>(angled.clone())
            .unwrap()
            .output_rect(&stage)
            .unwrap();
        match module
            .compile(
                CROP_EFFECT,
                EFFECT_FORMAT,
                &angled,
                crate::CompileStage::exact(INPUT),
            )
            .unwrap()
        {
            Processing::Resample(resample) => {
                assert_eq!(
                    (resample.output_width, resample.output_height),
                    (rect.width, rect.height)
                );
                assert_eq!(
                    match resample.map {
                        crate::modules::Mapping::Affine(m) => m,
                        _ => unreachable!(),
                    },
                    stage.inverse_map((rect.x as f64, rect.y as f64))
                );
            }
            other => panic!("expected a resample, got {other:?}"),
        }
        // A payload saved for a different stage fails explicitly rather than reading empty corners.
        let error = module
            .compile(
                CROP_EFFECT,
                EFFECT_FORMAT,
                &json!({"angle":45.0,"x":0.0,"y":0.0,"width":1.0,"height":1.0}),
                crate::CompileStage::exact(INPUT),
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Validation);
        assert!(error.detail.contains("corner maps to"), "{error}");
    }

    #[test]
    fn a_crop_layer_plans_against_its_own_input_stage_not_the_final_one() {
        // The stack is a small crop followed by a transform, so the final stage (`FINAL`, 200x100,
        // ratio 2) is not the crop layer's own input stage (480x320, ratio 1.5). Fitting to
        // `original` must use the crop layer's own input stage.
        assert_ne!(
            f64::from(FINAL.width) / f64::from(FINAL.height),
            f64::from(INPUT.width) / f64::from(INPUT.height),
            "the final stage would have produced a different ratio"
        );
        let layers = [
            crop_layer(CropPayload {
                angle: 0.0,
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5,
            }),
            Layer::orientation(Orientation {
                mirror: false,
                turns: 1,
            }),
        ];
        let payload =
            committed(planned(CROP_FIT_ACTION, json!({"aspect":"original"}), &layers).unwrap());
        let rect = payload
            .output_rect(&input_stage(INPUT, 0.0))
            .expect("covered on the crop layer's own input stage");
        let ratio = f64::from(rect.width) / f64::from(rect.height);
        assert!(
            (ratio - 1.5).abs() <= 2.0 / f64::from(rect.height),
            "original is the crop layer's own 480x320 input stage ratio, not {ratio} from {rect:?}"
        );
    }

    /// The crop's answer to the carry hook is `CropPayload::carried`, stored as the layer's payload:
    /// the frame that selects the same content in the turned stage, and no answer where that is the
    /// frame already; a payload of another effect is refused, not carried.
    #[test]
    fn the_crop_carries_its_frame_through_an_orientation() {
        let module = CropModule::new();
        let stored = CropPayload {
            angle: 0.0,
            x: 0.25,
            y: 0.125,
            width: 0.5,
            height: 0.5,
        };
        let turned = Orientation {
            mirror: false,
            turns: 1,
        };
        let carried = module
            .carry(
                CROP_EFFECT,
                EFFECT_FORMAT,
                &crop_value(stored),
                INPUT,
                turned,
            )
            .unwrap()
            .expect("a framed crop moves with the turn");
        assert_eq!(
            carried,
            crop_value(stored.carried((INPUT.width, INPUT.height), turned).unwrap())
        );
        assert_ne!(carried, crop_value(stored));
        assert_eq!(
            module
                .carry(
                    CROP_EFFECT,
                    EFFECT_FORMAT,
                    &crop_value(CropPayload::NEUTRAL),
                    INPUT,
                    turned,
                )
                .unwrap(),
            None,
            "a whole-image crop is orientation-invariant"
        );
        assert!(
            module
                .carry(
                    BASIC_EFFECT,
                    crate::current_effect_format(crate::BASIC_EFFECT),
                    &json!({}),
                    INPUT,
                    turned
                )
                .is_err()
        );
    }
}
