//! Lateral fringe removal, lens vignetting, defringe, manual noise reduction and capture sharpening, before the pointwise colour run.
//! The independent reference and measured limits are frozen in `docs/design/detail-study.md`.

mod defringe;
mod denoise;
mod falloff;
mod filters;
mod fringes;
mod gpu;
mod lateral;
#[cfg(feature = "qualification")]
pub mod qualification;
mod sharpen;

pub(crate) use gpu::DETAIL_PROGRAM;
#[cfg(test)]
pub(crate) use gpu::functions as gpu_functions;

#[cfg(test)]
mod oracle;

use super::{
    ActionInput, ActionPlan, CompileStage, Control, EffectStage, Processing, RailDecoration,
    RangeControl, SpatialOperation, SpatialUnit, StageContext,
    field_patch::{Field, FieldPatch, FieldPatchModule, Group, Spec, Values},
    lens::LENS_MODULE,
};
use crate::Error;
use serde_json::{Map, Value};
use std::sync::Arc;

/// The module, whose section also draws AI noise reduction ([`super::denoise`]).
pub(super) const DETAIL_MODULE: &str = "luxforge.detail";
pub const DETAIL_EFFECT: &str = "luxforge.detail.adjust";
const SHARPENING: &str = "sharpening";
const RADIUS: &str = "radius";
/// The Radius field's largest value: the largest full-resolution sigma sharpening's blur takes.
const RADIUS_MAX: f64 = 3.0;
const SHARPEN_DETAIL: &str = "sharpen-detail";
const SHARPEN_MASKING: &str = "sharpen-masking";
const LUMINANCE: &str = "luminance";
const LUMINANCE_DETAIL: &str = "luminance-detail";
const COLOUR: &str = "colour";
const COLOUR_DETAIL: &str = "colour-detail";
const RED_SHIFT: &str = "red-shift";
const RED_SHIFT_CURVE: &str = "red-shift-curve";
const BLUE_SHIFT: &str = "blue-shift";
const BLUE_SHIFT_CURVE: &str = "blue-shift-curve";
const VIGNETTING: &str = "vignetting";
const VIGNETTING_MIDPOINT: &str = "vignetting-midpoint";
const PURPLE_FRINGE: &str = "purple-fringe";
const PURPLE_FROM: &str = "purple-fringe-from";
const PURPLE_TO: &str = "purple-fringe-to";
const GREEN_FRINGE: &str = "green-fringe";
const GREEN_FROM: &str = "green-fringe-from";
const GREEN_TO: &str = "green-fringe-to";

/// The fields that undo what a lens does, which Lens correction's section draws and its reset
/// clears ([`super::lens`]).
pub(super) const LENS_FIELDS: [&str; 12] = [
    RED_SHIFT,
    RED_SHIFT_CURVE,
    BLUE_SHIFT,
    BLUE_SHIFT_CURVE,
    VIGNETTING,
    VIGNETTING_MIDPOINT,
    PURPLE_FRINGE,
    PURPLE_FROM,
    PURPLE_TO,
    GREEN_FRINGE,
    GREEN_FROM,
    GREEN_TO,
];

/// The hues each fringe colour's range runs over, evenly from 0 to 100, as sRGB codes.
const PURPLE_RAIL: [[u8; 3]; 6] = [
    [4, 125, 241],
    [96, 105, 255],
    [144, 79, 254],
    [190, 5, 244],
    [214, 2, 189],
    [228, 1, 135],
];
const GREEN_RAIL: [[u8; 3]; 6] = [
    [254, 106, 0],
    [199, 150, 8],
    [134, 176, 9],
    [8, 186, 135],
    [13, 179, 193],
    [31, 166, 255],
];

#[derive(Debug, Default)]
pub(crate) struct Detail;
pub(crate) type DetailModule = FieldPatchModule<Detail>;

fn field(
    name: &'static str,
    label: &str,
    history: &str,
    default: f64,
    max: f64,
    notes: &str,
) -> Field {
    Field::slider(name, label, notes)
        .range(0.0, max)
        .default(default)
        .zero(0.0)
        .history(history)
}

/// One end of a fringe colour's hue range, on Lightroom's 0 to 100 slider.
fn hue(name: &'static str, label: &str, default: f64, amount: &str, ends: &str) -> Field {
    Field::slider(
        name,
        label,
        format!("Takes effect when {amount} is above 0: one end of the hues that fade, {ends}; the two ends may be in either order"),
    )
    .range(0.0, 100.0)
    .default(default)
    .history(label)
}

