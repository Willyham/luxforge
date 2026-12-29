//! The Tone curve module: one colour-stage layer holding a monotone point curve over the
//! photograph's encoded luminance, edited by one field-patch action (`docs/design/tone-curve.md`).
//!
//! Beside the luminance curve it holds one curve for each of red, green and blue, applied after it, and the
//! region sliders, whose curve ([`region::Regions`]) runs ahead of it.
//!
//! This is a field-patch module ([`super::field_patch`]): the payload is a JSON object whose keys,
//! `luminance`, `red`, `green` and `blue`, hold the points the host's `curve` kind has checked, a
//! missing key is the identity `[[0, 0], [1, 1]]`, and the canonical neutral payload is `{}`. The module owns exactly
//! one layer of `luxforge.curve.tone`, declared order 5 so the layer always lands after the Basic
//! layer and before the colour mixer's in the colour run. The interpolant and the two pointwise units
//! are [`unit::Interpolant`], [`unit::ToneCurve`] and [`channels::ChannelCurves`]; this file owns the field table, the
//! compilation into that unit and the curve control's sample query.
mod channels;
mod region;
mod target;
mod unit;

/// The channel curves' GPU program, which [`super::GPU_PROGRAMS`] lists.
pub(crate) use channels::PROGRAM as CHANNEL_CURVES_PROGRAM;
/// The Tone curve unit's GPU program, which [`super::GPU_PROGRAMS`] lists.
pub(crate) use unit::PROGRAM as TONE_CURVE_PROGRAM;

use super::{
    ActionDescriptor, ColorOperation, CompileStage, Control, CurveBackground, CurveChannel,
    CurveRegions, EffectStage, ParameterDescriptor, PointwiseColor, Processing, StageContext,
    field_patch::{Field, FieldPatch, FieldPatchModule, Group, Spec, Values},
};
use crate::Error;
use channels::ChannelCurves;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use unit::ToneCurve;
/// The interpolant the RAW look's tone unit builds its knots from, with the look's tails.
pub(super) use unit::{Interpolant, Tails, saturating_f32};

/// The Tone curve's one pointwise unit: a monotone point curve over encoded luminance, declared
/// order 5 so a curve layer follows the Basic layer and precedes the colour mixer's.
pub const CURVE_EFFECT: &str = "luxforge.curve.tone";

/// The most points the curve holds.
pub(crate) const MAX_POINTS: usize = 16;

/// The curve control's sample query.
pub(crate) const SAMPLE_QUERY: &str = "sample-curve";

/// The sample query answers the curve at `i / SAMPLE_SEGMENTS` for `i` in `0..=SAMPLE_SEGMENTS`.
pub(crate) const SAMPLE_SEGMENTS: usize = 256;

/// The field patch the curve control sends.
const SET_CURVE: &str = "set-curve";

/// The luminance curve's field.
const LUMINANCE: &str = "luminance";

/// Every field with its label and history words, in payload order: the curve control's channels and
/// the sample query's parameters, of which a request sends one.
const CURVES: [(&str, &str, &str); 4] = [
    (LUMINANCE, "Luminance", "Tone curve"),
    ("red", "Red", "Red curve"),
    ("green", "Green", "Green curve"),
    ("blue", "Blue", "Blue curve"),
];

/// The region sliders, light to dark as they are drawn: each field, its label and its tones.
const REGIONS: [(&str, &str, &str); 4] = [
    ("region-highlights", "Highlights", "the brightest tones"),
    ("region-lights", "Lights", "the tones above the middle"),
    ("region-darks", "Darks", "the tones below the middle"),
    ("region-shadows", "Shadows", "the darkest tones"),
];

/// The splits between the regions, dark to light: each field, its label, its history words, its
/// least, its most and its default.
const SPLITS: [(&str, &str, &str, f64, f64, f64); 3] = [
    (
        "region-shadow-split",
        "Shadow split",
        "Shadows and Darks",
        10.0,
        70.0,
        25.0,
    ),
    (
        "region-midtone-split",
        "Midtone split",
        "Darks and Lights",
        20.0,
        80.0,
        50.0,
    ),
    (
        "region-highlight-split",
        "Highlight split",
        "Lights and Highlights",
        30.0,
        90.0,
        75.0,
    ),
];

