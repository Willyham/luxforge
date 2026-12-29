//! Point colour: shift one picked colour and leave the others (`docs/design/point-colour.md`).
//!
//! A field-patch module ([`super::field_patch`]) of four points. A point holds the colour it was
//! picked from, how far around that colour it reaches, and the hue, saturation and luminance
//! shifts it gives; until a pick it holds a common colour of its own. The one layer follows the Colour mixer
//! and compiles to one colour unit, [`unit::PointColour`].
mod unit;

/// The unit's GPU program, which [`super::GPU_PROGRAMS`] lists.
pub(crate) use unit::PROGRAM as POINT_COLOUR_PROGRAM;

use super::{
    ActionDescriptor, CanvasInteraction, ColorOperation, Control, EffectStage, NumberStyle,
    ParameterDescriptor, Processing, StageContext,
    field_patch::{Field, FieldControl, FieldPatch, FieldPatchModule, Group, Spec, Values},
};
use crate::{Error, colour::oklab};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// The module's one effect, declared order 20 so the layer follows the Colour mixer's.
pub const POINT_COLOUR_EFFECT: &str = "luxforge.point.colour";

const SET: &str = "set-point-colour";
const SAMPLE: &str = "point-colour-sample";
const PICKER_LABEL: &str = "Pick colour";
const TITLE: &str = "Point colour";
/// The least Oklab chroma, in hundredths, a colour can be picked at: below it a hue is noise.
const LEAST_CHROMA: f64 = 2.0;
/// The most a point's chroma holds, in hundredths; sRGB's reaches 32.
const MOST_CHROMA: f64 = 40.0;

/// The chroma and lightness, in hundredths, of the colour a point holds until a pick.
const START_CHROMA: f64 = 12.0;
const START_LIGHTNESS: f64 = 60.0;

/// One point's field names, and the hue it holds until a pick.
struct Point {
    start_hue: f64,
    label: &'static str,
    id: &'static str,
    colour_hue: &'static str,
    colour_chroma: &'static str,
    colour_lightness: &'static str,
    hue: &'static str,
    saturation: &'static str,
    luminance: &'static str,
    range: &'static str,
}

macro_rules! point {
    ($index:literal, $start_hue:literal) => {
        Point {
            start_hue: $start_hue,
            label: concat!("Point ", $index),
            id: concat!("point-", $index),
            colour_hue: concat!("point-", $index, "-colour-hue"),
            colour_chroma: concat!("point-", $index, "-colour-chroma"),
            colour_lightness: concat!("point-", $index, "-colour-lightness"),
            hue: concat!("point-", $index, "-hue"),
            saturation: concat!("point-", $index, "-saturation"),
            luminance: concat!("point-", $index, "-luminance"),
            range: concat!("point-", $index, "-range"),
        }
    };
}

const POINTS: [Point; unit::COUNT] = [
    point!(1, 55.0),
    point!(2, 140.0),
    point!(3, 255.0),
    point!(4, 25.0),
];

impl Point {
    /// The fields in the order the panel draws them: what the point does, then the colour it holds.
    fn names(&self) -> [&'static str; 7] {
        [
            self.hue,
            self.saturation,
            self.luminance,
            self.range,
            self.colour_hue,
            self.colour_chroma,
            self.colour_lightness,
        ]
    }

