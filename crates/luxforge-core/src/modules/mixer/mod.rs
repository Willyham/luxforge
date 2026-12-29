//! The colour mixer module: one colour-stage layer holding hue, saturation and luminance for each
//! of eight colour ranges, black and white with a mix of the same ranges, and the colour grading of
//! Shadows, Midtones, Highlights and Global with Blending and Balance, edited by one field-patch
//! action.
//!
//! This is a field-patch module (`docs/design/modules-and-api.md`'s field-patch contract, shared in
//! [`super::field_patch`]): a payload is a JSON object whose keys are the implemented parameter
//! names, a missing key is that field's default, and the canonical all-default payload is the empty
//! object `{}`. The module owns exactly one layer of `luxforge.mixer.hsl` per target, at its own
//! format marker [`MIXER_EFFECT_FORMAT`], declared order 10 so a mixer layer always follows the
//! Basic layer in the colour run (`docs/design/presence-mixer-vignette.md`, "Placement and stage
//! order"). The layer compiles to one colour unit, [`unit::Mixer`]: one Oklab round trip around
//! the HSL stage, whose equations are frozen in `docs/design/mixer-study.md` and implemented in
//! [`unit::Hsl`], or in black and white the monochrome stage [`unit::Monochrome`]
//! (`docs/design/black-and-white.md`) in its place, followed by the grading stage (`docs/design/colour-grading.md`, implemented in
//! [`grade::Grade`]); each stage is omitted when it would change nothing. Camera calibration
//! (`docs/design/calibration.md`) is a unit of its own ahead of it, [`calibration::Calibration`],
//! compiled only while one of its fields is moved. This file owns only the field table, the
//! controls' rails and the compilation into those units.
mod auto_grey;
mod calibration;
mod grade;
mod target;
mod unit;

/// The calibration unit's GPU program, which runs ahead of [`MIXER_PROGRAM`].
pub(crate) use calibration::PROGRAM as MIXER_CALIBRATION_PROGRAM;

/// The mixer's GPU program, which [`super::GPU_PROGRAMS`] lists: its one colour unit's, HSL and
/// grading together.
pub(crate) use unit::PROGRAM as MIXER_PROGRAM;

use super::{
    ActionInput, ActionPlan, ColorOperation, Control, EffectStage, NumberStyle,
    ParameterDescriptor, PointwiseColor, Processing, RailDecoration, StageContext, WheelStyle,
    descriptor::title_case,
    field_patch::{
        Field, FieldControl, FieldPatch, FieldPatchModule, Group, Spec, Values, View, Wheel,
    },
};
use crate::Error;
use serde_json::{Map, Value};
use std::sync::Arc;

/// The colour mixer's one effect: hue, saturation and luminance for the eight colour ranges and the
/// colour grading, declared order 10 so a mixer layer always follows the Basic layer in the colour
/// run. The identity keeps its historical `hsl` spelling; grading is part of the same layer.
pub const MIXER_EFFECT: &str = "luxforge.mixer.hsl";

/// The mixer effect's current payload format: 3 since its hue, saturation and luminance sliders
/// follow Lightroom's responses ([`response`]), listed among [`super::BUILTIN_FORMATS`]. A stored mixer layer at any other format is
/// refused as `incompatible` and never rewritten.
pub(super) const MIXER_EFFECT_FORMAT: u32 = 3;

const HUE: &str = "hue";
const SATURATION: &str = "saturation";
const LUMINANCE: &str = "luminance";

/// Every HSL field: the hue group, then saturation, then luminance, each in range order red,
/// orange, yellow, green, aqua, blue, purple, magenta. They lead the payload's declared order, in
/// the order [`unit::Mixer::new`] expects its three eight-element arrays in.
///
/// Names are `<range>-<property>`, hyphen-separated: [`crate::modules::valid_name`] is the shared
/// identity rule every action and parameter name is checked against (lowercase words joined by
/// `-`), so `red-hue` is what actually registers.
const HSL_FIELDS: [&str; 24] = [
    "red-hue",
    "orange-hue",
    "yellow-hue",
    "green-hue",
    "aqua-hue",
    "blue-hue",
    "purple-hue",
    "magenta-hue",
    "red-saturation",
    "orange-saturation",
    "yellow-saturation",
    "green-saturation",
    "aqua-saturation",
    "blue-saturation",
    "purple-saturation",
    "magenta-saturation",
    "red-luminance",
    "orange-luminance",
    "yellow-luminance",
    "green-luminance",
    "aqua-luminance",
    "blue-luminance",
    "purple-luminance",
    "magenta-luminance",
];