/// The region sliders, then the splits.
fn region_fields() -> Vec<Field> {
    let sliders = REGIONS.iter().map(|&(name, label, tones)| {
        Field::slider(
            name,
            label,
            format!("lightens {tones} when positive and darkens them when negative, before the point curves; black and white stay where they are"),
        )
        .history(format!("Curve {}", label.to_lowercase()))
        .zero(0.0)
    });
    let splits = SPLITS.iter().map(|&(name, label, between, least, most, default)| {
        Field::slider(
            name,
            label,
            format!("where {between} meet, in percent of the tone scale; splits closer than 10 to the one below act 10 above it, and none changes a tone while every region slider is 0"),
        )
        .range(least, most)
        .default(default)
    });
    sliders.chain(splits).collect()
}

fn region_names() -> impl Iterator<Item = &'static str> {
    REGIONS
        .iter()
        .map(|region| region.0)
        .chain(SPLITS.iter().map(|split| split.0))
}

/// The region sliders and splits as the sample query takes them.
fn region_parameters() -> impl Iterator<Item = ParameterDescriptor> {
    let sliders = REGIONS.iter().map(|region| (region.0, -100.0, 100.0));
    sliders
        .chain(SPLITS.iter().map(|split| (split.0, split.3, split.4)))
        .map(|(name, least, most)| ParameterDescriptor::number(name, least, most))
}

/// The region values `value` answers by field name, dark to light.
fn regions(value: impl Fn(&str) -> f64) -> region::Regions {
    let [highlights, lights, darks, shadows] = REGIONS.map(|region| value(region.0));
    region::Regions {
        values: [shadows, darks, lights, highlights],
        splits: SPLITS.map(|split| value(split.0)),
    }
}

/// A curve parameter of this module's kind.
fn curve(name: &str) -> ParameterDescriptor {
    ParameterDescriptor::curve(name, 2, MAX_POINTS).monotone()
}

/// The Tone curve's table, compilation and sample query.
#[derive(Debug, Default)]
pub(crate) struct Curve;

/// The Tone curve module: `Curve` as a field-patch module.
pub(crate) type CurveModule = FieldPatchModule<Curve>;

impl FieldPatch for Curve {
    fn spec() -> Spec {
        Spec::new(
            "luxforge.curve",
            "Tone curve",
            "Region sliders and point curves over the photo's tones, and curves for its red, green and blue",
            CURVE_EFFECT,
            EffectStage::Color,
        )
        .order(5)
        .maskable()
        .set_notes("Region sliders and then a monotone point curve over encoded luminance, then one over each encoded red, green and blue channel, placed after Basic and before the colour mixer by declared order")
        .fields(CURVES.map(|(name, label, history)| {
            Field::new(
                curve(name)
                    .step(0.01)
                    .precision(2)
                    .default(json!([[0, 0], [1, 1]])),
                label,
            )
            .history(history)
        }))
        .fields(region_fields())
        .group(
            Group::new(
                "Tone curve",
                CURVES.map(|(name, _, _)| name).into_iter().chain(region_names()),
            )
            .id("tone-curve")
            .lead(
                Control::curve(
                    SET_CURVE,
                    CURVES
                        .iter()
                        .map(|(name, label, _)| CurveChannel {
                            parameter: (*name).into(),
                            label: (*label).into(),
                        })
                        .collect(),
                    "Tone curve",
                    SAMPLE_QUERY,
                )
                .background(CurveBackground::Histogram)
                .regions(CurveRegions {
                    sliders: REGIONS.map(|region| region.0.into()).into(),
                    splits: SPLITS.map(|split| split.0.into()).into(),
                    least_gap: (region::LEAST_GAP * 100.0) as u32,
                }),
            )
            .extra(target::picker()),
        )
        .canvas(target::canvas())
        .query(target::query_descriptor())
        .query(ActionDescriptor {
            parameters: CURVES
                .iter()
                .map(|(name, _, _)| curve(name))
                .chain(region_parameters())
                .collect(),
            ..ActionDescriptor::new(
                SAMPLE_QUERY,
                "Sample tone curve",
                "257 samples of the curve through the one submitted channel's points; with the luminance points, any of the region sliders and splits adds in result the curve they and the points make together, as the photo is drawn",
            )
        })
        .collapsed()
    }