/// The two ends of a fringe colour's hue range as one band over its hues.
fn hues(label: &str, from: &str, to: &str, stops: [[u8; 3]; 6]) -> Control {
    Control::Range(RangeControl {
        action: fringes::SET_DETAIL.to_owned(),
        low: from.to_owned(),
        high: to.to_owned(),
        low_feather: None,
        high_feather: None,
        label: label.to_owned(),
        rail: Some(RailDecoration::Gradient {
            stops: stops.to_vec(),
        }),
    })
}

/// One of the lateral shift's fields: ten-thousandths of the half-diagonal, either way.
fn shift(name: &'static str, label: &str, notes: &str) -> Field {
    Field::slider(name, label, notes)
        .range(-lateral::SHIFT_MAX, lateral::SHIFT_MAX)
        .default(0.0)
        .step(0.1)
        .precision(1)
        .zero(0.0)
        .history(label)
}

impl FieldPatch for Detail {
    fn spec() -> Spec {
        Spec::new(DETAIL_MODULE, "Detail", "Judge fine detail at 100%", DETAIL_EFFECT, EffectStage::Restoration)
            .maskable()
            .set_notes("merges the named Detail fields into one layer per target before the colour run; omitted fields keep their stored values; lateral fringe removal precedes lens vignetting, which precedes defringe, which precedes noise reduction, which precedes capture sharpening; a patch that changes nothing is a reported no-op")
            .fields([
                field(SHARPENING,"Amount","Sharpening",0.0,150.0,"capture-sharpening gain; zero is off"),
                Field::slider(RADIUS,"Radius","Takes effect when Amount is above 0")
                    .range(0.5,RADIUS_MAX).default(1.0).step(0.1).precision(1).unit("px").history("Sharpen radius"),
                field(SHARPEN_DETAIL,"Detail","Sharpen detail",25.0,100.0,"Takes effect when Amount is above 0"),
                field(SHARPEN_MASKING,"Masking","Sharpen masking",0.0,100.0,"Takes effect when Amount is above 0"),
                field(LUMINANCE,"Luminance","Luminance noise",0.0,100.0,"lightness-noise suppression; zero is off"),
                field(LUMINANCE_DETAIL,"Luminance detail","Luminance noise detail",50.0,100.0,"Takes effect when Luminance is above 0"),
                field(COLOUR,"Colour","Colour noise",0.0,100.0,"chroma-noise suppression; zero is off"),
                field(COLOUR_DETAIL,"Colour detail","Colour noise detail",50.0,100.0,"Takes effect when Colour is above 0"),
                shift(RED_SHIFT,"Red\u{2013}cyan","How far red lies outward of green at the picture's corners, which is taken back, in ten-thousandths of half the diagonal; zero is off"),
                shift(RED_SHIFT_CURVE,"Red\u{2013}cyan curve","How far red's shift leaves a straight line between the centre and the corners; zero is a shift in proportion to the distance"),
                shift(BLUE_SHIFT,"Blue\u{2013}yellow","How far blue lies outward of green at the picture's corners, which is taken back, in ten-thousandths of half the diagonal; zero is off"),
                shift(BLUE_SHIFT_CURVE,"Blue\u{2013}yellow curve","How far blue's shift leaves a straight line between the centre and the corners; zero is a shift in proportion to the distance"),
                Field::slider(VIGNETTING,"Amount","Gives back the light the lens loses toward the picture's corners before the crop; positive brightens them, by two stops at 100, and negative darkens them; zero is off")
                    .history("Lens vignetting").zero(0.0),
                field(VIGNETTING_MIDPOINT,"Midpoint","Lens vignetting midpoint",50.0,100.0,"Takes effect when Amount is not 0: low reaches toward the centre, high keeps to the corners"),
                field(PURPLE_FRINGE,"Purple","Purple fringe",0.0,defringe::AMOUNT_MAX,"Fades purple and magenta fringes within 3 pixels of a strong edge; zero is off"),
                hue(PURPLE_FROM,"Purple from",30.0,"Purple","0 blue to 100 pink"),
                hue(PURPLE_TO,"Purple to",70.0,"Purple","0 blue to 100 pink"),
                field(GREEN_FRINGE,"Green","Green fringe",0.0,defringe::AMOUNT_MAX,"Fades green fringes within 3 pixels of a strong edge; zero is off"),
                hue(GREEN_FROM,"Green from",40.0,"Green","0 orange to 100 blue"),
                hue(GREEN_TO,"Green to",60.0,"Green","0 orange to 100 blue"),
            ])
            .group(Group::new("Sharpening",[SHARPENING,RADIUS,SHARPEN_DETAIL,SHARPEN_MASKING]))
            .group(Group::new("Noise reduction",[LUMINANCE,LUMINANCE_DETAIL,COLOUR,COLOUR_DETAIL]))
            .group(Group::new("Colour fringes",[RED_SHIFT,RED_SHIFT_CURVE,BLUE_SHIFT,BLUE_SHIFT_CURVE]).per_photo().in_section(LENS_MODULE)
                .extra(Control::action(fringes::ID,"Auto").action_style(crate::ActionStyle::GroupHeader)))
            .group(Group::new("Lens vignetting",[VIGNETTING,VIGNETTING_MIDPOINT]).per_photo().in_section(LENS_MODULE))
            .group(Group::new("Defringe",[PURPLE_FRINGE,PURPLE_FROM,PURPLE_TO,GREEN_FRINGE,GREEN_FROM,GREEN_TO]).in_section(LENS_MODULE)
                .after(PURPLE_TO,hues("Purple hues",PURPLE_FROM,PURPLE_TO,PURPLE_RAIL))
                .after(GREEN_TO,hues("Green hues",GREEN_FROM,GREEN_TO,GREEN_RAIL)))
            .action(fringes::descriptor())
            .query(fringes::query_descriptor())
            .collapsed()
    }