    fn fields(&self) -> [Field; 7] {
        let shift = |name, property: &str, notes: &str| {
            Field::slider(name, property, notes)
                .history(format!("{} {}", self.label, property.to_lowercase()))
                .zero(0.0)
        };
        let colour = |name, property: &str, most: f64, start: f64, notes: &str| {
            Field::slider(name, format!("Colour {property}"), notes)
                .history(format!("{} colour {property}", self.label))
                .range(0.0, most)
                .default(start)
                .step(0.1)
                .precision(1)
                .control(FieldControl::Number(NumberStyle::Field))
        };
        [
            shift(
                self.hue,
                "Hue",
                "turns the point's colour around the Oklab hue circle, by up to 60 degrees at 100: positive from red toward yellow, green and blue",
            ),
            shift(
                self.saturation,
                "Saturation",
                "scales the chroma of the point's colour: -100 is grey and 100 is double",
            ),
            shift(
                self.luminance,
                "Luminance",
                "darkens or lightens the point's colour through a bounded gamma on Oklab L",
            ),
            Field::slider(
                self.range,
                "Range",
                "how far from the point's colour the shifts reach, in hue, chroma and lightness together: 0 is that colour alone and 100 most of its side of the hue circle",
            )
            .history(format!("{} range", self.label))
            .range(0.0, 100.0)
            .default(unit::DEFAULT_RANGE),
            colour(
                self.colour_hue,
                "hue",
                360.0,
                self.start_hue,
                "the Oklab hue angle of the point's colour, in degrees; point-colour-sample reads it from the photograph",
            ),
            colour(
                self.colour_chroma,
                "chroma",
                MOST_CHROMA,
                START_CHROMA,
                "the Oklab chroma of the point's colour, in hundredths. A point at 0 holds no colour and changes nothing",
            ),
            colour(
                self.colour_lightness,
                "lightness",
                100.0,
                START_LIGHTNESS,
                "the Oklab lightness of the point's colour, in hundredths",
            ),
        ]
    }

    /// Whether the stored payload shifts nothing by this point, so a pick may take it.
    fn is_free(&self, payload: &Value) -> bool {
        [self.hue, self.saturation, self.luminance]
            .iter()
            .all(|name| payload[name].as_f64().unwrap_or(0.0) == 0.0)
    }

    fn values(&self, values: &Values<'_>) -> unit::Point {
        unit::Point {
            colour: [
                values.number(self.colour_lightness) / 100.0,
                values.number(self.colour_chroma) / 100.0,
                values.number(self.colour_hue),
            ],
            hue: values.number(self.hue),
            saturation: values.number(self.saturation),
            luminance: values.number(self.luminance),
            range: values.number(self.range),
        }
    }
}

/// The module's table and compilation.
#[derive(Debug, Default)]
pub(crate) struct PointColour;

pub(crate) type PointColourModule = FieldPatchModule<PointColour>;

impl FieldPatch for PointColour {
    fn spec() -> Spec {
        let points = POINTS.iter().fold(
            Group::new("Colours", []).id("points").tabs(),
            |row, point| row.subgroup(Group::new(point.label, point.names()).id(point.id)),
        );
        Spec::named(
            "luxforge.point",
            "point-colour",
            TITLE,
            "Shift the hue, saturation and luminance of colours picked in the photograph",
            POINT_COLOUR_EFFECT,
            EffectStage::Color,
        )
        .order(20)
        .maskable()
        .set_notes("merges the named fields into the stack's one Point colour layer, which the host places after the Colour mixer on the first value away from its default and updates in place afterwards; omitted fields keep their stored values and a patch that changes nothing is a reported no-op. Set a point's colour with the fields point-colour-sample returns, then shift it; until then the points hold an orange, a green, a blue and a red")
        .reset_notes("returns the stack's one Point colour layer to its all-default payload, every point back on its starting colour, keeping its identity and position; a no-op without one and when it is already all default")
        .fields(POINTS.iter().flat_map(Point::fields))
        .group(
            Group::new(TITLE, [])
                .id("point-colour")
                .subgroup(points)
                .extra(Control::picker(PICKER_LABEL)),
        )
        .collapsed()
        .query(ActionDescriptor {
            parameters: ["x", "y"]
                .map(|name| {
                    ParameterDescriptor::pixel_coordinate(name).notes(format!(
                        "the {name} coordinate, in pixels of the stage the Point colour layer receives: the content stage, the source after EXIF orientation plus any layer before it. Map a rendered pixel to it with render.locate"
                    ))
                })
                .into(),
            ..ActionDescriptor::new(
                SAMPLE,
                "Point colour sample",
                "reads the mean of a 5x5 patch of the stage the Point colour layer receives, centred on the named content pixel and clipped at that stage's edges, and returns it as the colour fields of the first point that shifts nothing, for set-point-colour. It reads before the layer, so the answer does not depend on the shifts already made. A patch too grey to have a hue, a pick when all four points shift a colour and a point outside the stage are each refused with their reason; nothing is committed",
            )
        })
        .canvas(CanvasInteraction::SampleApply {
            query: SAMPLE.into(),
            x: "x".into(),
            y: "y".into(),
            action: SET.into(),
            title: PICKER_LABEL.into(),
            shortcut: None,
            icon: None,
        })
    }