    /// Only a layer with a curve away from its default reaches here. Points exactly on the diagonal
    /// are still the identity map, which compiles to no unit so the layer keeps the identity byte
    /// path: the luminance curve is one unit and the three channel curves together another, each
    /// present only when it is not the identity.
    fn compile(&self, values: &Values<'_>, at: CompileStage) -> Result<Processing, Error> {
        let points = values.curve(LUMINANCE);
        let mut units: Vec<Arc<dyn PointwiseColor>> = Vec::new();
        // The regions' curve is the same unit and program as the luminance curve's. The GPU shape
        // does not hold its place, so an unused one costs a drag nothing.
        let regions = regions(|name| values.number(name));
        if !regions.is_neutral() {
            units.push(Arc::new(ToneCurve::new(&Interpolant::new(
                &regions.points(),
            ))));
        }
        // In the GPU shape an identity curve is still its unit, so a drag that starts from the
        // straight line keeps one program sequence (`CompileStage::gpu_shape`).
        if at.gpu_shape || !Interpolant::is_identity(&points) {
            units.push(Arc::new(ToneCurve::new(&Interpolant::new(&points))));
        }
        let channels = ["red", "green", "blue"].map(|name| {
            let points = values.curve(name);
            (!Interpolant::is_identity(&points)).then(|| ToneCurve::new(&Interpolant::new(&points)))
        });
        if at.gpu_shape || channels.iter().any(Option::is_some) {
            units.push(Arc::new(ChannelCurves::new(channels)));
        }
        Ok(Processing::Color(ColorOperation::new(units)))
    }