/// One grading wheel: its id (`shadows`, as [`grade::WHEEL_NAMES`] spells it), which names its
/// individual view and its three fields; the label its wheel, its view and its history words
/// use; its `grade-<id>-hue`, `-saturation` and `-luminance` fields; and whether it is tonal, a
/// range Blending and Balance shape, which Global is not.
struct GradeWheel {
    id: &'static str,
    label: &'static str,
    hue: &'static str,
    saturation: &'static str,
    luminance: &'static str,
    tonal: bool,
}

/// A [`GradeWheel`] whose field names are derived from its id.
macro_rules! grade_wheel {
    ($id:literal, $label:literal, $tonal:literal) => {
        GradeWheel {
            id: $id,
            label: $label,
            hue: concat!("grade-", $id, "-hue"),
            saturation: concat!("grade-", $id, "-saturation"),
            luminance: concat!("grade-", $id, "-luminance"),
            tonal: $tonal,
        }
    };
}

const SHADOWS: GradeWheel = grade_wheel!("shadows", "Shadows", true);
const MIDTONES: GradeWheel = grade_wheel!("midtones", "Midtones", true);
const HIGHLIGHTS: GradeWheel = grade_wheel!("highlights", "Highlights", true);
const GLOBAL: GradeWheel = grade_wheel!("global", "Global", false);

/// The four wheels in [`grade::WHEEL_NAMES`] order: the one table the grading fields, the Grading
/// group's wheels and views and the grading values are all read from. Their fields follow the HSL
/// fields in the payload's declared order, wheel by wheel, then Blending and Balance.
const WHEELS: [GradeWheel; grade::WHEEL_COUNT] = [SHADOWS, MIDTONES, HIGHLIGHTS, GLOBAL];

const GRADE_BLENDING: &str = "grade-blending";
const GRADE_BALANCE: &str = "grade-balance";

impl GradeWheel {
    fn fields(&self) -> [&'static str; 3] {
        [self.hue, self.saturation, self.luminance]
    }
}

/// The group label a patch that returns every one of a property's eight fields to neutral takes in
/// history, and the label the group's own control carries.
const HUE_GROUP: &str = "Hue";
const MONOCHROME_GROUP: &str = "B&W";
const SATURATION_GROUP: &str = "Saturation";
const LUMINANCE_GROUP: &str = "Luminance";
const GRADING_GROUP: &str = "Grading";
const HSL_GROUP: &str = "HSL";

const SET_MIXER: &str = "set-mixer";

/// The switch that renders the photograph in black and white: the mix below takes the HSL sliders'
/// place, and grading then tones the greys.
const MONOCHROME: &str = "black-and-white";

/// The black and white mix in range order: how light each colour's grey is. Named apart from the
/// HSL luminance fields, whose values a switch to black and white keeps and does not read.
const GREY_FIELDS: [&str; unit::RANGE_COUNT] = [
    "red-grey",
    "orange-grey",
    "yellow-grey",
    "green-grey",
    "aqua-grey",
    "blue-grey",
    "purple-grey",
    "magenta-grey",
];

const CALIBRATION_GROUP: &str = "Calibration";
const SHADOW_TINT: &str = "calibration-shadow-tint";
/// The calibration's fields: the shadow tint, then each primary's hue and saturation. The first
/// word keeps `red-hue` the mixer's own red range.
const CALIBRATION_FIELDS: [&str; 7] = [
    SHADOW_TINT,
    "calibration-red-hue",
    "calibration-red-saturation",
    "calibration-green-hue",
    "calibration-green-saturation",
    "calibration-blue-hue",
    "calibration-blue-saturation",
];
const PRIMARIES: [(&str, [u8; 3]); 3] = [
    ("Red", [235, 40, 40]),
    ("Green", [50, 190, 60]),
    ("Blue", [50, 90, 235]),
];

/// The neutral value of every slider.
const NEUTRAL: f64 = 0.0;

