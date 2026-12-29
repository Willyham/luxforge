//! Manual keystone on the fixed covered canvas. The host owns the mapping and resample;
//! the module owns integer field patches and exact orientation carry.
mod guided;
mod upright;

use super::{
    ActionInput, ActionPlan, Control, EffectStage, ParameterDescriptor, Processing, Stage,
    StageContext,
    field_patch::{Field, FieldPatch, FieldPatchModule, Group, Spec, Values},
};
use crate::{Error, Orientation, render::MAX_PERSPECTIVE_TURN};
use serde_json::{Map, Value, json};

pub const PERSPECTIVE_EFFECT: &str = "luxforge.perspective";

/// Where the Perspective layer is or would be put, and where the layers after it start.
fn place(context: &StageContext<'_>) -> Result<(usize, usize), Error> {
    Ok(match context.own_layer(PERSPECTIVE_EFFECT)? {
        Some((index, _)) => (index, index + 1),
        None => {
            let index = context.insertion_index_for(PERSPECTIVE_EFFECT);
            (index, index)
        }
    })
}

#[derive(Debug, Default)]
pub(crate) struct Perspective;
pub(crate) type PerspectiveModule = FieldPatchModule<Perspective>;
impl FieldPatch for Perspective {
    fn spec() -> Spec {
        let [auto, full] = upright::descriptors();
        let [find_auto, find_full] = upright::query_descriptors();
        Spec::new("luxforge.perspective","Perspective","Keystone correction",PERSPECTIVE_EFFECT,EffectStage::Geometry)
            .order(4).presettable(false)
            .fields([("horizontal","Horizontal"),("vertical","Vertical")].map(|(name,label)|
                Field::new(ParameterDescriptor::integer(name,-100,100).default(0).step(1.0).precision(0).notes("manual keystone amount; positive values compress the right or bottom side"),label)))
            .fields([Field::new(ParameterDescriptor::number("rotate",-MAX_PERSPECTIVE_TURN,MAX_PERSPECTIVE_TURN).default(0.0).step(0.1).fine_step(0.05).precision(2).unit("deg").notes("turn after the keystone, about the centre; positive turns the image clockwise on screen, and the photograph is zoomed to keep covering the frame"),"Rotate")])
            .group(Group::new("Upright",[])
                .extra(Control::action(upright::ID, "Auto"))
                .extra(Control::action(upright::FULL, "Full"))
                .extra(guided::picker()))
            .group(Group::new("Transform",["horizontal","vertical","rotate"]))
            .action(auto)
            .action(full)
            .action(guided::descriptor())
            .canvas(guided::canvas())
            .query(find_auto)
            .query(find_full)
            .collapsed()
    }
    fn plan_extra(
        &self,
        input: &ActionInput,
        context: &StageContext<'_>,
    ) -> Result<ActionPlan, Error> {
        if input.action_id == guided::ID {
            return guided::plan(input, context);
        }
        upright::plan(input, context)
    }
    fn query(
        &self,
        query_id: &str,
        _: &Map<String, Value>,
        context: &StageContext<'_>,
    ) -> Result<Value, Error> {
        upright::query(query_id, context)
    }
    fn compile(&self, values: &Values<'_>, at: crate::CompileStage) -> Result<Processing, Error> {
        let stage = at.stage;
        Ok(Processing::Warp(super::WarpStep::perspective(
            values.number("horizontal") as i64,
            values.number("vertical") as i64,
            values.number("rotate"),
            stage,
        )?))
    }
    fn carry(
        &self,
        values: &Values<'_>,
        _: Stage,
        orientation: Orientation,
    ) -> Result<Option<Value>, Error> {
        let mut h = values.number("horizontal") as i64;
        let mut v = values.number("vertical") as i64;
        // A quarter turn keeps the angle and a reflection reverses it.
        let mut rotate = values.number("rotate");
        let base = (h, v, rotate);
        if orientation.mirror {
            rotate = -rotate;
            h = -h;
        }
        for _ in 0..orientation.turns {
            (h, v) = (-v, h);
        }
        if (h, v, rotate) == base {
            return Ok(None);
        }
        let mut payload = json!({});
        if h != 0 {
            payload["horizontal"] = json!(h);
        }
        if v != 0 {
            payload["vertical"] = json!(v);
        }
        if rotate != 0.0 {
            payload["rotate"] = json!(rotate);
        }
        Ok(Some(payload))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EFFECT_FORMAT, modules::ToolModule};
    #[test]
    fn perspective_is_not_presettable_and_has_integer_limits() {
        let m = PerspectiveModule::new();
        let a = m.descriptor().action("set-perspective").unwrap();
        assert!(a.patch);
        assert!(!a.preset);
        assert_eq!(
            a.parameter("rotate").unwrap().kind,
            super::super::ParameterKind::Number {
                min: -10.0,
                max: 10.0
            }
        );
        for p in a.parameters.iter().filter(|p| p.name != "rotate") {
            assert_eq!(
                p.kind,
                super::super::ParameterKind::Integer {
                    min: -100,
                    max: 100
                }
            );
        }
        assert!(m.descriptor().collapsed);
    }
    #[test]
    fn perspective_carry_conjugates_all_eight_orientations() {
        let m = PerspectiveModule::new();
        let expected = [
            (false, 0, (40, -25)),
            (false, 1, (25, 40)),
            (false, 2, (-40, 25)),
            (false, 3, (-25, -40)),
            (true, 0, (-40, -25)),
            (true, 1, (25, -40)),
            (true, 2, (40, 25)),
            (true, 3, (-25, 40)),
        ];
        for (mirror, turns, (h, v)) in expected {
            let original = json!({"horizontal":40,"vertical":-25,"rotate":1.5});
            let out = m
                .carry(
                    PERSPECTIVE_EFFECT,
                    EFFECT_FORMAT,
                    &original,
                    Stage {
                        width: 6000,
                        height: 4000,
                    },
                    Orientation { mirror, turns },
                )
                .unwrap()
                .unwrap_or(original);
            let rotate = if mirror { -1.5 } else { 1.5 };
            assert_eq!(out, json!({"horizontal":h,"vertical":v,"rotate":rotate}));
        }
    }
    #[test]
    fn neutral_perspective_is_exact_geometry() {
        let m = PerspectiveModule::new();
        let s = Stage {
            width: 6000,
            height: 4000,
        };
        assert_eq!(
            m.compile(
                PERSPECTIVE_EFFECT,
                EFFECT_FORMAT,
                &json!({}),
                crate::CompileStage::exact(s)
            )
            .unwrap(),
            Processing::ExactGeometry(super::super::ExactGeometry::identity(s.width, s.height))
        );
    }
}