    /// 257 samples of the curve through the submitted points, computed in `f64` by the
    /// interpolant production casts its coefficients from. The answer depends only on the points:
    /// `entry_id` and `mask` select nothing, no pixel is read and no frame is allocated.
    fn query(
        &self,
        query_id: &str,
        parameters: &Map<String, Value>,
        context: &StageContext<'_>,
    ) -> Result<Value, Error> {
        if query_id == target::ID {
            return target::query(parameters, context);
        }
        if query_id != SAMPLE_QUERY {
            return Err(Error::validation(format!("unknown query {query_id}")));
        }
        let mut channels = CURVES
            .iter()
            .filter_map(|(name, _, _)| Some((*name, parameters.get(*name)?)));
        let one = channels.next().filter(|_| channels.next().is_none());
        let shaped = one.is_some_and(|(name, _)| parameters.len() > 1 && name == LUMINANCE);
        let points = one
            .filter(|_| parameters.len() == 1 || shaped)
            .and_then(|(_, points)| points.as_array())
            .map(|points| {
                points
                    .iter()
                    .map(|point| {
                        let pair = point.as_array()?;
                        Some([pair.first()?.as_f64()?, pair.get(1)?.as_f64()?])
                    })
                    .collect::<Option<Vec<[f64; 2]>>>()
            });
        let Some(Some(points)) = points else {
            return Err(Error::validation(
                "sample-curve requires exactly one channel's points, and takes the regions with luminance alone",
            ));
        };
        let curve = Interpolant::new(&points);
        let sampled = |value: &dyn Fn(f64) -> f64| -> Vec<Value> {
            (0..=SAMPLE_SEGMENTS)
                .map(|index| {
                    let x = index as f64 / SAMPLE_SEGMENTS as f64;
                    json!([x, value(x)])
                })
                .collect()
        };
        let mut answer = json!({"points": sampled(&|x| curve.value(x))});
        if shaped {
            let regions = regions(|name| {
                parameters
                    .get(name)
                    .and_then(Value::as_f64)
                    .unwrap_or_else(|| {
                        SPLITS
                            .iter()
                            .find(|split| split.0 == name)
                            .map_or(0.0, |split| split.5)
                    })
            });
            let shape = Interpolant::new(&regions.points());
            answer["result"] = sampled(&|x| curve.value(shape.value(x).clamp(0.0, 1.0))).into();
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModuleRegistry;
    use crate::modules::{ActionInput, FixedStage, Stage, ToolModule};
    use luxforge_reference::curve::{CurvePoints, curve as reference_curve};

    fn module() -> CurveModule {
        CurveModule::new()
    }

    fn label(action: &str, parameters: Value) -> String {
        let module = module();
        module.label(
            module.descriptor().action(action).unwrap(),
            &ActionInput {
                action_id: action.to_owned(),
                parameters: parameters.as_object().cloned().unwrap(),
            },
        )
    }

    fn sample(parameters: Value) -> Result<Value, Error> {
        let registry = ModuleRegistry::new();
        let stage = FixedStage::new(Stage {
            width: 4,
            height: 4,
        });
        module().query(
            SAMPLE_QUERY,
            parameters.as_object().unwrap(),
            &stage.context(&[], &registry),
        )
    }

    /// A field patch is labelled by its point count; one that returns the curve to its default,
    /// however spelled, and the module reset are `Reset Tone curve`; the recipe row reads the same
    /// words, or `Neutral`.
    #[test]
    fn labels_read_tone_curve_n_points_and_reset_tone_curve() {
        assert_eq!(
            label(
                SET_CURVE,
                json!({"luminance": [[0, 0], [0.5, 0.6], [1, 1]]})
            ),
            "Tone curve 3 points"
        );
        assert_eq!(
            label(SET_CURVE, json!({"luminance": [[0, 0.1], [1, 1]]})),
            "Tone curve 2 points"
        );
        assert_eq!(
            label(SET_CURVE, json!({"luminance": [[0, 0], [1.0, 1]]})),
            "Reset Tone curve"
        );
        assert_eq!(label("reset-curve", json!({})), "Reset Tone curve");
        let module = module();
        let describe = |payload: Value| module.describe(CURVE_EFFECT, 1, &payload).unwrap().summary;
        assert_eq!(
            describe(json!({"luminance": [[0, 0], [0.5, 0.6], [1, 1]]})),
            "Tone curve 3 points"
        );
        assert_eq!(describe(json!({})), "Neutral");
    }

    /// The query answers 257 `[i / 256, C(i / 256)]` pairs of the submitted points, whatever the
    /// entry or mask, equal to the independent reference.
    #[test]
    fn sample_curve_returns_257_samples_of_the_submitted_points() {
        let points = [[0.0, 0.0], [0.25, 0.2], [0.75, 0.8], [1.0, 1.0]];
        let reference = CurvePoints::new(&points);
        let answer = sample(json!({"luminance": points})).unwrap();
        let sampled = answer["points"].as_array().unwrap();
        assert_eq!(sampled.len(), SAMPLE_SEGMENTS + 1);
        for (index, pair) in sampled.iter().enumerate() {
            let x = pair[0].as_f64().unwrap();
            let y = pair[1].as_f64().unwrap();
            assert_eq!(x, index as f64 / 256.0);
            let expected = reference_curve(&reference, x);
            assert!((y - expected).abs() <= 1e-12, "{x}: {y} against {expected}");
        }
        assert_eq!(sampled[0], json!([0.0, 0.0]));
        assert_eq!(sampled[64], json!([0.25, 0.2]));
        assert_eq!(sampled[256], json!([1.0, 1.0]));

        let identity = sample(json!({"luminance": [[0, 0], [0.5, 0.5], [1, 1]]})).unwrap();
        for pair in identity["points"].as_array().unwrap() {
            assert_eq!(pair[0], pair[1]);
        }
    }

    /// With the regions, the query also answers what the photo is drawn with: the luminance curve
    /// of the regions' own, the splits it is not given at their defaults.
    #[test]
    fn sample_curve_answers_the_curve_the_regions_and_the_points_make_together() {
        let points = json!([[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]);
        let plain = sample(json!({"luminance": points})).unwrap();
        assert!(plain.get("result").is_none());
        let still = sample(json!({"luminance": points, "region-darks": 0})).unwrap();
        for (result, point) in still["result"]
            .as_array()
            .unwrap()
            .iter()
            .zip(plain["points"].as_array().unwrap())
        {
            let apart = result[1].as_f64().unwrap() - point[1].as_f64().unwrap();
            assert!(apart.abs() < 1e-6, "{result} against {point}");
        }
        let lifted = sample(json!({"luminance": points, "region-darks": 50})).unwrap();
        assert_eq!(lifted["points"], plain["points"]);
        assert_eq!(
            lifted["result"].as_array().unwrap().len(),
            SAMPLE_SEGMENTS + 1
        );
        let at = |answer: &Value, index: usize| answer["result"][index][1].as_f64().unwrap();
        assert!(at(&lifted, 96) > at(&still, 96) + 0.02);
        let moved =
            sample(json!({"luminance": points, "region-darks": 50, "region-midtone-split": 70}))
                .unwrap();
        assert_ne!(moved["result"], lifted["result"]);

        for refused in [
            json!({"region-darks": 50}),
            json!({"red": points, "region-darks": 50}),
            json!({"luminance": points, "red": points}),
        ] {
            assert!(sample(refused).is_err());
        }
    }

    #[test]
    fn sample_curve_without_points_is_refused() {
        let error = sample(json!({})).unwrap_err();
        assert_eq!(
            error.detail,
            "sample-curve requires exactly one channel's points, and takes the regions with luminance alone"
        );
        let error = module()
            .query(
                "sample-other",
                &Map::new(),
                &FixedStage::new(Stage {
                    width: 4,
                    height: 4,
                })
                .context(&[], &ModuleRegistry::new()),
            )
            .unwrap_err();
        assert_eq!(error.detail, "unknown query sample-other");
    }
}
