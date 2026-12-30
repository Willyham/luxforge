//! The model Auto solves through, built once from the stack: the global Basic layer at candidate
//! values, then the global Look layers after it, compiled by their own modules.
use super::{
    AutoToneReport, AutoToneTargets, AutoToneValues, ExposureSearch, solve_with_exposure_search,
};
use crate::{
    BASIC_EFFECT, Cancel, ColorOperation, CompileStage, Error, LOOK_EFFECT, Layer, ModuleRegistry,
    Processing, tiles::SampleGrid,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// What Auto evaluates a candidate through: Basic's stored payload, whose white balance it keeps,
/// with the eight Auto fields replaced, then the compiled units of every global Look layer after
/// Basic, then the output boundary's clamp. A Look before Basic is part of the analysed input, not
/// of this model. The Exposure search is monotone only when every later layer's module declares
/// its luminance response monotonic for its payload ([`crate::ToolModule::monotonic_luminance`]).
pub struct ForwardModel<'a> {
    registry: &'a ModuleRegistry,
    stage: CompileStage,
    basic: Map<String, Value>,
    downstream: Vec<ColorOperation>,
    looks: [u8; 32],
    search: ExposureSearch,
    used: Vec<&'static str>,
    omitted: BTreeMap<(String, bool), usize>,
}

/// The forward model of the global Basic layer at `index` in `layers`, or of the one a commit
/// would insert there when `layers[index]` is not it, compiled at `stage`, the stage Basic
/// receives. Reads payloads and compiles pointwise units only; renders nothing.
pub fn forward_model<'a>(
    registry: &'a ModuleRegistry,
    layers: &[Layer],
    index: usize,
    stage: CompileStage,
) -> Result<ForwardModel<'a>, Error> {
    let global = |layer: &Layer, effect: &str| layer.effect_id == effect && layer.mask.is_none();
    let (mut basic, after) = match layers.get(index) {
        Some(layer) if global(layer, BASIC_EFFECT) => (
            layer.payload.as_object().cloned().unwrap_or_default(),
            index + 1,
        ),
        _ => (Map::new(), index),
    };
    // Every candidate overwrites these fields. Discard them once, before either
    // compiling candidates or identifying the model a solve depends on.
    for field in super::FIELDS {
        basic.remove(field);
    }
    let later = layers.get(after..).unwrap_or_default();
    let mut looks = Sha256::new();
    let mut downstream = Vec::new();
    let mut search = ExposureSearch::Monotone;
    let mut omitted: BTreeMap<(String, bool), usize> = BTreeMap::new();
    for layer in later {
        if !global(layer, LOOK_EFFECT) {
            *omitted
                .entry((layer.effect_id.clone(), layer.mask.is_some()))
                .or_default() += 1;
            continue;
        }
        let (module, _) = registry
            .effect(LOOK_EFFECT)
            .ok_or_else(|| Error::incompatible("Auto tone's Look provider is unavailable"))?;
        if !module.monotonic_luminance(LOOK_EFFECT, layer.effect_format, &layer.payload)? {
            search = ExposureSearch::CoarseToFine;
        }
        let Processing::Color(unit) =
            module.compile(LOOK_EFFECT, layer.effect_format, &layer.payload, stage)?
        else {
            return Err(Error::internal("the Look did not compile to colour"));
        };
        serde_json::to_writer(&mut looks, &(layer.effect_format, &layer.payload))
            .map_err(|error| Error::internal(error.to_string()))?;
        downstream.push(unit);
    }
    let used = if downstream.is_empty() {
        vec![BASIC_EFFECT]
    } else {
        vec![BASIC_EFFECT, LOOK_EFFECT]
    };
    // Basic's scene unit applies plain gains over a RAW photo's scene-referred development, as
    // the registry compiles it when a source-stage layer leads the stack.
    let scene_referred = index > 0
        && layers.first().is_some_and(|first| {
            registry
                .effect(&first.effect_id)
                .is_some_and(|(_, effect)| effect.stage == crate::EffectStage::Source)
        });
    let stage = stage.over_scene(scene_referred);
    Ok(ForwardModel {
        registry,
        stage,
        basic,
        downstream,
        looks: looks.finalize().into(),
        search,
        used,
        omitted,
    })
}

impl ForwardModel<'_> {
    /// The Exposure search this model permits.
    pub fn search(&self) -> ExposureSearch {
        self.search
    }

    /// The units a candidate is evaluated through, in order: Basic at `values`, then the Looks, then
    /// Basic's rendered tail.
    pub fn compile(&self, values: AutoToneValues) -> Result<Vec<ColorOperation>, Error> {
        let (module, _) = self
            .registry
            .effect(BASIC_EFFECT)
            .ok_or_else(|| Error::incompatible("Auto tone's Basic provider is unavailable"))?;
        let mut payload = self.basic.clone();
        payload.extend(values.fields());
        let Processing::Color(basic) = module.compile(
            BASIC_EFFECT,
            crate::current_effect_format(BASIC_EFFECT),
            &Value::Object(payload),
            self.stage,
        )?
        else {
            return Err(Error::internal("Basic did not compile to colour"));
        };
        // Basic's rendered tail follows the Looks, as the registry places it on a scene-referred
        // stack (`docs/design/basic-local-tone.md`); without a Look it follows Basic directly.
        let (basic, tail) = basic.split_tail();
        let mut units = Vec::with_capacity(2 + self.downstream.len());
        units.push(basic);
        units.extend(self.downstream.iter().cloned());
        units.extend(tail);
        Ok(units)
    }

    /// The solve inputs besides the immutable grid. Layer identities and omitted layers
    /// can change the explanation, which the query builds afresh, but never the solver.
    pub(super) fn report_key(&self, targets: AutoToneTargets) -> Result<[u8; 32], Error> {
        let stage = self.stage;
        let mut digest = Sha256::new();
        serde_json::to_writer(
            &mut digest,
            &(
                super::ALGORITHM,
                targets,
                self.search,
                &self.basic,
                self.looks,
                (stage.stage.width, stage.stage.height),
                (stage.full.width, stage.full.height),
                (stage.scale.x.to_bits(), stage.scale.y.to_bits()),
                stage.gpu_shape,
                stage.scene_referred,
                stage.scene_white.map(f64::to_bits),
            ),
        )
        .map_err(|error| Error::internal(error.to_string()))?;
        Ok(digest.finalize().into())
    }

    /// Solve `sample` through this model with its Exposure search.
    pub fn solve(
        &self,
        sample: &SampleGrid,
        targets: AutoToneTargets,
        cancel: &Cancel,
    ) -> Result<AutoToneReport, Error> {
        solve_with_exposure_search(
            sample,
            targets,
            |values| self.compile(values),
            self.search,
            cancel,
        )
    }

    /// The explanation's account of the model: the effects it used, and every later layer it left
    /// out, by effect and whether it is masked.
    pub fn explanation(&self) -> Value {
        json!({
            "used": self.used,
            "omitted": self.omitted.iter().map(|((effect, masked), count)| json!({"effect": effect, "masked": masked, "count": count})).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests;
