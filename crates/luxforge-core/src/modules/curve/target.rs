//! Drag on photo: which region slider moves the tone under a point of the photograph
//! (`docs/design/tone-curve.md`, "Drag on photo").
use super::{CURVE_EFFECT, REGIONS, SET_CURVE, SPLITS, region::Regions};
use crate::{
    ActionDescriptor, CanvasInteraction, Control, Error, ParameterDescriptor, StageContext,
    colour::{luma, srgb::encode_f32},
    modules::colour_patch,
};
use serde_json::{Map, Value, json};

pub(super) const ID: &str = "curve-region-sample";

const LABEL: &str = "Drag on photo";

pub(super) fn picker() -> Control {
    Control::picker(LABEL).into()
}

pub(super) fn canvas() -> CanvasInteraction {
    CanvasInteraction::SampleApply {
        query: ID.into(),
        x: "x".into(),
        y: "y".into(),
        action: SET_CURVE.into(),
        title: LABEL.into(),
        shortcut: None,
        icon: None,
        drag: true,
    }
}

pub(super) fn query_descriptor() -> ActionDescriptor {
    ActionDescriptor {
        parameters: ["x", "y"]
            .map(|name| {
                ParameterDescriptor::pixel_coordinate(name).notes(format!(
                    "the {name} coordinate, in pixels of the stage the Tone curve layer receives: the content stage, the source after EXIF orientation plus any layer before it. Map a rendered pixel to it with render.locate"
                ))
            })
            .into(),
        ..ActionDescriptor::new(
            ID,
            "Tone region under a point",
            "names the Tone curve region the tone at a content pixel lies in, from the mean of a 5x5 patch of the stage the layer receives, clipped at that stage's edges: tone is its encoded luminance in percent, and fields the one set-curve region slider that moves it, by the splits the layer holds. It reads before the layer, so the answer does not depend on the region sliders' own values. A point outside the stage is refused with its reason; nothing is committed",
        )
    }
}

pub(super) fn query(
    parameters: &Map<String, Value>,
    context: &StageContext<'_>,
) -> Result<Value, Error> {
    let own = context.own_layer(CURVE_EFFECT)?;
    let index = own.map_or_else(
        || context.insertion_index_for(CURVE_EFFECT),
        |(index, _)| index,
    );
    let colour = colour_patch::linear_mean(ID, parameters, index, context)?;
    let tone = f64::from(encode_f32(luma::rec709(colour))).clamp(0.0, 1.0);
    let held = Regions {
        values: [0.0; 4],
        splits: SPLITS.map(|(name, _, _, _, _, default)| {
            own.and_then(|(_, layer)| layer.payload[name].as_f64())
                .unwrap_or(default)
        }),
    };
    // `REGIONS` runs from light to dark.
    let field = REGIONS[REGIONS.len() - 1 - held.holding(tone)].0;
    Ok(json!({"tone": (tone * 1000.0).round() / 10.0, "fields": [field]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Layer, ModuleRegistry, Stage, ToolModule,
        modules::{FixedStage, check_parameters, curve::CurveModule},
    };

    fn field(code: u8, payload: Option<Value>) -> Value {
        let stage = FixedStage::new(Stage {
            width: 20,
            height: 10,
        })
        .reading([code, code, code, 255]);
        let layers: Vec<Layer> = payload
            .map(|payload| Layer::new(CURVE_EFFECT, payload))
            .into_iter()
            .collect();
        let module = CurveModule::new();
        let declared = module.descriptor().query(ID).expect("a declared query");
        let parameters = check_parameters(declared, &json!({"x": 5, "y": 5})).unwrap();
        module
            .query(
                ID,
                &parameters,
                &stage.context(&layers, &ModuleRegistry::builtin()),
            )
            .unwrap()["fields"][0]
            .clone()
    }

    #[test]
    fn a_tone_names_the_slider_of_the_region_the_splits_put_it_in() {
        for (code, name) in [
            (0, "region-shadows"),
            (50, "region-shadows"),
            (90, "region-darks"),
            (160, "region-lights"),
            (255, "region-highlights"),
        ] {
            assert_eq!(field(code, None), name, "{code}");
        }
        let moved = json!({"region-shadows": 40.0, "region-shadow-split": 40.0});
        assert_eq!(field(90, Some(moved)), "region-shadows");
    }
}