    fn plan_extra(
        &self,
        input: &ActionInput,
        context: &StageContext<'_>,
    ) -> Result<ActionPlan, Error> {
        fringes::plan(input, context)
    }

    fn query(
        &self,
        _: &str,
        _: &Map<String, Value>,
        context: &StageContext<'_>,
    ) -> Result<Value, Error> {
        fringes::query(context)
    }

    fn compile(&self, values: &Values<'_>, at: CompileStage) -> Result<Processing, Error> {
        if ![at.scale.x, at.scale.y]
            .iter()
            .all(|s| s.is_finite() && *s > 0.0 && *s <= 1.0)
        {
            return Err(Error::resource_limit(
                "Detail sampling scales must be finite and in (0, 1]",
            ));
        }
        // The CPU omits a unit at zero, and noise reduction's coarsest level while Colour is zero.
        // The GPU shape holds both units and every level, a zero one changing nothing, so a drag
        // across zero keeps one program sequence (`CompileStage::gpu_shape`).
        let every = at.gpu_shape;
        let mut units: Vec<Arc<dyn SpatialUnit>> = Vec::with_capacity(5);
        // The corrections few photographs take are no part of the shape a drag holds ready: leaving
        // zero plans each once.
        let shift = |shift, curve| lateral::Shift {
            shift: values.number(shift),
            curve: values.number(curve),
        };
        let (red, blue) = (
            shift(RED_SHIFT, RED_SHIFT_CURVE),
            shift(BLUE_SHIFT, BLUE_SHIFT_CURVE),
        );
        if let Some(unit) = lateral::unit(red, blue, at.stage) {
            units.push(Arc::new(unit));
        }
        let vignetting = values.number(VIGNETTING);
        if vignetting != 0.0 {
            units.push(Arc::new(falloff::Falloff::new(
                vignetting,
                values.number(VIGNETTING_MIDPOINT),
                at.stage,
            )));
        }
        let fringe = |amount, from, to| defringe::Fringe {
            amount: values.number(amount),
            hues: [values.number(from), values.number(to)],
        };
        let purple = fringe(PURPLE_FRINGE, PURPLE_FROM, PURPLE_TO);
        let green = fringe(GREEN_FRINGE, GREEN_FROM, GREEN_TO);
        if purple.amount != 0.0 || green.amount != 0.0 {
            units.push(Arc::new(defringe::Defringe::new(purple, green, at.scale)));
        }
        let (luminance, colour) = (values.number(LUMINANCE), values.number(COLOUR));
        let (luminance_detail, colour_detail) = (
            values.number(LUMINANCE_DETAIL),
            values.number(COLOUR_DETAIL),
        );
        if every {
            units.push(Arc::new(denoise::Denoise::every_level(
                luminance,
                luminance_detail,
                colour,
                colour_detail,
                at.scale,
            )));
        } else if luminance != 0.0 || colour != 0.0 {
            units.push(Arc::new(denoise::Denoise::new(
                luminance,
                luminance_detail,
                colour,
                colour_detail,
                at.scale,
            )));
        }
        let sharpening = values.number(SHARPENING);
        if every || sharpening != 0.0 {
            units.push(Arc::new(sharpen::Sharpen::new(
                sharpening,
                values.number(RADIUS),
                values.number(SHARPEN_DETAIL),
                values.number(SHARPEN_MASKING),
                at.scale,
            )));
        }
        Ok(Processing::Spatial(SpatialOperation::new(units)?))
    }
}