    fn compile(&self, values: &Values<'_>, at: crate::CompileStage) -> Result<Processing, Error> {
        let unit = unit::PointColour::new(POINTS.each_ref().map(|point| point.values(values)));
        Ok(Processing::Color(ColorOperation::new(
            if at.gpu_shape || !unit.is_neutral() {
                vec![Arc::new(unit)]
            } else {
                Vec::new()
            },
        )))
    }

    fn query(
        &self,
        query: &str,
        parameters: &Map<String, Value>,
        context: &StageContext<'_>,
    ) -> Result<Value, Error> {
        if query != SAMPLE {
            return Err(Error::validation(format!("unknown query {query}")));
        }
        let own = context.own_layer(POINT_COLOUR_EFFECT)?;
        let index = own.map_or_else(
            || context.insertion_index_for(POINT_COLOUR_EFFECT),
            |(index, _)| index,
        );
        let point = POINTS
            .iter()
            .find(|point| own.is_none_or(|(_, layer)| point.is_free(&layer.payload)))
            .ok_or_else(|| {
                Error::validation(
                    "all four points shift a colour already; reset one to pick another",
                )
            })?;
        let colour = patch(parameters, index, context)?;
        let tenth = |value: f64| (value * 10.0).round() / 10.0;
        let chroma = 100.0 * f64::from(oklab::chroma(colour));
        if chroma < LEAST_CHROMA {
            return Err(Error::validation(
                "too grey: this place has no clear hue, so there is no colour to pick",
            ));
        }
        let hue = f64::from(oklab::hue_degrees(colour)).rem_euclid(360.0);
        Ok(json!({
            point.colour_hue: tenth(hue),
            point.colour_chroma: tenth(chroma.min(MOST_CHROMA)),
            point.colour_lightness: tenth((100.0 * f64::from(colour.l)).clamp(0.0, 100.0)),
        }))
    }
}

/// The mean, in Oklab, of the 5x5 patch around the named pixel of the stage before `index`.
fn patch(
    parameters: &Map<String, Value>,
    index: usize,
    context: &StageContext<'_>,
) -> Result<oklab::Oklab, Error> {
    let coordinate = |name: &str| {
        parameters
            .get(name)
            .and_then(Value::as_i64)
            .ok_or_else(|| Error::validation(format!("{SAMPLE} needs an integer {name}")))
    };
    let (x, y) = (coordinate("x")?, coordinate("y")?);
    let stage = context.stage_before(index)?;
    let (width, height) = (i64::from(stage.width), i64::from(stage.height));
    let outside = || {
        Error::validation(format!(
            "outside the stage: ({x}, {y}) is not inside the {width}x{height} stage this layer receives"
        ))
    };
    if !(0..width).contains(&x) || !(0..height).contains(&y) {
        return Err(outside());
    }
    let mut sum = [0.0; 3];
    let mut count = 0.0;
    for row in (y - 2).max(0)..=(y + 2).min(height - 1) {
        for column in (x - 2).max(0)..=(x + 2).min(width - 1) {
            let pixel = context
                .input_before(index, column as u32, row as u32)?
                .ok_or_else(outside)?;
            for (total, value) in sum.iter_mut().zip(pixel) {
                *total += value;
            }
            count += 1.0;
        }
    }
    let mean = sum.map(|total: f64| (total / count) as f32);
    if mean.iter().any(|value| !value.is_finite()) {
        return Err(Error::validation("this place holds no finite colour"));
    }
    Ok(oklab::to_oklab(mean))
}