/// A declared field's range index and property, parsed from its `<range>-<property>` name.
fn parse_field(name: &str) -> Option<(usize, &'static str)> {
    let (range_name, property) = name.split_once('-')?;
    let range = unit::RANGE_NAMES
        .iter()
        .position(|candidate| *candidate == range_name)?;
    let property = match property {
        "hue" => HUE,
        "saturation" => SATURATION,
        "luminance" => LUMINANCE,
        _ => return None,
    };
    Some((range, property))
}

/// The gradient rail for a colour's reference sRGB code, at one quarter (dark) and 60% of the way
/// to white (light).
fn dark(colour: [u8; 3]) -> [u8; 3] {
    colour.map(|channel| channel / 4)
}

fn light(colour: [u8; 3]) -> [u8; 3] {
    colour.map(|channel| {
        let channel = f32::from(channel);
        (channel + (255.0 - channel) * 0.6)
            .round()
            .clamp(0.0, 255.0) as u8
    })
}

const MID_GREY: [u8; 3] = [128, 128, 128];

/// The previous, this and next range's reference colours: `+100` rotates toward the next centre
/// and `-100` toward the previous one, so the rail shows both destinations either side of home.
fn hue_rail(range: usize) -> RailDecoration {
    let previous = unit::RANGE_REFERENCE_CODES[(range + unit::RANGE_COUNT - 1) % unit::RANGE_COUNT];
    let this = unit::RANGE_REFERENCE_CODES[range];
    let next = unit::RANGE_REFERENCE_CODES[(range + 1) % unit::RANGE_COUNT];
    RailDecoration::Gradient {
        stops: vec![previous, this, next],
    }
}

/// Mid grey at `-100` (zero chroma) to the range's own colour at `+100` (double chroma).
fn saturation_rail(range: usize) -> RailDecoration {
    RailDecoration::Gradient {
        stops: vec![MID_GREY, unit::RANGE_REFERENCE_CODES[range]],
    }
}

/// A dark version of the range's colour at `-100`, the colour itself at `0`, a light version at
/// `+100`.
fn luminance_rail(range: usize) -> RailDecoration {
    let colour = unit::RANGE_REFERENCE_CODES[range];
    RailDecoration::Gradient {
        stops: vec![dark(colour), colour, light(colour)],
    }
}

/// One `<range>-<property>` field: -100..100, step 1, no display decimals, no unit, a zero hint,
/// the range's name on its slider and the range's colours on its rail. Its history label names
/// the range and the property, e.g. `Red hue +20`.
fn hsl_field(name: &'static str) -> Field {
    let (range, property) = parse_field(name).expect("a declared mixer field");
    let label = title_case(unit::RANGE_NAMES[range]);
    let (notes, rail) = match property {
        HUE => (
            format!(
                "moves the {label} range's hues toward a neighbouring range: +100 carries its centre colour 85% of the way to the next range's centre and -100 85% of the way to the previous one; two neighbours driven at each other share one slider's travel"
            ),
            hue_rail(range),
        ),
        SATURATION => (
            format!(
                "scales chroma within the {label} range; -100 is exactly neutral grey for that range's own colour and +100 doubles chroma; every saturation slider at -100 makes the whole photo exactly grey"
            ),
            saturation_rail(range),
        ),
        LUMINANCE => (
            format!(
                "scales Oklab L within the {label} range through a compressive response with the near-black rule"
            ),
            luminance_rail(range),
        ),
        _ => unreachable!("parse_field returns only hue, saturation or luminance"),
    };
    Field::slider(name, label.as_str(), notes)
        .history(format!("{label} {property}"))
        .zero(NEUTRAL)
        .rail(rail)
}

/// The black and white switch, then the mix's eight sliders.
fn monochrome_fields() -> Vec<Field> {
    let mut fields = vec![
        Field::new(
            ParameterDescriptor::boolean(MONOCHROME)
                .default(false)
                .notes("renders the photograph in black and white: each colour becomes a grey of its own lightness, moved by the black and white mix. The HSL sliders are kept and not read while it is on; colour grading still applies and tones the greys"),
            "Convert to black & white",
        )
        .history("Black & white"),
    ];
    fields.extend(GREY_FIELDS.iter().enumerate().map(|(range, name)| {
        let label = title_case(unit::RANGE_NAMES[range]);
        Field::slider(
            name,
            label.as_str(),
            format!(
                "how light the {label} range is in black and white: negative darkens its greys and positive lightens them, by more the more colourful a pixel is. Greys do not move, and nothing changes while black-and-white is off"
            ),
        )
        .history(format!("B&W {label}"))
        .needs(MONOCHROME)
        .zero(NEUTRAL)
        .rail(luminance_rail(range))
    }));
    fields
}

