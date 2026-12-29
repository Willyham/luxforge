//! Drag on photo: which sliders move the colour under a point of the photograph
//! (`docs/design/presence-mixer-vignette.md`, "Drag on photo").
use super::{GREY_FIELDS, HSL_FIELDS, MIXER_EFFECT, MONOCHROME, SET_MIXER, unit};
use crate::{
    ActionDescriptor, CanvasInteraction, Control, Error, ParameterDescriptor, StageContext,
    colour::oklab, modules::colour_patch,
};
use serde_json::{Map, Value, json};

pub(super) const ID: &str = "mixer-range-sample";

const LABEL: &str = "Drag on photo";

pub(super) fn picker() -> Control {
    Control::picker(LABEL).into()
}

pub(super) fn canvas() -> CanvasInteraction {
    CanvasInteraction::SampleApply {
        query: ID.into(),
        x: "x".into(),
        y: "y".into(),
        action: SET_MIXER.into(),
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
                    "the {name} coordinate, in pixels of the stage the Colour mixer layer receives: the content stage, the source after EXIF orientation plus any layer before it. Map a rendered pixel to it with render.locate"
                ))
            })
            .into(),
        ..ActionDescriptor::new(
            ID,
            "Colour range under a point",
            "names the Colour mixer range the colour at a content pixel belongs to most, from the mean of a 5x5 patch of the stage the layer receives, clipped at that stage's edges: range is its name, share its part of the colour from 0.5 to 1, the neighbouring range having the rest, and fields the set-mixer sliders that move it, saturation, hue, luminance, then its black and white mix, or that mix alone while black-and-white is on. It reads before the layer, so the answer does not depend on the mixer's own values. A patch too grey to have a hue and a point outside the stage are each refused with their reason; nothing is committed",
        )
    }
}

pub(super) fn query(
    parameters: &Map<String, Value>,
    context: &StageContext<'_>,
) -> Result<Value, Error> {
    let own = context.own_layer(MIXER_EFFECT)?;
    let index = own.map_or_else(
        || context.insertion_index_for(MIXER_EFFECT),
        |(index, _)| index,
    );
    let colour = colour_patch::mean(ID, parameters, index, context)?;
    if 100.0 * f64::from(oklab::chroma(colour)) < colour_patch::LEAST_CHROMA {
        return Err(Error::validation(
            "too grey: this place has no clear hue, so no colour range moves it",
        ));
    }
    let (range, share) = unit::strongest_range(colour);
    let count = unit::RANGE_COUNT;
    let grey = GREY_FIELDS[range];
    let monochrome = own.is_some_and(|(_, layer)| layer.payload[MONOCHROME] == json!(true));
    let fields = if monochrome {
        vec![grey]
    } else {
        vec![
            HSL_FIELDS[count + range],
            HSL_FIELDS[range],
            HSL_FIELDS[2 * count + range],
            grey,
        ]
    };
    Ok(json!({
        "range": unit::RANGE_NAMES[range],
        "share": (f64::from(share) * 100.0).round() / 100.0,
        "fields": fields,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Layer, ModuleRegistry, Stage, ToolModule,
        modules::{FixedStage, check_parameters, mixer::MixerModule},
    };

    fn asked(pixel: [u8; 3], payload: Option<Value>) -> Result<Value, Error> {
        let [r, g, b] = pixel;
        let stage = FixedStage::new(Stage {
            width: 20,
            height: 10,
        })
        .reading([r, g, b, 255]);
        let layers: Vec<Layer> = payload
            .map(|payload| Layer::new(MIXER_EFFECT, payload))
            .into_iter()
            .collect();
        let module = MixerModule::new();
        let declared = module.descriptor().query(ID).expect("a declared query");
        module.query(
            ID,
            &check_parameters(declared, &json!({"x": 5, "y": 5}))?,
            &stage.context(&layers, &ModuleRegistry::builtin()),
        )
    }

    /// Each range's own reference colour names that range whole, and its sliders with saturation
    /// first.
    #[test]
    fn a_reference_colour_names_its_own_range_and_sliders() {
        for (range, colour) in unit::RANGE_REFERENCE_CODES.into_iter().enumerate() {
            let name = unit::RANGE_NAMES[range];
            assert_eq!(
                asked(colour, None).expect("a clear hue"),
                json!({
                    "range": name,
                    "share": 1.0,
                    "fields": (["saturation", "hue", "luminance", "grey"]
                        .map(|property| format!("{name}-{property}"))),
                })
            );
        }
    }

    /// In black and white only the mix moves a colour, and a grey place names no range.
    #[test]
    fn black_and_white_names_the_mix_alone_and_a_grey_place_is_refused() {
        let answer = asked([0, 0, 255], Some(json!({"black-and-white": true}))).expect("a hue");
        assert_eq!(answer["fields"], json!(["blue-grey"]));
        let refused = asked([128, 128, 128], None).expect_err("a grey has no hue");
        assert!(refused.detail.starts_with("too grey:"), "{refused}");
    }
}
