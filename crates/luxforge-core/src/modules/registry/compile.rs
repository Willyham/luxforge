//! Admitting and compiling a stack against the registered providers: proxy eligibility, the layer
//! and recipe checks every write passes, and the compile that folds a stack into rasterizing
//! segments with each layer's mask and bound artifacts attached. `O(layers)`; reads no pixels.
use super::ModuleRegistry;
use crate::{
    Error, Layer, Mask, MaskId, Recipe,
    artifacts::ArtifactTable,
    mask_field::{MaskField, MaskSampling},
    modules::{
        ColorOperation, EffectStage, MAX_COLOR_UNITS, MAX_MASKED_SPATIAL_LAYERS, Mapping,
        Processing, Provider, Resample, Stage, WarpStep,
    },
    render::{
        Compiled, Entry, Segment,
        spatial::{SpatialPlan, Tiling},
    },
};
use std::collections::HashSet;

impl ModuleRegistry {
    /// Structural validation stays in the model; effect availability, whether the effect may
    /// reference artifacts and payload validation are the registry's.
    pub fn validate_layer(&self, layer: &Layer) -> Result<(), Error> {
        layer.validate()?;
        let module = self
            .provider(&layer.effect_id)
            .ok_or_else(|| Error::unavailable_effect(&layer.effect_id, &[layer.id.as_str()]))?;
        self.check_artifacts(layer)?;
        module.validate_payload(&layer.effect_id, layer.effect_format, &layer.payload)
    }

    /// Everything a stack must satisfy to be written, checked once where it enters the service
    /// ([`crate::EditorService`]'s admission): the layers' structure and mask references, the whole
    /// mask table ([`Recipe::validate_mask_table`]), masks only on stages that can carry one, and
    /// every layer's effect available, its artifacts declared and its payload accepted by its
    /// provider. `O(layers + components + strokes)`; it reads no pixels.
    pub(crate) fn validate_recipe(&self, recipe: &Recipe) -> Result<(), Error> {
        #[cfg(test)]
        crate::editor::validations::validated();
        recipe.validate()?;
        recipe.validate_mask_table()?;
        self.validate_masked_stages(recipe)?;
        for layer in &recipe.layers {
            let module = self
                .provider(&layer.effect_id)
                .ok_or_else(|| self.unavailable_in(&recipe.layers, &layer.effect_id))?;
            self.check_artifacts(layer)?;
            module.validate_payload(&layer.effect_id, layer.effect_format, &layer.payload)?;
        }
        self.validate_repair_run(&recipe.layers)?;
        Ok(())
    }

    /// A mask's geometry is stored in content-stage coordinates, so only a layer whose input is that
    /// content stage may carry one: a geometry layer changes the stage and a finish layer is defined
    /// in the output coordinates the geometry tail produced, and neither has a content stage to read
    /// a mask in. The rule lives here rather than in the model because the stage is declared by the
    /// effect's provider, not by the recipe. `O(layers)` descriptor lookups, no pixels. An effect no
    /// provider declares is left to the unavailable report that follows, which names it already.
    fn validate_masked_stages(&self, recipe: &Recipe) -> Result<(), Error> {
        for layer in &recipe.layers {
            if layer.mask.is_none() {
                continue;
            }
            if let Some(stage @ (EffectStage::Geometry | EffectStage::Finish)) =
                self.effect_stage(&layer.effect_id)
            {
                return Err(Error::validation(format!(
                    "layer {} carries a mask, which a {} effect cannot: a mask is stored in \
                     content-stage coordinates",
                    layer.id,
                    stage.as_str()
                )));
            }
        }
        Ok(())
    }

    /// A repair layer reads the developed source and nothing else, so it belongs to the leading run
    /// of a stack: after an optional source layer, before every other layer
    /// (`docs/design/corrections.md`, "Module, effect and stage"). Insertion never produces any
    /// other order; a stack that holds one is refused by name, as it stands, and nothing is
    /// rewritten or reordered. The refusal is what keeps a repair's input — the source, its
    /// development and nothing else — well defined for the input grid and a patch's input key.
    /// `O(layers)` descriptor lookups, no pixel.
    fn validate_repair_run(&self, layers: &[Layer]) -> Result<(), Error> {
        let mut leading = true;
        for layer in layers {
            match self.effect_stage(&layer.effect_id) {
                Some(EffectStage::Source) if leading => {}
                Some(EffectStage::Repair) if leading => {}
                Some(EffectStage::Repair) => {
                    let title = self
                        .effect(&layer.effect_id)
                        .map_or(layer.effect_id.as_str(), |(module, _)| {
                            module.descriptor().title.as_str()
                        });
                    return Err(Error::incompatible(format!(
                        "the {title} layer must follow only the source development (layer {})",
                        layer.id
                    )));
                }
                _ => leading = false,
            }
        }
        Ok(())
    }