/// The shadow tint, then each primary's hue and saturation, in [`CALIBRATION_FIELDS`] order.
fn calibration_fields() -> Vec<Field> {
    let mut fields = vec![
        Field::slider(
            SHADOW_TINT,
            "Shadow tint",
            "tints the shadows and leaves the lights: negative toward green, positive toward magenta",
        )
        .history("Shadow tint")
        .zero(NEUTRAL)
        .rail(RailDecoration::Gradient {
            stops: vec![[70, 150, 70], MID_GREY, [170, 80, 170]],
        }),
    ];
    for (index, (label, colour)) in PRIMARIES.into_iter().enumerate() {
        let next = PRIMARIES[(index + 1) % 3];
        let previous = PRIMARIES[(index + 2) % 3];
        let toward = |other: [u8; 3]| -> [u8; 3] {
            std::array::from_fn(|channel| colour[channel].max(other[channel] / 2))
        };
        let [hue, saturation] = [1 + 2 * index, 2 + 2 * index].map(|at| CALIBRATION_FIELDS[at]);
        fields.push(
            Field::slider(
                hue,
                format!("{label} hue"),
                format!(
                    "turns the {} primary, and every colour made of it, toward {} when positive and {} when negative; greys do not move",
                    label.to_lowercase(),
                    next.0.to_lowercase(),
                    previous.0.to_lowercase(),
                ),
            )
            .history(format!("{label} primary hue"))
            .zero(NEUTRAL)
            .rail(RailDecoration::Gradient {
                stops: vec![toward(previous.1), colour, toward(next.1)],
            }),
        );
        fields.push(
            Field::slider(
                saturation,
                format!("{label} saturation"),
                format!(
                    "moves the {} primary, and every colour made of it, away from grey when positive and toward it when negative; greys do not move",
                    label.to_lowercase(),
                ),
            )
            .history(format!("{label} primary saturation"))
            .zero(NEUTRAL)
            .rail(RailDecoration::Gradient {
                stops: vec![MID_GREY, colour],
            }),
        );
    }
    fields
}

/// The calibration values a payload holds, defaults filled.
fn calibration_values(values: &Values<'_>) -> calibration::Values {
    calibration::Values {
        shadow_tint: values.number(SHADOW_TINT),
        hue: [1, 3, 5].map(|at| values.number(CALIBRATION_FIELDS[at])),
        saturation: [2, 4, 6].map(|at| values.number(CALIBRATION_FIELDS[at])),
    }
}

/// The colour mixer's table and compilation.
#[derive(Debug, Default)]
pub(crate) struct Mixer;

/// The colour mixer module: `Mixer` as a field-patch module.
pub(crate) type MixerModule = FieldPatchModule<Mixer>;

