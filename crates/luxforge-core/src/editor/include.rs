//! What a paste brings from its source photograph beside the settings ([`PastePart`]): the crop,
//! Perspective and the masks, planned into the same stack and so the same history entry.
use super::{
    AssetRecord, EditorService,
    plan::{Resolved, TargetView, edited},
};
use crate::{
    ComponentId, Error, MaskId, PERSPECTIVE_EFFECT, Recipe, SkippedSetting,
    modules::{
        ActionInput, CROP_EFFECT, LayerEdit, NewLayer, PastePart, Stage, crop_payload,
        not_applicable, paste_of, transferred,
    },
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

impl EditorService {
    /// `resolved` with the parts `input`'s origin includes, read from the entry it names; as it is
    /// for every other action. `recipe` is the stack the action was planned against.
    pub(super) fn include_parts(
        &self,
        asset: &AssetRecord,
        recipe: &Recipe,
        input: &ActionInput,
        resolved: Resolved,
    ) -> Result<Resolved, Error> {
        let origin = paste_of(input);
        let Some((source, entry, parts)) = origin.as_ref().and_then(|origin| origin.included())
        else {
            return Ok(resolved);
        };
        let from = self.head(source)?.asset;
        let entry = self.entry(source, entry)?;
        let theirs = &entry.snapshot.recipe;
        let Resolved {
            recipe: changed,
            mut skipped,
        } = resolved;
        let mut stack = changed.unwrap_or_else(|| recipe.clone());
        // Perspective first: the crop is made on the stage it leaves.
        if parts.contains(&PastePart::Perspective) {
            stack = self.include_perspective(asset, stack, theirs)?;
        }
        if parts.contains(&PastePart::Crop) {
            stack = self.include_crop(asset, stack, &from, theirs)?;
        }
        if parts.contains(&PastePart::Masks) {
            stack = self.include_masks(asset, stack, theirs, &mut skipped)?;
        }
        Ok(Resolved {
            recipe: (stack != *recipe).then_some(stack),
            skipped,
        })
    }

    /// One of a module's own actions on the global stack.
    fn step(
        &self,
        asset: &AssetRecord,
        stack: Recipe,
        action_id: &str,
        parameters: Map<String, Value>,
    ) -> Result<Recipe, Error> {
        let registry = self.registry.clone();
        let (module, action) = registry
            .action(action_id)
            .ok_or_else(|| Error::validation(format!("unknown action {action_id}")))?;
        let checked = crate::check_parameters(action, &Value::Object(parameters))?;
        let input = module.parse(action_id, &checked)?;
        let planned = self.plan_action(asset, &stack, module, &input, None)?;
        Ok(planned.recipe.unwrap_or(stack))
    }

    fn include_perspective(
        &self,
        asset: &AssetRecord,
        stack: Recipe,
        theirs: &Recipe,
    ) -> Result<Recipe, Error> {
        let held = theirs
            .layers
            .iter()
            .find(|layer| layer.effect_id == PERSPECTIVE_EFFECT)
            .and_then(|layer| layer.payload.as_object());
        let fields = ["horizontal", "vertical", "rotate"]
            .map(|field| {
                let value = held.and_then(|held| held.get(field)).cloned();
                (field.to_owned(), value.unwrap_or(json!(0)))
            })
            .into_iter()
            .collect();
        self.step(asset, stack, "set-perspective", fields)
    }

    fn include_crop(
        &self,
        asset: &AssetRecord,
        stack: Recipe,
        from: &AssetRecord,
        theirs: &Recipe,
    ) -> Result<Recipe, Error> {
        let held = theirs
            .layers
            .iter()
            .find(|layer| layer.effect_id == CROP_EFFECT)
            .map(|layer| crop_payload(&layer.effect_id, layer.effect_format, &layer.payload))
            .transpose()?
            .filter(|crop| !crop.is_neutral());
        let Some(crop) = held else {
            return self.step(asset, stack, "crop-reset", Map::new());
        };
        let crop = transferred(
            &crop,
            self.crop_stage(from, theirs)?,
            self.crop_stage(asset, &stack)?,
        )?;
        let Value::Object(fields) = json!(crop) else {
            return Err(Error::internal("a crop is an object"));
        };
        self.step(asset, stack, "crop", fields)
    }

    /// The stage the crop of `recipe` is made on, whether or not it has one.
    fn crop_stage(&self, asset: &AssetRecord, recipe: &Recipe) -> Result<Stage, Error> {
        let registry = self.registry.clone();
        let (module, _) = registry
            .action("crop")
            .ok_or_else(|| Error::validation("unknown action crop"))?;
        self.ask(
            asset,
            recipe,
            module,
            None,
            None,
            TargetView::Own,
            |context, _| match context.own_layer(CROP_EFFECT)? {
                Some((index, _)) => context.stage_before(index),
                None => context.stage(),
            },
        )
    }

    /// The masks of `theirs` and the layers they modulate in place of the ones in `stack`, under
    /// identities of their own. A model's selection belongs to its photograph's own pixels, so a
    /// mask with one is left out and reported; a stack with none to bring keeps its masks.
    fn include_masks(
        &self,
        asset: &AssetRecord,
        stack: Recipe,
        theirs: &Recipe,
        skipped: &mut Vec<SkippedSetting>,
    ) -> Result<Recipe, Error> {
        let skip = |reason: String| SkippedSetting {
            action: "masks".into(),
            parameter: None,
            reason,
        };
        let mut ids: HashMap<MaskId, MaskId> = HashMap::new();
        let mut masks = Vec::new();
        for mask in &theirs.masks {
            if mask
                .components
                .iter()
                .any(|component| component.kind == crate::mask::MODEL_KIND)
            {
                skipped.push(skip(format!(
                    "{} was selected by a model on the other photo; select it again here",
                    mask.name
                )));
                continue;
            }
            let mut mask = mask.clone();
            let id = MaskId::new();
            ids.insert(std::mem::replace(&mut mask.id, id.clone()), id);
            for component in &mut mask.components {
                component.id = ComponentId::new();
            }
            masks.push(mask);
        }
        if masks.is_empty() {
            if theirs.masks.is_empty() {
                skipped.push(skip("the other photo has no masks".into()));
            }
            return Ok(stack);
        }
        let kind = asset.source.tag();
        let mut next = stack.clone();
        next.layers.retain(|layer| layer.mask.is_none());
        next.masks = masks;
        next.strokes.adopt(&theirs.strokes);
        for layer in &theirs.layers {
            let Some(mask) = layer.mask.as_ref().and_then(|mask| ids.get(mask)) else {
                continue;
            };
            let Some((module, _)) = self.registry.effect(&layer.effect_id) else {
                return Err(Error::unavailable_effect(&layer.effect_id, &[]));
            };
            if !module.descriptor().applies_to(kind) {
                skipped.push(skip(not_applicable(&module.descriptor().title, kind)));
                continue;
            }
            if !layer.artifacts.is_empty() {
                skipped.push(skip(format!(
                    "{} was made from the other photo's own pixels",
                    module.descriptor().title
                )));
                continue;
            }
            next = edited(
                &self.registry,
                &next,
                LayerEdit::Commit(NewLayer::new(
                    layer.effect_id.clone(),
                    layer.payload.clone(),
                )),
                Some(mask),
            )?;
        }
        Ok(if same_masks(&stack, &next) {
            stack
        } else {
            next
        })
    }
}

/// Two stacks hold the same masks with the same adjustments, whatever their identities.
fn same_masks(one: &Recipe, other: &Recipe) -> bool {
    let shape = |recipe: &Recipe| -> Value {
        let masks: Vec<Value> = recipe
            .masks
            .iter()
            .map(|mask| {
                let mut mask = mask.clone();
                let layers: Vec<_> = recipe
                    .layers
                    .iter()
                    .filter(|layer| layer.mask.as_ref() == Some(&mask.id))
                    .map(|layer| (&layer.effect_id, &layer.payload))
                    .collect();
                let layers = json!(layers);
                let mask = json!({
                    "name": std::mem::take(&mut mask.name),
                    "amount": mask.amount,
                    "invert": mask.invert,
                    "components": mask
                        .components
                        .iter()
                        .map(|part| json!([part.name, part.mode, part.invert, part.kind, part.payload]))
                        .collect::<Vec<_>>(),
                });
                json!([mask, layers])
            })
            .collect();
        json!(masks)
    };
    shape(one) == shape(other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AssetId, EntryId, MutationOutcome,
        editor::{
            ActionResult,
            test_support::{mutation, temp},
        },
        modules::CropPayload,
    };

    /// A service with one grey PNG of each size.
    fn photos(name: &str, sizes: &[(u32, u32)]) -> (EditorService, Vec<AssetId>) {
        let mut service = EditorService::open(&temp(&format!("{name}.sqlite"))).unwrap();
        let assets = sizes
            .iter()
            .enumerate()
            .map(|(at, &(width, height))| {
                let path = temp(&format!("{name}-{at}.png"));
                let pixels = vec![100 + at as u8; (width * height * 3) as usize];
                image::save_buffer(&path, &pixels, width, height, image::ColorType::Rgb8).unwrap();
                service.import(&path).unwrap().asset.id
            })
            .collect();
        (service, assets)
    }

    fn act(
        service: &mut EditorService,
        asset: &AssetId,
        action: &str,
        fields: Value,
    ) -> ActionResult {
        let revision = service.state(asset).unwrap().revision;
        let request = EntryId::new().to_string();
        service
            .run_action(asset, mutation(revision, &request), action, fields)
            .unwrap()
    }

    fn paste(service: &EditorService, from: &AssetId, include: Value) -> Value {
        let entry = service.state(from).unwrap().current_entry.id;
        json!({"origin": {
            "kind": "paste", "source": "source.png",
            "source_asset": from, "source_entry": entry, "include": include,
        }})
    }

    fn recipe(service: &EditorService, asset: &AssetId) -> Recipe {
        service.state(asset).unwrap().current_entry.snapshot.recipe
    }

    fn crop(recipe: &Recipe) -> CropPayload {
        let layer = recipe
            .layers
            .iter()
            .find(|layer| layer.effect_id == CROP_EFFECT)
            .expect("a crop");
        crop_payload(&layer.effect_id, layer.effect_format, &layer.payload).unwrap()
    }

    /// The crop and Perspective arrive in one entry: exactly on a photograph of the same shape,
    /// stood on end on an upright one, and an uncropped source puts the frame back.
    #[test]
    fn a_paste_brings_the_crop_and_perspective_to_photos_of_any_shape() {
        let (mut service, assets) = photos(
            "include-crop",
            &[(600, 400), (300, 200), (400, 600), (600, 400)],
        );
        let from = &assets[0];
        act(
            &mut service,
            from,
            "set-perspective",
            json!({"vertical": 12}),
        );
        act(
            &mut service,
            from,
            "crop",
            json!({"angle": 2.0, "x": 0.2, "y": 0.2, "width": 0.5, "height": 0.4}),
        );
        let given = crop(&recipe(&service, from));
        let parameters = paste(&service, from, json!(["crop", "perspective"]));
        let applied = act(
            &mut service,
            &assets[1],
            "apply-settings",
            parameters.clone(),
        );
        assert_eq!(applied.mutation.outcome, MutationOutcome::Applied);
        let same = recipe(&service, &assets[1]);
        assert_eq!(crop(&same), given);
        assert!(same.layers.iter().any(|layer| {
            layer.effect_id == PERSPECTIVE_EFFECT && layer.payload == json!({"vertical": 12})
        }));
        assert_eq!(
            service.history(&assets[1], None, 10).unwrap().entries.len(),
            2
        );
        // Without a part to bring, a paste needs settings.
        let revision = service.state(&assets[1]).unwrap().revision;
        let bare = json!({"origin": {"kind": "paste", "source": "source.png"}});
        let refused = service
            .run_action(
                &assets[1],
                mutation(revision, "bare"),
                "apply-settings",
                bare,
            )
            .unwrap_err();
        assert!(refused.detail.starts_with("settings may be left out only"));
        // Again changes nothing.
        let again = act(
            &mut service,
            &assets[1],
            "apply-settings",
            parameters.clone(),
        );
        assert_eq!(again.mutation.outcome, MutationOutcome::NoOp);

        act(&mut service, &assets[2], "apply-settings", parameters);
        let upright = crop(&recipe(&service, &assets[2]));
        assert_eq!(upright.angle, given.angle);
        let shape = |crop: &CropPayload, width: u32, height: u32| {
            let stage = crate::CropStage {
                width,
                height,
                angle: crop.angle,
            };
            let rect = crop.output_rect(&stage).unwrap();
            f64::from(rect.width) / f64::from(rect.height)
        };
        let (wide, tall) = (shape(&given, 600, 400), shape(&upright, 400, 600));
        assert!((wide * tall - 1.0).abs() < 0.02, "{wide} against {tall}");

        let parameters = paste(&service, &assets[3], json!(["crop"]));
        act(&mut service, &assets[1], "apply-settings", parameters);
        assert!(crop(&recipe(&service, &assets[1])).is_neutral());
    }

    /// Masks arrive with their adjustments under identities of their own, in place of the masks
    /// there and beside the global layers there; a source with none leaves them alone and says so.
    #[test]
    fn a_paste_brings_the_masks_with_their_adjustments() {
        let (mut service, assets) = photos("include-masks", &[(600, 400), (300, 200), (90, 60)]);
        let linear = json!({"x0": 0.0, "y0": 0.0, "x1": 0.0, "y1": 1.0});
        for (asset, exposure) in [(&assets[0], 1.0), (&assets[1], -1.0)] {
            let made = act(&mut service, asset, "mask.create-linear", linear.clone());
            let mask = made.mask.unwrap();
            act(
                &mut service,
                asset,
                "set-basic",
                json!({"exposure": exposure, "mask": mask}),
            );
        }
        act(
            &mut service,
            &assets[1],
            "set-basic",
            json!({"contrast": 9.0}),
        );
        let mut parameters = paste(&service, &assets[0], json!(["masks"]));
        parameters["settings"] = json!({"set-basic": {"tint": 4.0}});
        act(
            &mut service,
            &assets[1],
            "apply-settings",
            parameters.clone(),
        );
        let (theirs, ours) = (recipe(&service, &assets[0]), recipe(&service, &assets[1]));
        assert_eq!(ours.masks.len(), 1);
        assert_ne!(ours.masks[0].id, theirs.masks[0].id);
        assert_eq!(
            ours.masks[0].components[0].payload,
            theirs.masks[0].components[0].payload
        );
        let layers: Vec<_> = ours
            .layers
            .iter()
            .map(|layer| (layer.mask.clone(), layer.payload.clone()))
            .collect();
        assert_eq!(
            layers,
            [
                (None, json!({"contrast": 9.0, "tint": 4.0})),
                (Some(ours.masks[0].id.clone()), json!({"exposure": 1.0})),
            ]
        );
        let again = act(&mut service, &assets[1], "apply-settings", parameters);
        assert_eq!(again.mutation.outcome, MutationOutcome::NoOp);

        let parameters = paste(&service, &assets[2], json!(["masks"]));
        let none = act(&mut service, &assets[1], "apply-settings", parameters);
        assert_eq!(none.mutation.outcome, MutationOutcome::NoOp);
        assert_eq!(none.skipped[0].reason, "the other photo has no masks");
        assert_eq!(recipe(&service, &assets[1]).masks, ours.masks);
    }
}