    /// Refuse a layer whose mask this build cannot evaluate.
    ///
    /// A mask reaches a colour operation and a spatial operation, and nothing else: a warp or
    /// resample moves pixels and has no blend to perform, so there is nothing for a coverage to
    /// modulate. (A geometry or finish layer cannot carry a mask at all, for the earlier
    /// reason that it has no content stage to read one in; that is
    /// [`Self::validate_masked_stages`].) A mask this build cannot evaluate must never be silently
    /// omitted from a frame or an export, so such a stack is refused by name wherever it would be
    /// drawn — and because the host compiles a stack before it persists one, the refusal is also
    /// what keeps such a layer from being committed at all. It reads the stack and rewrites nothing.
    fn refuse_unevaluated_mask(&self, layer: &Layer) -> Result<(), Error> {
        if layer.mask.is_none() {
            return Ok(());
        }
        Err(Error::incompatible(format!(
            "layer {} carries a mask on the {} effect {}, and this build evaluates a mask only \
                 on a colour-stage or spatial-stage effect",
            layer.id,
            self.effect_stage(&layer.effect_id)
                .map_or("unknown", EffectStage::as_str),
            layer.effect_id
        )))
    }

    /// The compiled mask one layer is modulated by, against the stage that layer receives, or
    /// `None` for a global layer.
    ///
    /// Compiling is `O(components)` and reads no pixels, so a masked layer costs the same to compile
    /// as an unmasked one plus a handful of closed-form terms per component. Two layers bound to one
    /// mask compile it twice rather than sharing one compilation: the cost is bounded by the
    /// components-per-mask limit and a cache would have to be keyed by stage as well as identity, so
    /// it is not worth the machinery until a measurement says otherwise.
    ///
    /// A reference the mask table does not hold is refused here as well as by [`Recipe::validate`],
    /// because a prefix compile is reached without the recipe.
    fn compiled_mask(
        layer: &Layer,
        masks: &[Mask],
        strokes: &crate::path::StrokeTable,
        artifacts: &ArtifactTable,
        stage: Stage,
        sampling: MaskSampling,
    ) -> Result<Option<MaskField>, Error> {
        let Some(id) = &layer.mask else {
            return Ok(None);
        };
        let mask = masks.iter().find(|mask| &mask.id == id).ok_or_else(|| {
            Error::incompatible(format!(
                "layer {} names mask {id}, which this recipe does not hold",
                layer.id
            ))
        })?;
        Ok(Some(MaskField::compile_bound(
            mask, stage, strokes, artifacts, sampling,
        )?))
    }

    /// Only a layer of an effect that declares `artifacts` may reference any. The host owns the
    /// list, so this is the host's rule, checked before the module sees the payload.
    fn check_artifacts(&self, layer: &Layer) -> Result<(), Error> {
        let declared = self
            .effect(&layer.effect_id)
            .is_some_and(|(_, effect)| effect.artifacts);
        if layer.artifacts.is_empty() || declared {
            Ok(())
        } else {
            Err(Error::validation(format!(
                "layer {} of effect {} references artifacts, which its effect does not declare",
                layer.id, layer.effect_id
            )))
        }
    }

    fn unavailable_in(&self, layers: &[Layer], effect_id: &str) -> Error {
        let holding: Vec<&str> = layers
            .iter()
            .filter(|layer| layer.effect_id == effect_id)
            .map(|layer| layer.id.as_str())
            .collect();
        Error::unavailable_effect(effect_id, &holding)
    }

    /// Validate a recipe against the source dimensions and fold its exact geometry into one mapping
    /// per rasterizing pass. A resample is a stage boundary, so it closes the current pass and opens
    /// the next one. Cost is linear in the layer count and allocates only the operation lists.
    pub(crate) fn compile(
        &self,
        source_width: u32,
        source_height: u32,
        recipe: &Recipe,
    ) -> Result<Compiled, Error> {
        self.compile_sampled(
            source_width,
            source_height,
            source_width,
            source_height,
            recipe,
            MaskSampling::Point,
        )
    }