impl FieldPatch for Mixer {
    fn spec() -> Spec {
        Spec::new(
            "luxforge.mixer",
            "Colour mixer",
            "Hue, saturation and luminance by range, black and white, colour grading and calibration",
            MIXER_EFFECT,
            EffectStage::Color,
        )
        .format(MIXER_EFFECT_FORMAT)
        .order(10)
        .maskable()
        .set_notes("merges the named mixer fields into the stack's one Colour mixer layer, which the host places after Basic by declared order on the first value away from its default and updates in place afterwards; omitted fields keep their stored values and a patch that changes nothing is a reported no-op. A grading hue, Blending or Balance with every grading saturation and luminance at 0 is kept as a setting but changes no pixel, and so are the black and white mix while black-and-white is off and the HSL fields while it is on")
        .reset_notes("returns the stack's one Colour mixer layer to its all-default payload, HSL, black and white, grading and calibration together (Blending 50), keeping its identity and position; a no-op without one and when it is already all default")
        .fields(HSL_FIELDS.map(hsl_field))
        .fields(grade_fields())
        .fields(monochrome_fields())
        .fields(calibration_fields())
        // HSL, Grading, Black & white and Calibration are the band's tabs, each its own reset and preset-capture scope.
        // HSL's Hue, Saturation and Luminance are three parallel subgroups over the same eight
        // ranges, drawn as nested tabs and each resetting its own eight fields.
        .group(
            Group::new(HSL_GROUP, [])
                .id("hsl")
                .tabs()
                .subgroup(Group::new(HUE_GROUP, HSL_FIELDS[0..8].iter().copied()).id(HUE).extra(target::picker()))
                .subgroup(
                    Group::new(SATURATION_GROUP, HSL_FIELDS[8..16].iter().copied()).id(SATURATION).extra(target::picker()),
                )
                .subgroup(
                    Group::new(LUMINANCE_GROUP, HSL_FIELDS[16..24].iter().copied()).id(LUMINANCE).extra(target::picker()),
                ),
        )
        .group(grading_group())
        .group(
            Group::new(
                MONOCHROME_GROUP,
                std::iter::once(MONOCHROME).chain(GREY_FIELDS),
            )
            .id("black-and-white")
            .after(MONOCHROME, Control::action(auto_grey::ID, "Auto mix"))
            .extra(target::picker()),
        )
        .group(Group::new(CALIBRATION_GROUP, CALIBRATION_FIELDS).id("calibration"))
        .action(auto_grey::descriptor())
        .query(auto_grey::query_descriptor())
        .query(target::query_descriptor())
        .canvas(target::canvas())
        .collapsed()
        .layout(crate::ModuleLayout::Tabs)
    }

    fn plan_extra(
        &self,
        input: &ActionInput,
        context: &StageContext<'_>,
    ) -> Result<ActionPlan, Error> {
        auto_grey::plan(input, context)
    }

    fn query(
        &self,
        query: &str,
        parameters: &Map<String, Value>,
        context: &StageContext<'_>,
    ) -> Result<Value, Error> {
        if query == target::ID {
            return target::query(parameters, context);
        }
        auto_grey::query(context)
    }

    /// Only a layer with a field away from its default reaches here, unless the GPU shape asks for
    /// every unit; the shared field patch compiles an all-default one to no units.
    ///
    /// One colour unit, one Oklab round trip, with the HSL stage first and the grading stage
    /// second. Each stage is present only when it changes a pixel: HSL when any of its twenty-four
    /// fields is moved, grading when any saturation or luminance amount is
    /// ([`grade::Grading::is_active`]), so a layer holding only a dormant hue, Blending or Balance
    /// compiles to no units and an HSL-only layer renders exactly as it did before grading
    /// existed. In the GPU shape the unit is compiled even with neither stage, as the identity, so
    /// a drag that leaves or returns to neutral keeps one program sequence
    /// (`CompileStage::gpu_shape`); no CPU compile asks for it.
    ///
    /// In black and white the monochrome stage stands in the HSL stage's place.
    fn compile(&self, values: &Values<'_>, at: crate::CompileStage) -> Result<Processing, Error> {
        // HSL_FIELDS is hue, then saturation, then luminance, each over the eight ranges in order.
        let property = |offset: usize| -> [f64; unit::RANGE_COUNT] {
            std::array::from_fn(|range| {
                let name = HSL_FIELDS[offset + range];
                RESPONSES.strength(name, values.number(name))
            })
        };
        let (hue, saturation, luminance) = (
            property(0),
            property(unit::RANGE_COUNT),
            property(2 * unit::RANGE_COUNT),
        );
        let hsl_moved = [hue, saturation, luminance]
            .iter()
            .flatten()
            .any(|value| *value != NEUTRAL);
        let colour = if values.boolean(MONOCHROME) {
            Some(unit::Colour::Monochrome(unit::Monochrome::new(
                GREY_FIELDS.map(|name| values.number(name)),
            )))
        } else {
            hsl_moved.then(|| unit::Colour::Hsl(unit::Hsl::new(hue, saturation, luminance)))
        };
        let grading = grading(values);
        let grade = grading.is_active().then(|| grade::Grade::new(grading));
        let mut units: Vec<Arc<dyn PointwiseColor>> = Vec::new();
        // Its own program ahead of the mixer's, so it costs nothing until it is used: the GPU shape
        // does not hold its place, and a drag that leaves neutral builds the pipeline once.
        let calibration = calibration_values(values);
        if !calibration.is_neutral() {
            units.push(Arc::new(calibration::Calibration::new(calibration)));
        }
        if at.gpu_shape || colour.is_some() || grade.is_some() {
            units.push(Arc::new(unit::Mixer::new(colour, grade)));
        }
        Ok(Processing::Color(ColorOperation::new(units)))
    }
}

