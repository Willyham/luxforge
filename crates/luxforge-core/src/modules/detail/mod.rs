//! Defringe, manual noise reduction and capture sharpening, before the pointwise colour run.
//! The independent reference and measured limits are frozen in `docs/design/detail-study.md`.

mod defringe;
mod denoise;
mod filters;
mod gpu;
#[cfg(feature = "qualification")]
pub mod qualification;
mod sharpen;

pub(crate) use gpu::DETAIL_PROGRAM;
#[cfg(test)]
pub(crate) use gpu::functions as gpu_functions;

#[cfg(test)]
mod oracle;

use super::{
    CompileStage, EffectStage, Processing, SpatialOperation, SpatialUnit,
    field_patch::{Field, FieldPatch, FieldPatchModule, Group, Spec, Values},
};
use crate::Error;
use std::sync::Arc;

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
const PURPLE_FRINGE: &str = "purple-fringe";
const GREEN_FRINGE: &str = "green-fringe";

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

impl FieldPatch for Detail {
    fn spec() -> Spec {
        Spec::new("luxforge.detail", "Detail", "Judge fine detail at 100%", DETAIL_EFFECT, EffectStage::Restoration)
            .maskable()
            .set_notes("merges the named Detail fields into one layer per target before the colour run; omitted fields keep their stored values; defringe precedes noise reduction, which precedes capture sharpening; a patch that changes nothing is a reported no-op")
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
                field(PURPLE_FRINGE,"Purple","Purple fringe",0.0,defringe::AMOUNT_MAX,"Fades purple and magenta fringes within 3 pixels of a strong edge; zero is off"),
                field(GREEN_FRINGE,"Green","Green fringe",0.0,defringe::AMOUNT_MAX,"Fades green fringes within 3 pixels of a strong edge; zero is off"),
            ])
            .group(Group::new("Sharpening",[SHARPENING,RADIUS,SHARPEN_DETAIL,SHARPEN_MASKING]))
            .group(Group::new("Noise reduction",[LUMINANCE,LUMINANCE_DETAIL,COLOUR,COLOUR_DETAIL]))
            .group(Group::new("Defringe",[PURPLE_FRINGE,GREEN_FRINGE]))
            .collapsed()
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
        let mut units: Vec<Arc<dyn SpatialUnit>> = Vec::with_capacity(3);
        // Defringe is a correction few photographs take, so it is no part of the shape a drag holds
        // ready: leaving zero plans it once.
        let (purple, green) = (values.number(PURPLE_FRINGE), values.number(GREEN_FRINGE));
        if purple != 0.0 || green != 0.0 {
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