    /// [`Self::compile`] with the way this render samples its masks as a parameter.
    ///
    /// Every exact render point samples, which is the frozen field. A stage compiled smaller than
    /// the source passes [`MaskSampling::ThinFeature`] — the no-GPU session's CPU proxy, and the
    /// GPU's reduced stage and proxy plans (`render::gpu::fit`, `render::gpu::preview`) — and only
    /// a mask that draws a feature narrower than two pixels *at the stage compiled here* is
    /// affected by it. Nothing else about compiling changes, which is what keeps a reduced frame
    /// byte for byte the exact recipe over the exact downscale wherever the rule does not fire.
    pub(crate) fn compile_sampled(
        &self,
        source_width: u32,
        source_height: u32,
        exact_width: u32,
        exact_height: u32,
        recipe: &Recipe,
        sampling: MaskSampling,
    ) -> Result<Compiled, Error> {
        self.compile_shaped(
            source_width,
            source_height,
            exact_width,
            exact_height,
            recipe,
            sampling,
            None,
        )
    }

    /// [`Self::compile_sampled`] with layer `shaped`, when one is named, compiled in its GPU shape
    /// (`crate::CompileStage::gpu_shape`): what a GPU plan asks for its drafted layer, so the
    /// program sequence a gesture draws does not change as a value leaves or returns to neutral.
    /// Every other layer, and every CPU compile, is compiled exactly as before.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_shaped(
        &self,
        source_width: u32,
        source_height: u32,
        exact_width: u32,
        exact_height: u32,
        recipe: &Recipe,
        sampling: MaskSampling,
        shaped: Option<usize>,
    ) -> Result<Compiled, Error> {
        // The layer checks every evaluation path shares: the format marker, the layers' structure
        // and each layer's mask reference, and a mask only where a stage can carry one. They cost
        // `O(layers)` and read no pixels, so compiling here is what makes a stack that names a mask
        // it does not carry, or attaches one to the geometry tail, fail rendering, sampling, proxy
        // planning and module planning alike.
        //
        // The mask table itself is not checked again: it was checked once when the recipe entered
        // the service (`Recipe::validate_mask_table`, from admission and from a drafted mask
        // gesture), and a stored recipe was admitted when it was written. What a masked layer needs
        // drawn is refused where it is drawn: compiling its mask parses every component through the
        // kind table and resolves every stroke, so a mask this build cannot evaluate, or a stroke
        // the store has lost, still refuses every path that would draw it by name, and nothing is
        // rewritten or resolved to an empty stroke. A mask no layer draws changes no pixel, so
        // rendering its stack draws exactly what the stack says.
        recipe.validate()?;
        self.validate_masked_stages(recipe)?;
        let mut compiled = self.compile_layers_sampled(
            source_width,
            source_height,
            Stack::whole(recipe),
            sampling,
            Some(&self.stages(exact_width, exact_height, recipe)),
            shaped,
        )?;
        if let Some(proof) = &recipe.proof {
            compiled.finish_with(proof.operation());
        }
        Ok(compiled)
    }

    /// Compile an ordered layer slice whose recipe format is already known good, against the mask
    /// table its layers reference, as a whole stack with no scene white.
    pub(crate) fn compile_layers(
        &self,
        source_width: u32,
        source_height: u32,
        layers: &[Layer],
        masks: &[Mask],
        strokes: &crate::path::StrokeTable,
        artifacts: &ArtifactTable,
    ) -> Result<Compiled, Error> {
        self.compile_layers_sampled(
            source_width,
            source_height,
            Stack {
                layers,
                from: 0,
                cut: layers.len(),
                masks,
                strokes,
                artifacts,
                scene_white: None,
            },
            MaskSampling::Point,
            None,
            None,
        )
    }

    /// The prefix of `recipe` before layer `cut`, compiled as the whole stack compiles it: what
    /// asking for the stage one layer receives evaluates. It copies no part of the stack and
    /// carries the whole mask table, the bound artifacts and the scene white, because a prefix
    /// layer's masks and artifacts are the recipe's; and a layer's rendered tail that the whole
    /// stack places at or after `cut` is not in it, so the prefix is exactly the operations the
    /// whole stack evaluates before layer `cut` (`docs/design/basic-local-tone.md`). A cut past the
    /// stack is refused.
    pub(crate) fn compile_prefix(
        &self,
        source_width: u32,
        source_height: u32,
        recipe: &Recipe,
        cut: usize,
    ) -> Result<Compiled, Error> {
        self.compile_range(source_width, source_height, recipe, 0, cut)
    }

    /// Layers `from..cut` of `recipe` compiled as the whole stack compiles them, from an input of
    /// the source's dimensions: [`Self::compile_prefix`] of a run that starts after `from`, which
    /// keeps the stack's scene-referred input and scene white, and the rendered tails the whole
    /// stack places inside the run. The layers before `from` may hold no colour layer, whose scene
    /// gain or rendered tail the run would need; such a range, and one outside the stack, is
    /// refused.
    pub(crate) fn compile_range(
        &self,
        source_width: u32,
        source_height: u32,
        recipe: &Recipe,
        from: usize,
        cut: usize,
    ) -> Result<Compiled, Error> {
        crate::editor::prefix(&recipe.layers, cut)?;
        if from > cut {
            return Err(Error::validation(format!(
                "layer range {from}..{cut} is empty"
            )));
        }
        if recipe.layers[..from]
            .iter()
            .any(|layer| self.effect_stage(&layer.effect_id) == Some(EffectStage::Color))
        {
            return Err(Error::internal(format!(
                "layer range {from}..{cut} starts after a colour layer"
            )));
        }
        self.compile_layers_sampled(
            source_width,
            source_height,
            Stack {
                from,
                cut,
                ..Stack::whole(recipe)
            },
            MaskSampling::Point,
            None,
            None,
        )
    }

    /// Where each layer's rendered tail goes on a scene-referred stack: after layer `j`, the first
    /// rendering layer ([`crate::modules::renders_scene`]) after it with only colour and spatial
    /// layers between, which keep the stage the tail's mask was compiled against; `None`, directly
    /// after the layer's own units. On a stack that is not scene-referred every tail stays with its
    /// layer. `O(layers)` descriptor lookups.
    fn tail_places(&self, layers: &[Layer], scene_referred: bool) -> Vec<Option<usize>> {
        let mut places = vec![None; layers.len()];
        if !scene_referred {
            return places;
        }
        let mut next = None;
        for (index, layer) in layers.iter().enumerate().rev() {
            places[index] = next;
            if crate::modules::renders_scene(layer) {
                next = Some(index);
            } else if !matches!(
                self.effect_stage(&layer.effect_id),
                Some(EffectStage::Color | EffectStage::Spatial)
            ) {
                next = None;
            }
        }
        places
    }

    /// [`Self::compile_layers`] with the mask sampling of the render being compiled, and the one
    /// layer, if any, compiled in its GPU shape ([`Self::compile_shaped`]).
    fn compile_layers_sampled(
        &self,
        source_width: u32,
        source_height: u32,
        stack: Stack<'_>,
        sampling: MaskSampling,
        full_stages: Option<&[Stage]>,
        shaped: Option<usize>,
    ) -> Result<Compiled, Error> {
        let Stack {
            layers: whole,
            from,
            cut,
            masks,
            strokes,
            artifacts,
            scene_white,
        } = stack;
        let layers = &whole[from..cut];
        #[cfg(test)]
        stack_compiles::count();
        let has_warp = layers.iter().any(|l| {
            l.effect_id == "luxforge.lens.distortion" || l.effect_id == "luxforge.perspective"
        });
        if has_warp {
            let mut seen_warp = false;
            let mut geometry_order = 0;
            for layer in layers {
                if let Some((_, effect)) = self.effect(&layer.effect_id) {
                    let bad = if effect.stage == EffectStage::Geometry {
                        let bad = effect.order < geometry_order;
                        geometry_order = effect.order;
                        seen_warp |= layer.effect_id == "luxforge.lens.distortion"
                            || layer.effect_id == "luxforge.perspective";
                        bad
                    } else {
                        seen_warp && effect.stage != EffectStage::Finish
                    };
                    if bad {
                        return Err(Error::validation(format!(
                            "lens and perspective layers must follow the orientation and precede the crop, with nothing else between (layer `{}`)",
                            layer.id
                        )));
                    }
                }
            }
        }
        let mut layer_ids = HashSet::with_capacity(layers.len());
        // The effects whose module owns exactly one layer of a stack, seen so far, **per target**:
        // the global layer and each mask are distinct targets, so one effect may hold a layer in
        // each mask and still hold one global layer. Two layers of one effect with the same target
        // are what a module cannot resolve, so the host refuses that stack here as well as when the
        // module plans against it, and rewrites nothing.
        let mut single_effects: HashSet<(&str, Option<&MaskId>)> = HashSet::new();
        let mut segments = vec![Segment::new(None, source_width, source_height)];
        // The one order the host cannot evaluate: a finish effect is defined in the output
        // coordinates of the geometry tail, so a geometry layer after it has no stage to address.
        // The stack is refused as it stands and nothing is rewritten or reordered.
        let mut finish_layer: Option<&Layer> = None;
        // Masked spatial layers seen so far, against the declared cap. Each one is a stage boundary
        // and therefore a sequential full frame, which is the whole reason there is a cap.
        let mut masked_spatial = 0_usize;
        let mut starts = Vec::with_capacity(layers.len());
        // A source-stage layer leads a RAW photo's stack: every later layer's input is
        // scene-referred.
        let scene_referred = whole
            .first()
            .is_some_and(|first| self.effect_stage(&first.effect_id) == Some(EffectStage::Source));
        // Each layer's rendered tail is placed by the whole stack, so a prefix holds exactly the
        // tails the whole stack evaluates before its cut; a tail placed at or after the cut is
        // dropped with the layers it follows.
        let places = self.tail_places(whole, scene_referred);
        let mut pending: Vec<(usize, ColorOperation)> = Vec::new();
        // The scene white each layer receives: the development's, through every global scene gain
        // before it.
        let mut white = scene_white.filter(|_| scene_referred);
        for (index, layer) in layers.iter().enumerate() {
            if index > 0 {
                let segment = segments.last_mut().expect("one segment always exists");
                pending.retain(|(after, tail)| {
                    if *after != index - 1 {
                        return true;
                    }
                    segment.has_color = true;
                    segment.operations.push(Processing::Color(tail.clone()));
                    false
                });
            }
            starts.push((
                segments.len() - 1,
                segments
                    .last()
                    .map_or(0, |segment| segment.operations.len()),
            ));
            match self.effect_stage(&layer.effect_id) {
                Some(EffectStage::Source)
                    if layers[..index].iter().any(|before| {
                        self.effect_stage(&before.effect_id) != Some(EffectStage::Source)
                    }) =>
                {
                    return Err(Error::validation(
                        "source-stage effects must lead the stack",
                    ));
                }
                Some(EffectStage::Finish) => finish_layer = finish_layer.or(Some(layer)),
                Some(EffectStage::Geometry) => {
                    if let Some(finish) = finish_layer {
                        return Err(Error::validation(format!(
                            "finish layer precedes geometry (finish {}, geometry {})",
                            finish.id, layer.id
                        )));
                    }
                }
                _ => {}
            }
            if !layer_ids.insert(&layer.id) {
                return Err(Error::validation("duplicate layer identity"));
            }
            let module = self
                .provider(&layer.effect_id)
                .ok_or_else(|| self.unavailable_in(layers, &layer.effect_id))?;
            if index + 1 == layers.len() {
                // Every provider is available: the order of the stack is the next refusal.
                self.validate_repair_run(layers)?;
            }
            if self.effect_single(&layer.effect_id)
                && !single_effects.insert((layer.effect_id.as_str(), layer.mask.as_ref()))
            {
                return Err(self.ambiguous(&layer.effect_id));
            }
            let segment = segments.last_mut().expect("one segment always exists");
            let stage = Stage {
                width: segment.width,
                height: segment.height,
            };
            let full = full_stages
                .and_then(|stages| stages.get(index))
                .copied()
                .unwrap_or(stage);
            let processing = self.compile_layer(
                module,
                layer,
                crate::CompileStage::sampled(stage, full)
                    .shaped(shaped == Some(index))
                    .over_scene(from + index > 0 && scene_referred)
                    .white(white.filter(|_| from + index > 0)),
                artifacts,
                strokes,
            )?;
            // The stage this layer hands the next one, checked before anything is evaluated.
            let output = Self::output_stage(&processing, stage)?;
            match processing {
                Processing::ExactGeometry(step) => {
                    segment.geometry = segment.geometry.then(step);
                    segment.width = output.width;
                    segment.height = output.height;
                    segment.operations.push(Processing::ExactGeometry(step));
                }
                Processing::Color(operation) => {
                    if operation.len().max(operation.tail().len()) > MAX_COLOR_UNITS {
                        return Err(Error::validation(format!(
                            "a colour operation declares {} units, more than the {MAX_COLOR_UNITS} the host evaluates",
                            operation.len().max(operation.tail().len())
                        )));
                    }
                    if !operation.is_finite() {
                        return Err(Error::validation(
                            "a colour operation declares a unit whose coefficients are not finite",
                        ));
                    }
                    // A neutral payload compiles to no units, and no units is no processing: the
                    // segment keeps the identity byte path and the shared source buffer, mask or no
                    // mask. Masking nothing is nothing, so no mask is compiled for it either.
                    if !operation.is_empty() {
                        // The mask is the host's, attached here — where a compiled layer becomes
                        // `Processing` — against the stage this layer receives, which for a
                        // content-stage layer is the content stage its geometry is normalized to. A
                        // module returned a plain operation and never saw the reference.
                        let operation = match Self::compiled_mask(
                            layer, masks, strokes, artifacts, stage, sampling,
                        )? {
                            Some(mask) => operation.with_mask(mask),
                            None => {
                                // A global layer's scene gains reach every later layer's input.
                                white = white.map(|white| white * operation.scene_gain());
                                operation
                            }
                        };
                        let (operation, tail) = operation.split_tail();
                        if !operation.is_empty() {
                            segment.has_color = true;
                            segment.operations.push(Processing::Color(operation));
                        }
                        match (tail, places[from + index]) {
                            (Some(tail), Some(after)) => pending.push((after - from, tail)),
                            (Some(tail), None) => {
                                segment.has_color = true;
                                segment.operations.push(Processing::Color(tail));
                            }
                            (None, _) => {}
                        }
                    }
                }
                Processing::Spatial(operation) => {
                    // A neutral payload compiles to no units, and no units is no processing: the
                    // stack keeps its single pass, the identity byte path and the shared source
                    // buffer, exactly as a neutral colour payload does. Masking nothing is nothing,
                    // so no mask is compiled for it either.
                    if operation.is_empty() {
                        continue;
                    }
                    // The mask is the host's, attached here — where a compiled layer becomes
                    // `Processing` — against the stage this layer receives. A spatial layer is a
                    // stage boundary, so that stage is also the frame the operation reads and
                    // writes, which is what lets the tile loop read the mask at a tile's own
                    // coordinates. The module returned a plain operation and never saw the
                    // reference.
                    let operation = match Self::compiled_mask(
                        layer, masks, strokes, artifacts, stage, sampling,
                    )? {
                        Some(mask) => {
                            masked_spatial += 1;
                            if masked_spatial > MAX_MASKED_SPATIAL_LAYERS {
                                return Err(Error::resource_limit(format!(
                                    "this recipe holds {masked_spatial} masked spatial layers, more than the \
                                         {MAX_MASKED_SPATIAL_LAYERS} the host evaluates: each one is a stage \
                                         boundary and therefore a sequential full frame"
                                )));
                            }
                            operation.with_mask(mask)
                        }
                        None => operation,
                    };
                    // Everything stage-dependent the operation declares — the unit count, their
                    // finiteness and the summed halo — is checked here, before a pixel is read.
                    // Nothing is rewritten or reduced to fit, and what a tile costs in memory,
                    // which a mask adds two tile planes to, never refuses it.
                    SpatialPlan::new(&operation, stage, Tiling::Halo)?;
                    segments.push(Segment::new(
                        Some(Entry::spatial_tagged(
                            operation,
                            self.effect_stage(&layer.effect_id)
                                .unwrap_or(EffectStage::Spatial),
                        )),
                        stage.width,
                        stage.height,
                    ));
                }
                Processing::Repair(table) => {
                    // An emptied layer changes nothing, and nothing is no processing: the stack
                    // keeps its single pass and the shared source buffer.
                    if table.is_empty() {
                        continue;
                    }
                    if self.effect_stage(&layer.effect_id) != Some(EffectStage::Repair) {
                        return Err(Error::internal(format!(
                            "effect {} compiled a repair table outside the repair stage",
                            layer.effect_id
                        )));
                    }
                    self.refuse_unevaluated_mask(layer)?;
                    table.validate()?;
                    segments.push(Segment::new(
                        Some(Entry::repair(table, stage)),
                        stage.width,
                        stage.height,
                    ));
                }
                Processing::Warp(step) => {
                    self.refuse_unevaluated_mask(layer)?;
                    if step.is_identity() {
                        continue;
                    }
                    if let Some(entry) = segment.entry.as_mut()
                        && !segment.has_color
                        && segment.geometry.is_identity(stage.width, stage.height)
                        && entry.fuse(step, output)?
                    {
                        segment.fused(output);
                        continue;
                    }
                    let map = Mapping::Warp(std::sync::Arc::new(
                        crate::render::map::WarpChain::new(step),
                    ));
                    segments.push(Segment::new(
                        Some(Entry::resample(Resample {
                            map,
                            output_width: output.width,
                            output_height: output.height,
                        })),
                        output.width,
                        output.height,
                    ));
                }
                Processing::Resample(resample) => {
                    if let Mapping::Affine(matrix) = &resample.map
                        && !segment.has_color
                        && segment.geometry.is_identity(stage.width, stage.height)
                        && let Some(entry) = segment.entry.as_mut()
                        && entry.fuse(WarpStep::Affine(*matrix), output)?
                    {
                        segment.fused(output);
                        continue;
                    }
                    segments.push(Segment::new(
                        Some(Entry::resample(resample)),
                        output.width,
                        output.height,
                    ));
                }
            }
        }
        // The tails placed after the last compiled layer; any placed past the cut are dropped.
        if let Some(last) = layers.len().checked_sub(1) {
            let segment = segments.last_mut().expect("one segment always exists");
            for (after, tail) in pending {
                if after == last {
                    segment.has_color = true;
                    segment.operations.push(Processing::Color(tail));
                }
            }
        }
        Ok(Compiled {
            segments,
            layers: starts.into_boxed_slice(),
        })
    }

    /// The stage each layer of `recipe` receives, in stack order, followed by the stack's output:
    /// the source's extents for the first layer and, for every later one and for the output, the
    /// output of the layers before it. Index `i` is the stage
    /// [`crate::StageQuestions::stage_before`] answers for `i`, folded once over the stack by the
    /// rule [`Self::compile`] folds it with: each layer compiled against the stage it receives
    /// ([`Self::compile_layer`]) and its declared output checked and taken
    /// ([`Self::output_stage`]). Index `layers.len()` is what a layer appended to the stack would
    /// receive.
    ///
    /// The fold stops after the first layer whose output it cannot know (no available provider, a
    /// payload its provider refuses, or a declared output the host refuses) and reports that
    /// layer's own input, so the answer is a prefix of the stack and never a guess: it holds
    /// `layers.len() + 1` stages only when every layer's output is known. `O(layers)` payload
    /// compiles, as a write's admission compiles them; it compiles no mask, plans no spatial tile
    /// and reads no pixel.
    pub(crate) fn stages(
        &self,
        source_width: u32,
        source_height: u32,
        recipe: &Recipe,
    ) -> Vec<Stage> {
        let mut stages = Vec::with_capacity(recipe.layers.len() + 1);
        let mut stage = Stage {
            width: source_width,
            height: source_height,
        };
        for layer in &recipe.layers {
            stages.push(stage);
            let Some(module) = self.provider(&layer.effect_id) else {
                return stages;
            };
            match self
                .compile_layer(
                    module,
                    layer,
                    crate::CompileStage::exact(stage),
                    &recipe.artifacts,
                    &recipe.strokes,
                )
                .and_then(|processing| Self::output_stage(&processing, stage))
            {
                Ok(output) => stage = output,
                Err(_) => return stages,
            }
        }
        stages.push(stage);
        stages
    }

    /// The stage `layers`, a stack's prefix, hand the layer after them at the source's
    /// `source_width` × `source_height`, folded over their source and geometry layers alone: every
    /// other stage works in the coordinates of the stage it receives and hands it on, so its
    /// payload, its mask and any artifact it lists are neither compiled nor needed. A stage
    /// question about a stored stack, whose artifacts are not bound, answers here. A layer of an
    /// unknown effect is refused as unavailable, as a compile refuses it. `O(layers)` lookups and
    /// one payload compile a source or geometry layer.
    pub(crate) fn geometry_stage(
        &self,
        source_width: u32,
        source_height: u32,
        layers: &[Layer],
        strokes: &crate::path::StrokeTable,
        artifacts: &ArtifactTable,
    ) -> Result<Stage, Error> {
        let mut stage = Stage {
            width: source_width,
            height: source_height,
        };
        for layer in layers {
            if self.effect_stage(&layer.effect_id).is_some_and(|effect| {
                !matches!(effect, EffectStage::Source | EffectStage::Geometry)
            }) {
                continue;
            }
            let module = self
                .provider(&layer.effect_id)
                .ok_or_else(|| self.unavailable_in(layers, &layer.effect_id))?;
            let processing = self.compile_layer(
                module,
                layer,
                crate::CompileStage::exact(stage),
                artifacts,
                strokes,
            )?;
            stage = Self::output_stage(&processing, stage)?;
        }
        Ok(stage)
    }

    /// One layer's processing against the stage it receives: its provider's compile or, for a
    /// layer that references artifacts, the provider's capability compile over the verified bytes
    /// the recipe was bound with. A layer that carries strokes in the store — the Corrections
    /// repair layer ([`crate::modules::RepairCarrier`]) — compiles only with every one resolved as
    /// its declared type: a missing, corrupt or wrong-type stroke refuses every path that would
    /// draw it, named by the operation that references it, and never compiles to an empty repair.
    /// Reads no pixels; `O(operations)` lookups for a repair layer.
    fn compile_layer(
        &self,
        module: Provider<'_>,
        layer: &Layer,
        at: crate::CompileStage,
        artifacts: &ArtifactTable,
        strokes: &crate::path::StrokeTable,
    ) -> Result<Processing, Error> {
        if layer.effect_id == crate::modules::CORRECTIONS_EFFECT {
            use crate::path::StrokeCarrier;
            let mut references = Vec::new();
            crate::modules::RepairCarrier(layer).stroke_references(&mut references)?;
            for reference in &references {
                strokes.check_reference(reference).map_err(|error| {
                    Error::new(
                        error.kind,
                        format!("{} referenced by {}", error.detail, reference.what),
                    )
                })?;
            }
        }
        if layer.artifacts.is_empty() {
            return module.compile_with_strokes(
                &layer.effect_id,
                layer.effect_format,
                &layer.payload,
                at,
                strokes,
            );
        }
        // The recipe carries the verified bytes it was bound with, so resolving them is a lookup;
        // an artifact the recipe was not bound with is refused, never skipped.
        self.check_artifacts(layer)?;
        if self.effect_stage(&layer.effect_id) == Some(EffectStage::Source) {
            // The source's development reads a source-stage layer's artifacts itself, before any
            // layer is evaluated, and the recipe binds none of them.
            return module.compile_with_strokes(
                &layer.effect_id,
                layer.effect_format,
                &layer.payload,
                at,
                strokes,
            );
        }
        let bound = layer
            .artifacts
            .iter()
            .map(|id| {
                artifacts.get(id).cloned().ok_or_else(|| {
                    Error::source_unavailable(format!(
                        "artifact {id} of layer {} is not bound to this recipe",
                        layer.id
                    ))
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        // Registration refused a module that declares an artifact effect without its capability
        // hooks, so this is only a guard.
        let capabilities = module.capabilities().ok_or_else(|| {
            Error::internal(format!(
                "module {} compiles artifact layers without capability hooks",
                module.descriptor().id
            ))
        })?;
        capabilities.compile_bound(
            &layer.effect_id,
            layer.effect_format,
            &layer.payload,
            at,
            &bound,
            strokes,
        )
    }

    /// The stage a layer's processing hands the next layer: an exact mapping's or a resample's
    /// declared output, once the host has checked it, and the same stage for everything else. This
    /// is the one rule by which a stack's stages change.
    fn output_stage(processing: &Processing, stage: Stage) -> Result<Stage, Error> {
        match processing {
            Processing::ExactGeometry(step) => {
                if !step.reads_inside(stage.width, stage.height) {
                    return Err(Error::validation(format!(
                        "an exact mapping to {}x{} reads outside its {}x{} input stage",
                        step.output_width, step.output_height, stage.width, stage.height
                    )));
                }
                Ok(Stage {
                    width: step.output_width,
                    height: step.output_height,
                })
            }
            Processing::Resample(resample) => {
                if resample.output_width == 0 || resample.output_height == 0 {
                    return Err(Error::validation(
                        "a resample declares an empty output stage",
                    ));
                }
                if !resample.map.finite() {
                    return Err(Error::validation(
                        "a resample declares a mapping that is not finite",
                    ));
                }
                Ok(Stage {
                    width: resample.output_width,
                    height: resample.output_height,
                })
            }
            Processing::Warp(step) => {
                step.validate_for(stage)?;
                Ok(stage)
            }
            _ => Ok(stage),
        }
    }
}

/// The layers a compile reads and what it reads them against: the whole stack, the run `from..cut`
/// it compiles, the mask table, the resolved strokes and bound artifacts, and the scene white.
#[derive(Clone, Copy)]
struct Stack<'a> {
    layers: &'a [Layer],
    from: usize,
    cut: usize,
    masks: &'a [Mask],
    strokes: &'a crate::path::StrokeTable,
    artifacts: &'a ArtifactTable,
    scene_white: Option<f64>,
}

impl<'a> Stack<'a> {
    fn whole(recipe: &'a Recipe) -> Self {
        Self {
            layers: &recipe.layers,
            from: 0,
            cut: recipe.layers.len(),
            masks: &recipe.masks,
            strokes: &recipe.strokes,
            artifacts: &recipe.artifacts,
            scene_white: recipe.scene_white,
        }
    }
}

/// How many layer stacks [`ModuleRegistry`] compiled on the calling thread, a whole stack or the
/// prefix a stage question or a sample compiles, for the tests that count the compiles one request
/// costs the catalog owner. Each `#[test]` function runs on its own thread and a worker on its own,
/// so this counts one test's owner-side compiles and nothing a worker compiles.
#[cfg(test)]
pub(crate) mod stack_compiles {
    use std::cell::Cell;

    thread_local! {
        static COMPILED: Cell<u64> = const { Cell::new(0) };
    }

    pub(super) fn count() {
        COMPILED.with(|count| count.set(count.get() + 1));
    }

    /// The compiles this thread made since it last asked.
    pub(crate) fn take() -> u64 {
        COMPILED.with(|count| count.replace(0))
    }
}