/// This module's frozen slider responses ([`super::response`]).
static RESPONSES: std::sync::LazyLock<super::response::Responses> =
    std::sync::LazyLock::new(|| {
        super::response::Responses::parse(include_str!("response.json"), "the colour mixer")
    });

/// The response of this module's `field`, if it is realigned.
pub(super) fn response(field: &str) -> Option<&'static super::response::Response> {
    RESPONSES.get(field)
}

/// The Grading tab: one group owning the fourteen grading fields and declaring the four wheels,
/// with its reset (Blending back to 50), shown through presentation-only views. 3-way draws
/// Midtones above Shadows and Highlights in compact wheels; each range and Global has a view of
/// its own with its large wheel and exact hue and saturation. Blending and Balance follow every
/// tonal view and are absent from Global, which does not read them; a view never changes a value,
/// a reset scope or what a preset holds.
fn grading_group() -> Group {
    let fields = WHEELS
        .iter()
        .flat_map(GradeWheel::fields)
        .chain([GRADE_BLENDING, GRADE_BALANCE]);
    let three_way = [MIDTONES, SHADOWS, HIGHLIGHTS]
        .iter()
        .fold(View::new("three-way", "3-way"), |view, wheel| {
            view.wheel(wheel.label, WheelStyle::Compact)
        })
        .field(GRADE_BLENDING)
        .field(GRADE_BALANCE);
    WHEELS.iter().fold(
        Group::new(GRADING_GROUP, fields)
            .id("grading")
            .view(three_way),
        |group, wheel| {
            let view = View::new(wheel.id, wheel.label)
                .wheel(wheel.label, WheelStyle::Large)
                .field(wheel.hue)
                .field(wheel.saturation);
            let view = if wheel.tonal {
                view.field(GRADE_BLENDING).field(GRADE_BALANCE)
            } else {
                view
            };
            group
                .wheel(
                    Wheel::new(wheel.label, wheel.hue, wheel.saturation).luminance(wheel.luminance),
                )
                .view(view)
        },
    )
}

/// The fourteen grading values a payload holds, defaults filled.
fn grading(values: &Values<'_>) -> grade::Grading {
    grade::Grading {
        wheels: WHEELS.map(|wheel| grade::WheelValues {
            hue: values.number(wheel.hue),
            saturation: values.number(wheel.saturation),
            luminance: values.number(wheel.luminance),
        }),
        blending: values.number(GRADE_BLENDING),
        balance: values.number(GRADE_BALANCE),
    }
}

/// The black-to-white rail every grading luminance slider draws.
fn grade_luminance_rail() -> RailDecoration {
    RailDecoration::Gradient {
        stops: vec![[0, 0, 0], MID_GREY, [255, 255, 255]],
    }
}

/// The fourteen grading fields, wheel by wheel in [`WHEELS`] order, then Blending and Balance. Hue
/// is a direction on the RGB colour wheel, 0..360 with 0 and 360 the same direction, kept as
/// stored even at zero saturation; saturation is a one-sided strength, 0..100; luminance is
/// signed, -100..100; Blending defaults to 50 and Balance to 0.
fn grade_fields() -> Vec<Field> {
    let mut fields = Vec::with_capacity(3 * WHEELS.len() + 2);
    for wheel in &WHEELS {
        let label = wheel.label;
        let scope = if wheel.tonal {
            format!("the {} range", wheel.id)
        } else {
            "every tone, independent of Blending and Balance".to_owned()
        };
        fields.push(
            Field::slider(
                wheel.hue,
                format!("{label} hue"),
                format!(
                    "the direction of the {label} tint on the RGB colour wheel (red 0, green 120, blue 240), in degrees; 0 and 360 are the same direction. Kept as a setting at zero saturation, where it changes no pixel"
                ),
            )
            .range(0.0, 360.0)
            .control(FieldControl::Number(NumberStyle::Field)),
        );
        fields.push(
            Field::slider(
                wheel.saturation,
                format!("{label} saturation"),
                format!(
                    "the strength of the {label} tint over {scope}: 0 adds no colour, 100 the strongest tint; greys are tinted too, and black and white stay neutral unless the luminance treatment moves them"
                ),
            )
            .range(0.0, 100.0)
            .control(FieldControl::Number(NumberStyle::Field)),
        );
        fields.push(
            Field::slider(
                wheel.luminance,
                format!("{label} luminance"),
                format!(
                    "brightens or darkens {scope} through a bounded gamma on Oklab L; works without any tint"
                ),
            )
            .zero(NEUTRAL)
            .rail(grade_luminance_rail()),
        );
    }
    fields.push(
        Field::slider(
            GRADE_BLENDING,
            "Blending",
            "how much the Shadows, Midtones and Highlights ranges overlap: 0 is the narrowest smooth transition, 100 the widest; does not affect Global",
        )
        .range(0.0, 100.0)
        .default(grade::DEFAULT_BLENDING),
    );
    fields.push(
        Field::slider(
            GRADE_BALANCE,
            "Balance",
            "moves the split between the tonal ranges: negative extends Shadows, positive extends Highlights; does not affect Global",
        )
        .zero(NEUTRAL),
    );
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a response extends a hue shift past +-100 (A10), a range's hue never reaches its
    /// neighbour's centre, where the ranges' order would cross.
    #[test]
    fn every_extended_hue_stays_short_of_its_neighbour() {
        for field in &HSL_FIELDS[0..unit::RANGE_COUNT] {
            if let Some(response) = response(field) {
                let reach = response.knots[0][1]
                    .abs()
                    .max(response.knots[response.knots.len() - 1][1].abs());
                assert!(
                    reach / 100.0 * unit::HUE_REACH_F64 < 1.0,
                    "{field}: {reach}"
                );
            }
        }
    }
    use crate::Stage;
    use crate::modules::{ActionInput, ToolModule};
    use serde_json::json;

    const STAGE: Stage = Stage {
        width: 4,
        height: 4,
    };

    /// The words a history label and the recipe row use for each field, with its declared decimals
    /// and sign: an HSL field by its range and property, a grading field by its wheel and
    /// property, Blending and Balance by themselves; and the documented wheel and group labels.
    /// The rules that choose a label are the shared field-patch rules.
    #[test]
    fn each_field_and_wheel_is_named_by_its_own_history_words() {
        let module = MixerModule::new();
        for (parameters, expected) in [
            (json!({"red-hue": 20.0}), "Red hue +20"),
            (json!({"aqua-luminance": -15.0}), "Aqua luminance -15"),
            (
                json!({"magenta-saturation": -100.0}),
                "Magenta saturation -100",
            ),
            (json!({"grade-shadows-hue": 210.0}), "Shadows hue 210"),
            (
                json!({"grade-global-saturation": 35.0}),
                "Global saturation 35",
            ),
            (
                json!({"grade-highlights-luminance": -20.0}),
                "Highlights luminance -20",
            ),
            (json!({"grade-blending": 70.0}), "Blending 70"),
            (json!({"grade-balance": 15.0}), "Balance +15"),
            (
                json!({"grade-shadows-hue": 120.0, "grade-shadows-saturation": 40.0}),
                "Shadows tint",
            ),
            (
                json!({"grade-midtones-hue": 30.0, "grade-midtones-saturation": 20.0,
                       "grade-midtones-luminance": 10.0}),
                "Midtones",
            ),
            (
                json!({"grade-global-hue": 0.0, "grade-global-saturation": 0.0,
                       "grade-global-luminance": 0.0}),
                "Reset Global",
            ),
        ] {
            let label = module.label(
                module.descriptor().action(SET_MIXER).unwrap(),
                &ActionInput {
                    action_id: SET_MIXER.to_owned(),
                    parameters: parameters.as_object().cloned().unwrap(),
                },
            );
            assert_eq!(label, expected, "{parameters}");
        }
    }

    fn compiled(payload: serde_json::Value, gpu_shape: bool) -> Vec<Arc<dyn PointwiseColor>> {
        let module = MixerModule::new();
        match module
            .compile(
                MIXER_EFFECT,
                MIXER_EFFECT_FORMAT,
                &payload,
                crate::CompileStage::exact(STAGE).shaped(gpu_shape),
            )
            .unwrap()
        {
            Processing::Color(operation) => operation.units().to_vec(),
            other => panic!("expected a colour operation, got {other:?}"),
        }
    }

    fn units(payload: serde_json::Value, gpu_shape: bool) -> Vec<String> {
        compiled(payload, gpu_shape)
            .iter()
            .map(|unit| unit.describe())
            .collect()
    }

    fn identity(payload: serde_json::Value, gpu_shape: bool) -> crate::OperationIdentity {
        let units = compiled(payload, gpu_shape);
        assert_eq!(units.len(), 1);
        units[0].identity()
    }

    /// A layer compiles to one unit holding each stage only when it changes a pixel, HSL first: a
    /// dormant hue, Blending or Balance compiles to nothing, and the GPU shape holds the unit with
    /// neither stage.
    #[test]
    fn each_stage_compiles_only_when_it_changes_a_pixel() {
        // The unit holds the strength the slider's response gives.
        let red = RESPONSES.strength("red-hue", 20.0);
        assert_eq!(
            units(json!({"red-hue": 20.0}), false),
            [format!("mixer(red-hue:{red:+})")]
        );
        assert_eq!(
            units(json!({"grade-midtones-saturation": 20.0}), false),
            ["mixer(grade-midtones-saturation:+20)"]
        );
        assert_eq!(
            units(json!({"grade-shadows-luminance": -5.0}), false),
            ["mixer(grade-shadows-luminance:-5)"]
        );
        assert_eq!(
            units(
                json!({"red-hue": 20.0, "grade-global-saturation": 5.0}),
                false
            ),
            [format!(
                "mixer(red-hue:{red:+}, grade-global-saturation:+5)"
            )]
        );
        assert!(
            units(
                json!({"grade-shadows-hue": 200.0, "grade-blending": 0.0, "grade-balance": 40.0}),
                false
            )
            .is_empty()
        );
        assert_eq!(units(json!({}), true), ["mixer(neutral)"]);
        assert_eq!(
            units(json!({"grade-shadows-hue": 200.0}), true),
            ["mixer(neutral)"]
        );
    }

    /// The compiled unit's identity is its stage flags and coefficients: a dormant grading edit
    /// changes none of it, while a Blending the active grading reads does.
    #[test]
    fn a_dormant_edit_keeps_the_identity() {
        let with = |base: &serde_json::Value, extra: serde_json::Value| {
            let mut payload = base.as_object().unwrap().clone();
            payload.extend(extra.as_object().unwrap().clone());
            serde_json::Value::Object(payload)
        };
        let dormant =
            json!({"grade-shadows-hue": 200.0, "grade-blending": 10.0, "grade-balance": 40.0});
        let hsl = json!({"red-hue": 20.0});
        for gpu_shape in [false, true] {
            assert_eq!(
                identity(with(&hsl, dormant.clone()), gpu_shape),
                identity(hsl.clone(), gpu_shape)
            );
        }
        assert_eq!(identity(dormant, true), identity(json!({}), true));
        let grade = json!({"grade-midtones-saturation": 20.0});
        assert_eq!(
            identity(with(&grade, json!({"grade-shadows-hue": 200.0})), false),
            identity(grade.clone(), false)
        );
        assert_ne!(
            identity(with(&grade, json!({"grade-blending": 10.0})), false),
            identity(grade, false)
        );
    }

    /// The wheel table is in the grading unit's wheel order, each label is its id read as a
    /// word, and only Global is not tonal.
    #[test]
    fn the_wheel_table_follows_the_grading_units_wheel_order() {
        assert_eq!(WHEELS.map(|wheel| wheel.id), grade::WHEEL_NAMES);
        assert!(
            WHEELS
                .iter()
                .all(|wheel| title_case(wheel.id) == wheel.label)
        );
        assert_eq!(WHEELS.map(|wheel| wheel.tonal), [true, true, true, false]);
    }
}
