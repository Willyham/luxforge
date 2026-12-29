//! The `luxforge.presets` module and the host's composite plans end to end, through the real
//! `EditorService`: `apply-settings` commits one entry whose stack equals the same fields sent through
//! the individual `edit.set-*` actions, leaves every field it does not name alone, is a no-op when
//! it changes nothing, undoes to the stack from before it, refuses every bad step with nothing
//! written, drafts exactly what it commits, and on a masked photo edits the global layer as the
//! direct action does.
//!
//! The descriptor, the generic `settings-origin` and `settings` checks, the `presets` control's registration
//! rules and the module's own parse, plan and label are proved in-crate next to their code.

use luxforge_core::{
    ActionDescriptor, ActionInput, ActionPlan, AssetId, Availability, BASIC_EFFECT, CURVE_EFFECT,
    Draft, EditorService, Error, ErrorKind, Layer, MaskId, ModuleDescriptor, ModuleRegistry,
    Mutation, MutationOutcome, OwnerHandle, ParameterDescriptor, ParameterKind, Processing, Recipe,
    StageContext, ToolModule,
};
use luxforge_test_macros::slow;
use luxforge_testbase::paths::{self, jpeg};
use luxforge_testkit::client::{self, call, open, refused};
use luxforge_testkit::fixtures;
use serde_json::{Map, Value, json};
use std::{fs, path::PathBuf, sync::Arc};

// -------------------------------------------------------------------------------------------
// Shared helpers.
// -------------------------------------------------------------------------------------------

fn mutation(revision: u64, request: &str) -> Mutation {
    fixtures::mutation(revision, request, "presets-test")
}

/// A service over a fresh catalog with the JPEG fixture imported.
fn opened(name: &str, registry: Option<ModuleRegistry>) -> (EditorService, AssetId, PathBuf) {
    let path = paths::temp_catalog(&format!("presets-{name}"));
    let mut service = match registry {
        Some(registry) => EditorService::open_with(&path, Arc::new(registry)),
        None => EditorService::open(&path),
    }
    .expect("a catalog");
    let asset = service.import(&jpeg()).expect("an import").asset.id;
    (service, asset, path)
}

fn revision(service: &EditorService, asset: &AssetId) -> u64 {
    service.state(asset).expect("state").revision
}

fn entries(service: &EditorService, asset: &AssetId) -> usize {
    service
        .history(asset, None, 100)
        .expect("history")
        .entries
        .len()
}

fn recipe(service: &EditorService, asset: &AssetId) -> Recipe {
    service
        .state(asset)
        .expect("state")
        .current_entry
        .snapshot
        .recipe
}

/// A stack as its effects, formats and payloads in order: what two stacks built by different
/// requests share, since every commit mints fresh layer identities.
fn contents(layers: &[Layer]) -> Vec<(String, u32, Value)> {
    layers
        .iter()
        .map(|layer| {
            (
                layer.effect_id.clone(),
                layer.effect_format,
                layer.payload.clone(),
            )
        })
        .collect()
}

fn apply_preset(
    service: &mut EditorService,
    asset: &AssetId,
    request: &str,
    parameters: Value,
) -> Result<luxforge_core::MutationResult, Error> {
    let current = revision(service, asset);
    service.apply_action(
        asset,
        mutation(current, request),
        "apply-settings",
        parameters,
    )
}

/// A settings set over the presettable photo modules Basic, Presence, the mixer, the vignette and
/// grain.
fn soft_film() -> Value {
    json!({
        "set-basic": {"exposure": 0.35, "contrast": 12, "temperature": 5, "tint": -3, "vibrance": 10},
        "set-presence": {"texture": 20, "clarity": -10, "dehaze": 5},
        "set-mixer": {"blue-saturation": -20, "red-hue": 10},
        "set-vignette": {"amount": -18, "midpoint": 40, "roundness": 0, "feather": 50},
        "set-grain": {"amount": 30, "size": 40},
    })
}

/// The refusal every rejected request must leave behind: nothing written, so the revision and the
/// entry count are where they were and the request identity is still free.
fn assert_refused(
    service: &mut EditorService,
    asset: &AssetId,
    case: &str,
    settings: Value,
    kind: ErrorKind,
    detail: &str,
) {
    let (before, count) = (revision(service, asset), entries(service, asset));
    let stack = recipe(service, asset);
    let error = apply_preset(
        service,
        asset,
        "refused",
        json!({"settings": settings, "origin": {"kind": "preset", "name": "Refused"}}),
    )
    .expect_err(case);
    assert_eq!(error.kind, kind, "{case}: {error}");
    assert_eq!(error.detail, detail, "{case}");
    assert_eq!(revision(service, asset), before, "{case}: revision");
    assert_eq!(entries(service, asset), count, "{case}: entries");
    assert_eq!(recipe(service, asset), stack, "{case}: stack");
}

// -------------------------------------------------------------------------------------------
// One entry whose stack equals the individual actions.
// -------------------------------------------------------------------------------------------

/// A preset over Basic, Presence, the mixer, the vignette and grain commits exactly one entry, stored
/// under its own identity, label and parameters, and its stack and pixels equal the same fields
/// sent through the `edit.set-*` actions one by one on a fresh asset.
#[test]
#[slow]
fn a_preset_commits_one_entry_whose_stack_equals_the_individual_actions() {
    let (mut service, asset, path) = opened("one-entry", None);
    let sent = json!({"settings": soft_film(), "origin": {"kind": "preset", "name": "Soft film", "preset_id": "preset-000000001"}});
    let (before, count) = (revision(&service, &asset), entries(&service, &asset));
    let result = apply_preset(&mut service, &asset, "apply", sent.clone()).expect("applied");
    assert_eq!(result.outcome, MutationOutcome::Applied);
    assert_eq!(result.revision, before + 1, "one revision");
    assert_eq!(entries(&service, &asset), count + 1, "one entry");
    let entry = service.state(&asset).expect("state").current_entry;
    assert_eq!(Some(&entry.id), result.created_entry_id.as_ref());
    assert_eq!(entry.action_id, "apply-settings");
    assert_eq!(entry.label, "Preset: Soft film");
    let mut expected = sent.clone();
    expected["amount"] = json!(100.0);
    assert_eq!(
        entry.parameters, expected,
        "the entry stores the request with its default Amount"
    );

    // A retried request returns the original result and writes nothing more.
    let retried = service
        .apply_action(
            &asset,
            mutation(before, "apply"),
            "apply-settings",
            sent.clone(),
        )
        .expect("a retry");
    assert!(retried.deduplicated);
    assert_eq!(retried.created_entry_id, result.created_entry_id);
    assert_eq!(entries(&service, &asset), count + 1);

    // The same fields through the individual actions, one entry each, on a fresh asset.
    let (mut stepwise, other, other_path) = opened("one-entry-stepwise", None);
    for (index, (action, fields)) in soft_film()
        .as_object()
        .expect("a settings set")
        .iter()
        .enumerate()
    {
        let current = revision(&stepwise, &other);
        stepwise
            .apply_action(
                &other,
                mutation(current, &format!("step-{index}")),
                action,
                fields.clone(),
            )
            .unwrap_or_else(|error| panic!("{action}: {error}"));
    }
    let preset = recipe(&service, &asset);
    let reference = recipe(&stepwise, &other);
    assert_eq!(
        contents(&preset.layers),
        contents(&reference.layers),
        "the same effects, formats, payloads and order"
    );
    assert_eq!(
        preset
            .layers
            .iter()
            .map(|layer| layer.effect_id.as_str())
            .collect::<Vec<_>>(),
        [
            luxforge_core::BASIC_EFFECT,
            luxforge_core::MIXER_EFFECT,
            luxforge_core::PRESENCE_EFFECT,
            luxforge_core::VIGNETTE_EFFECT,
            luxforge_core::GRAIN_EFFECT,
        ],
        "each layer at the place its stage and order name"
    );
    let rendered = service.render_current(&asset).expect("the preset renders");
    let expected = stepwise
        .render_current(&other)
        .expect("the stepwise stack renders");
    assert_eq!(
        (rendered.width, rendered.height),
        (expected.width, expected.height)
    );
    assert!(
        rendered.rgba[..] == expected.rgba[..],
        "the preset's pixels equal the stepwise stack's"
    );

    drop((service, stepwise));
    fs::remove_file(path).expect("the catalog is removed");
    fs::remove_file(other_path).expect("the catalog is removed");
}

/// A preset changes only the fields it names: a Basic field set before it, and not named by it,
/// keeps its value in the same layer, updated in place.
#[test]
fn fields_a_preset_does_not_name_keep_their_values() {
    let (mut service, asset, path) = opened("untouched", None);
    service
        .apply_action(
            &asset,
            mutation(0, "contrast"),
            "set-basic",
            json!({"contrast": 30}),
        )
        .expect("a contrast");
    let before = recipe(&service, &asset);
    apply_preset(
        &mut service,
        &asset,
        "exposure",
        json!({"settings": {"set-basic": {"exposure": 0.5}}, "origin": {"kind": "preset", "name": "Brighter"}}),
    )
    .expect("applied");
    let after = recipe(&service, &asset);
    assert_eq!(after.layers.len(), 1);
    assert_eq!(after.layers[0].id, before.layers[0].id, "updated in place");
    assert_eq!(
        after.layers[0].payload,
        json!({"contrast": 30.0, "exposure": 0.5}),
        "contrast is untouched"
    );
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

/// Applying a preset whose fields already hold is a no-op: no entry, no revision, and the request
/// is recorded so a retry is deduplicated.
#[test]
fn applying_the_same_preset_twice_is_a_no_op_the_second_time() {
    let (mut service, asset, path) = opened("twice", None);
    let sent = json!({"settings": soft_film(), "origin": {"kind": "preset", "name": "Soft film"}});
    apply_preset(&mut service, &asset, "first", sent.clone()).expect("applied");
    let (before, count) = (revision(&service, &asset), entries(&service, &asset));
    let stack = recipe(&service, &asset);
    let second = apply_preset(&mut service, &asset, "second", sent.clone()).expect("a no-op");
    assert_eq!(second.outcome, MutationOutcome::NoOp);
    assert_eq!(second.created_entry_id, None);
    assert_eq!(second.revision, before);
    assert_eq!(revision(&service, &asset), before);
    assert_eq!(entries(&service, &asset), count, "no new entry");
    assert_eq!(recipe(&service, &asset), stack, "the same snapshot");
    let retried = service
        .apply_action(&asset, mutation(before, "second"), "apply-settings", sent)
        .expect("a retried no-op");
    assert!(retried.deduplicated);
    assert_eq!(retried.outcome, MutationOutcome::NoOp);
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

/// Undo returns to the stack from before the preset, and redo returns to the preset's stack.
#[test]
fn undo_returns_to_the_stack_from_before_the_preset() {
    let (mut service, asset, path) = opened("undo", None);
    service
        .apply_action(
            &asset,
            mutation(0, "exposure"),
            "set-basic",
            json!({"exposure": -1}),
        )
        .expect("an exposure");
    let before = recipe(&service, &asset);
    apply_preset(
        &mut service,
        &asset,
        "apply",
        json!({"settings": soft_film(), "origin": {"kind": "preset", "name": "Soft film"}}),
    )
    .expect("applied");
    let applied = recipe(&service, &asset);
    assert_ne!(applied, before);
    let current = revision(&service, &asset);
    service
        .undo(&asset, mutation(current, "undo"))
        .expect("an undo");
    assert_eq!(recipe(&service, &asset), before, "the pre-preset stack");
    let current = revision(&service, &asset);
    service
        .redo(&asset, mutation(current, "redo"))
        .expect("a redo");
    assert_eq!(
        recipe(&service, &asset),
        applied,
        "the preset's stack again"
    );
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

// -------------------------------------------------------------------------------------------
// Refusals: nothing written.
// -------------------------------------------------------------------------------------------

/// Every refused step refuses the whole preset before anything is written, including steps that
/// follow a valid one, so no partial stack is ever committed.
#[test]
fn a_bad_step_refuses_the_whole_preset_and_writes_nothing() {
    let (mut service, asset, path) = opened("refusals", None);
    for (case, settings, kind, detail) in [
        (
            "an unknown action",
            json!({"set-nothing": {"amount": 1}}),
            ErrorKind::Validation,
            "unknown action set-nothing",
        ),
        (
            "a transform, which is not a field patch",
            json!({"transform": {"transform": "rotate-left"}}),
            ErrorKind::Validation,
            "transform is not a field-patch action",
        ),
        (
            "a crop, which is not a field patch",
            json!({"crop": {"angle": 0}}),
            ErrorKind::Validation,
            "crop is not a field-patch action",
        ),
        (
            "a reset, which is not a field patch",
            json!({"reset-basic": {"exposure": 0}}),
            ErrorKind::Validation,
            "reset-basic is not a field-patch action",
        ),
        (
            "a field out of range",
            json!({"set-basic": {"exposure": 9}}),
            ErrorKind::Validation,
            "parameter exposure must be a number within -5..=5",
        ),
        (
            "a field the action does not declare",
            json!({"set-basic": {"brightness": 1}}),
            ErrorKind::Validation,
            "unknown parameter brightness for action set-basic",
        ),
        (
            "a bad step after a valid one",
            json!({"set-basic": {"exposure": 1}, "set-vignette": {"amount": 500}}),
            ErrorKind::Validation,
            "parameter amount must be a number within -100..=100",
        ),
    ] {
        assert_refused(&mut service, &asset, case, settings, kind, detail);
    }
    // Nothing was recorded under the refused request identity, so it is still free to use.
    let result = apply_preset(
        &mut service,
        &asset,
        "refused",
        json!({"settings": {"set-basic": {"exposure": 1}}, "origin": {"kind": "preset", "name": "Refused"}}),
    )
    .expect("the request identity was never stored");
    assert_eq!(result.outcome, MutationOutcome::Applied);
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

/// A name or source that is empty or only whitespace would label an entry with nothing, so the
/// generic check refuses it and nothing is written.
#[test]
fn an_empty_or_blank_name_is_refused() {
    let (mut service, asset, path) = opened("names", None);
    for (origin, expected) in [
        (
            json!({"kind": "preset", "name": ""}),
            "parameter origin is not a usable origin: name must not be empty",
        ),
        (
            json!({"kind": "preset", "name": "  "}),
            "parameter origin is not a usable origin: name must not be empty",
        ),
        (
            json!({"kind": "paste", "source": "\u{3000}"}),
            "parameter origin is not a usable origin: source must not be empty",
        ),
    ] {
        let error = apply_preset(
            &mut service,
            &asset,
            "blank",
            json!({"settings": {"set-basic": {"exposure": 1}}, "origin": origin}),
        )
        .expect_err("a blank name");
        assert_eq!(error.kind, ErrorKind::Validation, "{origin}");
        assert_eq!(error.detail, expected, "{origin}");
    }
    assert_eq!(revision(&service, &asset), 0);
    assert_eq!(entries(&service, &asset), 1, "only the import entry");
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

/// The built-in providers with one registered unavailable, through the one assembly the
/// desktop's `--disable-module` uses.
fn disabled(id: &str) -> ModuleRegistry {
    ModuleRegistry::assemble(&luxforge_core::RegistryOptions {
        disabled: &[id.to_owned()],
        ..luxforge_core::RegistryOptions::default()
    })
    .expect("a registered module")
}

/// A step whose module is registered but unavailable is refused by name, and nothing is written,
/// even though the steps of available modules in the same preset would have planned.
#[test]
fn a_step_of_an_unavailable_module_is_refused() {
    let (mut service, asset, path) = opened("unavailable", Some(disabled("luxforge.presence")));
    assert_refused(
        &mut service,
        &asset,
        "an unavailable module",
        json!({"set-basic": {"exposure": 1}, "set-presence": {"clarity": 10}}),
        ErrorKind::Incompatible,
        "unavailable module luxforge.presence",
    );
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

/// A step whose module does not apply to the photo is skipped before its availability counts: on
/// a JPEG, a disabled RAW module's `set-raw` is reported skipped, not refused, and the rest of the
/// preset applies.
#[test]
fn a_step_of_an_unavailable_module_that_does_not_apply_is_skipped() {
    let (mut service, asset, path) = opened("unavailable-raw", Some(disabled("luxforge.raw")));
    let result = service
        .run_action(
            &asset,
            mutation(0, "unavailable-raw"),
            "apply-settings",
            json!({
                "settings": {
                    "set-basic": {"exposure": 1},
                    "set-raw": {"white-balance": "as-shot"},
                },
                "origin": {"kind": "preset", "name": "Both kinds"},
            }),
        )
        .expect("the applicable step applies");
    assert_eq!(result.mutation.outcome, MutationOutcome::Applied);
    assert_eq!(
        serde_json::to_value(&result.skipped).expect("serializable"),
        json!([{"action": "set-raw", "reason": "RAW does not apply to a JPEG photo"}])
    );
    let layers = recipe(&service, &asset).layers;
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].effect_id, BASIC_EFFECT);
    assert_eq!(layers[0].payload, json!({"exposure": 1.0}));
    // The same module is refused where it does apply: sent alone, `set-raw` names it.
    let alone = service
        .run_action(
            &asset,
            mutation(result.mutation.revision, "raw-alone"),
            "set-raw",
            json!({"white-balance": "as-shot"}),
        )
        .expect_err("an unavailable module");
    assert_eq!(alone.detail, "unavailable module luxforge.raw");
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

/// A disabled presets module owns no effect the commit-time compile could refuse, so the host
/// refuses its action by the module's own availability, and nothing is written.
#[test]
fn an_unavailable_presets_module_applies_nothing() {
    let (mut service, asset, path) =
        opened("unavailable-presets", Some(disabled("luxforge.presets")));
    assert_refused(
        &mut service,
        &asset,
        "an unavailable presets module",
        json!({"set-basic": {"exposure": 1}}),
        ErrorKind::Incompatible,
        "unavailable module luxforge.presets",
    );
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

/// A test module with no effects whose actions plan composites of their own: `compose-steps`
/// composes `count` Basic exposure steps, and `set-nested` is a field patch whose plan is itself a
/// composite, which the host refuses as a step.
struct Composer(ModuleDescriptor);

impl Composer {
    fn shared() -> Arc<dyn ToolModule> {
        let parameter = |name: &str, kind: ParameterKind| {
            ParameterDescriptor::new(name, kind)
                .required(true)
                .notes("test")
        };
        Arc::new(Self(ModuleDescriptor {
            id: "test.composer".into(),
            title: "Composer".into(),
            hint: None,
            effects: Vec::new(),
            actions: vec![
                ActionDescriptor {
                    id: "compose-steps".into(),
                    title: "Compose steps".into(),
                    notes: "composes count Basic exposure steps".into(),
                    patch: false,
                    preset: true,
                    analysis: None,
                    shortcut: None,
                    accepts_candidate: false,
                    parameters: vec![parameter(
                        "count",
                        ParameterKind::Integer { min: 0, max: 64 },
                    )],
                },
                ActionDescriptor {
                    id: "set-nested".into(),
                    title: "Set nested".into(),
                    notes: "a field patch whose plan is a composite".into(),
                    patch: true,
                    preset: true,
                    analysis: None,
                    shortcut: None,
                    accepts_candidate: false,
                    parameters: vec![parameter(
                        "exposure",
                        ParameterKind::Number {
                            min: -5.0,
                            max: 5.0,
                        },
                    )],
                },
            ],
            queries: Vec::new(),
            controls: Vec::new(),
            reset: None,
            canvas: None,
            developer: false,
            collapsed: false,
            layout: luxforge_core::ModuleLayout::Stacked,
            availability: Availability::Available,
            ..ModuleDescriptor::default()
        }))
    }

    fn exposure(value: Value) -> ActionInput {
        ActionInput {
            action_id: "set-basic".into(),
            parameters: json!({"exposure": value})
                .as_object()
                .expect("an object")
                .clone(),
        }
    }
}

impl ToolModule for Composer {
    fn descriptor(&self) -> &ModuleDescriptor {
        &self.0
    }
    fn parse(
        &self,
        action_id: &str,
        parameters: &Map<String, Value>,
    ) -> Result<ActionInput, Error> {
        Ok(ActionInput {
            action_id: action_id.into(),
            parameters: parameters.clone(),
        })
    }
    fn plan(&self, input: &ActionInput, _: &StageContext<'_>) -> Result<ActionPlan, Error> {
        Ok(ActionPlan::Compose(match input.action_id.as_str() {
            "compose-steps" => {
                let count = input.parameters["count"].as_u64().expect("a count");
                (1..=count)
                    .map(|step| Self::exposure(json!(step as f64 / 100.0)))
                    .collect()
            }
            _ => vec![Self::exposure(input.parameters["exposure"].clone())],
        }))
    }
    fn validate_payload(&self, _: &str, _: u32, _: &Value) -> Result<(), Error> {
        Err(Error::validation("no effects"))
    }
    fn describe(&self, _: &str, _: u32, _: &Value) -> Result<luxforge_core::LayerReport, Error> {
        Err(Error::validation("no effects"))
    }
    fn compile(
        &self,
        _: &str,
        _: u32,
        _: &Value,
        _: luxforge_core::CompileStage,
    ) -> Result<Processing, Error> {
        Err(Error::validation("no effects"))
    }
}

/// A composite step whose own plan is a composite is refused, and so is a composite of more than
/// sixteen steps; sixteen steps commit as one entry. Nothing is written by a refusal.
#[test]
fn composites_do_not_nest_and_hold_at_most_sixteen_steps() {
    let mut registry = ModuleRegistry::builtin();
    registry
        .register(Composer::shared())
        .expect("a module without effects");
    let (mut service, asset, path) = opened("composer", Some(registry));
    assert_refused(
        &mut service,
        &asset,
        "a nested composite",
        json!({"set-nested": {"exposure": 1}}),
        ErrorKind::Validation,
        "composite actions do not nest",
    );

    let (before, count) = (revision(&service, &asset), entries(&service, &asset));
    let error = service
        .apply_action(
            &asset,
            mutation(before, "seventeen"),
            "compose-steps",
            json!({"count": 17}),
        )
        .expect_err("seventeen steps");
    assert_eq!(error.kind, ErrorKind::Validation);
    assert_eq!(
        error.detail,
        "a composite action holds 17 steps, more than 16"
    );
    assert_eq!(revision(&service, &asset), before);
    assert_eq!(entries(&service, &asset), count);

    let result = service
        .apply_action(
            &asset,
            mutation(before, "sixteen"),
            "compose-steps",
            json!({"count": 16}),
        )
        .expect("sixteen steps");
    assert_eq!(result.outcome, MutationOutcome::Applied);
    assert_eq!(entries(&service, &asset), count + 1, "one entry");
    let stack = recipe(&service, &asset);
    assert_eq!(stack.layers.len(), 1, "every step updated the one layer");
    assert_eq!(
        stack.layers[0].payload,
        json!({"exposure": 0.16}),
        "the last step's value"
    );
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

// -------------------------------------------------------------------------------------------
// Drafts.
// -------------------------------------------------------------------------------------------

/// A draft of `apply-settings` resolves through the same helper a commit does, so its effective
/// recipe is what committing it produces: the layer it updates keeps its identity in both, and the
/// layers it adds match in everything but their fresh identities.
#[test]
fn a_drafted_preset_resolves_to_exactly_what_it_commits() {
    let (mut service, asset, path) = opened("draft", None);
    service
        .apply_action(
            &asset,
            mutation(0, "exposure"),
            "set-basic",
            json!({"exposure": -1}),
        )
        .expect("an exposure");
    let fields =
        json!({"settings": soft_film(), "origin": {"kind": "preset", "name": "Soft film"}});
    let mut draft = Draft::new("apply-settings", asset.clone(), revision(&service, &asset));
    draft.merge(fields.as_object().expect("an object").clone());
    let (drafted, _) = service
        .draft_recipe(&asset, &draft)
        .expect("a draft recipe");
    let unchanged = recipe(&service, &asset);
    assert_ne!(drafted, unchanged, "the draft changes the stack");
    assert_eq!(unchanged.layers.len(), 1, "a draft writes nothing");

    apply_preset(&mut service, &asset, "commit", fields).expect("applied");
    let committed = recipe(&service, &asset);
    assert_eq!(contents(&drafted.layers), contents(&committed.layers));
    assert_eq!(
        drafted.layers[0].id, committed.layers[0].id,
        "the Basic layer is updated in place in both"
    );
    assert_eq!(
        drafted.layers[0], committed.layers[0],
        "the same updated Basic layer"
    );

    // A draft that changes nothing resolves to the current recipe.
    let mut again = Draft::new("apply-settings", asset.clone(), revision(&service, &asset));
    again.merge(
        json!({"settings": soft_film(), "origin": {"kind": "preset", "name": "Soft film"}})
            .as_object()
            .expect("an object")
            .clone(),
    );
    let (unchanged, _) = service.draft_recipe(&asset, &again).expect("a no-op draft");
    assert_eq!(unchanged, committed);
    drop(service);
    fs::remove_file(path).expect("the catalog is removed");
}

#[test]
fn preset_amount_uses_module_defaults_and_validates_whole_sets() {
    let registry = ModuleRegistry::builtin();
    let settings = json!({"set-basic": {"exposure": 2, "contrast": 80}, "set-vignette": {"amount": -40, "midpoint": 30}, "set-curve": {"luminance": [[0, 0.1], [0.5, 0.8], [1, 1]]}});
    let fields = settings.as_object().unwrap();
    let scaled = |amount| {
        luxforge_core::settings_at_amount(&registry.descriptors(), fields, amount).unwrap()
    };
    assert_eq!(
        scaled(100.0),
        *fields,
        "100 is byte-for-byte settings transfer"
    );
    assert_eq!(
        Value::Object(scaled(50.0)),
        json!({"set-basic": {"exposure": 1.0, "contrast": 40.0}, "set-vignette": {"amount": -20.0, "midpoint": 40.0}, "set-curve": {"luminance": [[0.0, 0.05], [0.5, 0.65], [1.0, 1.0]]}})
    );
    assert_eq!(
        scaled(0.0)["set-basic"],
        json!({"exposure": 0.0, "contrast": 0.0})
    );
    assert_eq!(
        scaled(200.0)["set-basic"],
        json!({"exposure": 4.0, "contrast": 100.0})
    );
    for amount in [-1.0, 201.0, f64::NAN, f64::INFINITY] {
        assert!(
            luxforge_core::settings_at_amount(&registry.descriptors(), fields, amount).is_err()
        );
    }
    for unsupported in [
        json!({"auto-tone": {}}),
        json!({"set-raw": {"white-balance": "as-shot"}}),
    ] {
        assert!(
            luxforge_core::settings_at_amount(
                &registry.descriptors(),
                unsupported.as_object().unwrap(),
                50.0
            )
            .is_err()
        );
        assert_eq!(
            luxforge_core::settings_at_amount(
                &registry.descriptors(),
                unsupported.as_object().unwrap(),
                100.0
            )
            .unwrap(),
            *unsupported.as_object().unwrap()
        );
    }
    let falling = json!({"set-curve": {"luminance": [[0, 0.2], [0.4, 0.3], [0.8, 0.4], [1, 0.5]]}});
    let projected = luxforge_core::settings_at_amount(
        &registry.descriptors(),
        falling.as_object().unwrap(),
        200.0,
    )
    .unwrap();
    luxforge_core::check_parameters(
        registry.action("set-curve").unwrap().1,
        &projected["set-curve"],
    )
    .unwrap();
}

#[test]
#[slow]
fn preset_amount_reference_buffers_match_direct_patches_and_preserve_originals() {
    let source_before = fs::read(jpeg()).unwrap();
    for amount in [0.0, 50.0, 100.0, 200.0] {
        let (mut service, asset, path) = opened("amount", None);
        let (mut direct, direct_asset, direct_path) = opened("amount-direct", None);
        for (editor, id) in [(&mut service, &asset), (&mut direct, &direct_asset)] {
            editor
                .apply_action(
                    id,
                    mutation(0, "initial"),
                    "set-basic",
                    json!({"exposure": -1, "saturation": 9}),
                )
                .unwrap();
        }
        let fields = json!({"settings": {"set-basic": {"exposure": 1.5, "contrast": 20}, "set-curve": {"luminance": [[0, 0.05], [0.5, 0.6], [1, 0.95]]}}, "origin": {"kind": "preset", "name": "Amount"}, "amount": amount});
        let mut draft = Draft::new("apply-settings", asset.clone(), revision(&service, &asset));
        draft.merge(fields.as_object().unwrap().clone());
        let (drafted, _) = service.draft_recipe(&asset, &draft).unwrap();
        assert_eq!(entries(&service, &asset), 2, "a draft writes no history");
        apply_preset(&mut service, &asset, "preset", fields).unwrap();
        assert_eq!(
            contents(&drafted.layers),
            contents(&recipe(&service, &asset).layers)
        );
        direct
            .apply_action(
                &direct_asset,
                mutation(1, "direct"),
                "set-basic",
                json!({"exposure": 1.5 * amount / 100.0, "contrast": 20.0 * amount / 100.0}),
            )
            .unwrap();
        direct.apply_action(&direct_asset, mutation(revision(&direct, &direct_asset), "curve"), "set-curve",
            json!({"luminance": [[0.0, 0.05 * amount / 100.0], [0.5, 0.5 + (0.6 - 0.5) * amount / 100.0], [1.0, 1.0 + (0.95 - 1.0) * amount / 100.0]]})).unwrap();
        assert_eq!(
            service.render_current(&asset).unwrap().rgba,
            direct.render_current(&direct_asset).unwrap().rgba,
            "exact reference buffer at {amount}%"
        );
        drop(service);
        drop(direct);
        fs::remove_file(path).unwrap();
        fs::remove_file(direct_path).unwrap();
    }
    assert_eq!(fs::read(jpeg()).unwrap(), source_before);
}

// -------------------------------------------------------------------------------------------
// Masked photos.
// -------------------------------------------------------------------------------------------

/// A linear-gradient mask, then a Basic layer bound to it; with `global`, a global Basic layer
/// first. Returns the mask.
fn masked_basic(service: &mut EditorService, asset: &AssetId, global: bool) -> MaskId {
    if global {
        let current = revision(service, asset);
        service
            .apply_action(
                asset,
                mutation(current, "global"),
                "set-basic",
                json!({"exposure": 0.2, "contrast": 10}),
            )
            .expect("a global Basic layer");
    }
    let current = revision(service, asset);
    let mask = service
        .run_action(
            asset,
            mutation(current, "mask"),
            "mask.create-linear",
            json!({"x0": 0.5, "y0": 0.2, "x1": 0.5, "y1": 0.8}),
        )
        .expect("a mask")
        .mask
        .expect("the created mask");
    let current = revision(service, asset);
    service
        .apply_action(
            asset,
            mutation(current, "masked"),
            "set-basic",
            json!({"exposure": 1.0, "mask": mask}),
        )
        .expect("a masked Basic layer");
    mask
}

/// A stack as its layers' effects, payloads and targets in order, without the identities a fresh
/// layer mints.
fn targets(recipe: &Recipe) -> Vec<(String, Value, Option<MaskId>)> {
    recipe
        .layers
        .iter()
        .map(|layer| {
            (
                layer.effect_id.clone(),
                layer.payload.clone(),
                layer.mask.clone(),
            )
        })
        .collect()
}

/// A preset addresses the global layer, as `set-basic` sent without a mask does. With a global
/// and a masked Basic layer it updates the global one instead of refusing the pair as ambiguous;
/// with only a masked one it creates a global layer instead of editing the masked one. Either way
/// the masked layer keeps its identity, place and payload, and the stack is exactly what the
/// direct action writes from the same starting stack. A draft of the preset resolves the same way.
#[test]
#[slow]
fn a_preset_on_a_masked_photo_edits_the_global_layer_as_the_direct_action_does() {
    for global in [true, false] {
        let (mut service, asset, path) = opened("masked", None);
        let mask = masked_basic(&mut service, &asset, global);
        let before = recipe(&service, &asset);
        let masked_at = before
            .layers
            .iter()
            .position(|layer| layer.mask.as_ref() == Some(&mask))
            .expect("the masked layer");
        let masked_layer = before.layers[masked_at].clone();
        let count = entries(&service, &asset);
        let sent = json!({"settings": {"set-basic": {"exposure": 0.5}}, "origin": {"kind": "preset", "name": "Brighter"}});

        let mut draft = Draft::new("apply-settings", asset.clone(), revision(&service, &asset));
        draft.merge(sent.as_object().expect("an object").clone());
        let (drafted, _) = service
            .draft_recipe(&asset, &draft)
            .unwrap_or_else(|error| panic!("global {global}: the draft: {error}"));

        let result = apply_preset(&mut service, &asset, "preset", sent)
            .unwrap_or_else(|error| panic!("global {global}: {error}"));
        assert_eq!(result.outcome, MutationOutcome::Applied, "global {global}");
        assert_eq!(entries(&service, &asset), count + 1, "one entry");
        let preset = recipe(&service, &asset);
        assert_eq!(
            targets(&drafted),
            targets(&preset),
            "global {global}: the draft resolves to what the preset commits"
        );
        let untouched = preset
            .layers
            .iter()
            .find(|layer| layer.id == masked_layer.id);
        assert_eq!(
            untouched,
            Some(&masked_layer),
            "global {global}: the masked layer is untouched"
        );
        let global_layers: Vec<&Layer> = preset
            .layers
            .iter()
            .filter(|layer| layer.effect_id == luxforge_core::BASIC_EFFECT && layer.mask.is_none())
            .collect();
        assert_eq!(
            global_layers.len(),
            1,
            "global {global}: one global Basic layer"
        );
        let expected = if global {
            json!({"exposure": 0.5, "contrast": 10.0})
        } else {
            json!({"exposure": 0.5})
        };
        assert_eq!(
            global_layers[0].payload, expected,
            "global {global}: the preset's field lands on the global layer"
        );
        if global {
            assert_eq!(
                global_layers[0].id, before.layers[0].id,
                "the global layer is updated in place"
            );
        }

        // The direct action from the same starting stack writes the same stack.
        let current = revision(&service, &asset);
        service
            .undo(&asset, mutation(current, "undo"))
            .expect("an undo");
        assert_eq!(recipe(&service, &asset), before);
        let current = revision(&service, &asset);
        service
            .apply_action(
                &asset,
                mutation(current, "direct"),
                "set-basic",
                json!({"exposure": 0.5}),
            )
            .expect("the direct action");
        let direct = recipe(&service, &asset);
        assert_eq!(
            targets(&preset),
            targets(&direct),
            "global {global}: the preset and the direct action write the same stack"
        );
        assert_eq!(preset.masks, direct.masks);
        drop(service);
        fs::remove_file(path).expect("the catalog is removed");
    }
}

// -------------------------------------------------------------------------------------------
// The Tone curve: a field-patch action whose field is a point list.
// -------------------------------------------------------------------------------------------

/// `set-curve` is presettable like every field-patch action, through the JSON method table: a
/// settings set carrying it is validated by `preset.create`, captured from the curve layer by
/// `preset.capture`, applied by `edit.apply-settings` as one `Preset:` entry whose stack equals the
/// one `edit.set-curve` wrote and which changes only the curve, and exported and re-imported to
/// the same points. A preset acts on the recipe stack, which is the same for a JPEG and a RAW
/// photo; the curve's RAW rendering is the module's own test.
#[test]
fn a_preset_carrying_set_curve_captures_applies_and_round_trips() {
    const ACTOR: &str = "presets-curve";
    let catalog = paths::temp_catalog("presets-curve");
    let (owner, join) = OwnerHandle::start(&catalog).expect("an owner");
    let editor = owner.register();
    let asset = open(&owner, editor, &jpeg(), ACTOR).unwrap()["asset"]["id"].clone();
    let edit = |method: &str, tag: &str, fields: Value| {
        let revision = client::revision(&owner, editor, &asset).unwrap();
        let mut params = json!({
            "asset_id": asset,
            "mutation": client::mutation(revision, &client::request_id(tag), ACTOR),
        });
        params
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        call(&owner, editor, method, params).unwrap_or_else(|error| panic!("{tag}: {error}"))
    };
    let library = |tag: &str| json!({"request_id": client::request_id(tag), "actor": ACTOR});
    let label = || client::state(&owner, editor, &asset).unwrap()["current_entry"]["label"].clone();

    // A Basic layer, then the curve over it.
    edit("edit.set-basic", "contrast", json!({"contrast": 20}));
    let without_curve = client::recipe(&owner, editor, &asset).unwrap();
    let points = json!([[0.0, 0.05], [0.25, 0.2], [0.75, 0.82], [1.0, 0.97]]);
    edit("edit.set-curve", "curve", json!({"luminance": points}));
    let with_curve = client::recipe(&owner, editor, &asset).unwrap();
    assert_eq!(with_curve.layers.len(), 2);

    // Captured from the curve layer, whole or by its one moved field.
    let settings = json!({"set-curve": {"luminance": points}});
    let straight = json!([[0.0, 0.0], [1.0, 1.0]]);
    let whole = json!({"set-curve": {
        "luminance": points, "red": straight, "green": straight, "blue": straight,
        "region-highlights": 0.0, "region-lights": 0.0, "region-darks": 0.0, "region-shadows": 0.0,
        "region-shadow-split": 25.0, "region-midtone-split": 50.0, "region-highlight-split": 75.0,
    }});
    for (fields, settings) in [
        (json!({"set-curve": true}), &whole),
        (json!({"set-curve": ["luminance"]}), &settings),
    ] {
        let captured = call(
            &owner,
            editor,
            "preset.capture",
            json!({"asset_id": asset, "fields": fields}),
        )
        .unwrap();
        assert_eq!(&captured["settings"], settings, "{fields}");
    }

    // Validated: a curve the kind refuses is refused by name, and nothing is stored.
    let seventeen: Vec<[f64; 2]> = (0..17).map(|index| [f64::from(index) / 16.0; 2]).collect();
    for (luminance, refusal) in [
        (
            json!([[0.0, 0.5], [1.0, 0.2]]),
            "parameter luminance has an invalid curve point 1",
        ),
        (
            json!(seventeen),
            "parameter luminance has an invalid curve point count",
        ),
    ] {
        let (code, message) = refused(
            &owner,
            editor,
            "preset.create",
            json!({
                "name": "Refused",
                "settings": {"set-curve": {"luminance": luminance}},
                "mutation": library("refused"),
            }),
        )
        .unwrap();
        assert_eq!(code, "validation", "{luminance}");
        assert!(message.contains(refusal), "{luminance}: {message}");
    }
    let created = call(
        &owner,
        editor,
        "preset.create",
        json!({"name": "Matte", "settings": settings, "mutation": library("create")}),
    )
    .unwrap();
    assert_eq!(created["preset"]["settings"], settings);
    let listed = call(&owner, editor, "preset.list", json!({})).unwrap();
    assert_eq!(listed["presets"].as_array().map(Vec::len), Some(1));
    let preset_id = created["preset"]["id"].clone();

    // Applied where the curve was not: one entry, the stack edit.set-curve wrote, and the Basic
    // layer exactly as it was.
    edit("history.undo", "undo", json!({}));
    assert_eq!(
        client::recipe(&owner, editor, &asset).unwrap(),
        without_curve
    );
    let before = client::revision(&owner, editor, &asset).unwrap();
    let applied = edit(
        "edit.apply-settings",
        "apply",
        json!({"settings": settings, "origin": {"kind": "preset", "name": "Matte", "preset_id": preset_id}}),
    );
    assert_eq!(applied["outcome"], json!("applied"));
    assert_eq!(applied["revision"], json!(before + 1), "one revision");
    assert_eq!(label(), json!("Preset: Matte"));
    let preset = client::recipe(&owner, editor, &asset).unwrap();
    assert_eq!(
        contents(&preset.layers),
        contents(&with_curve.layers),
        "the stack edit.set-curve wrote"
    );
    let basic = |layers: &[Layer]| {
        layers
            .iter()
            .find(|layer| layer.effect_id == BASIC_EFFECT)
            .cloned()
            .expect("a Basic layer")
    };
    assert_eq!(
        basic(&preset.layers),
        basic(&without_curve.layers),
        "only the curve changes"
    );
    assert_eq!(
        preset
            .layers
            .iter()
            .map(|layer| layer.effect_id.as_str())
            .collect::<Vec<_>>(),
        [BASIC_EFFECT, CURVE_EFFECT]
    );

    // Exported and re-imported to the same points, which change nothing when applied again.
    let document = call(
        &owner,
        editor,
        "preset.export",
        json!({"preset_id": preset_id}),
    )
    .unwrap();
    assert_eq!(document["file_name"], json!("Matte.lfpreset"));
    let reimported = call(
        &owner,
        editor,
        "preset.import",
        json!({
            "content": document["content"], "name": "Matte copy", "mutation": library("import"),
        }),
    )
    .unwrap();
    assert_eq!(reimported["preset"]["settings"], settings);
    assert_eq!(
        reimported["report"]["mapped"],
        json!([{
            "setting": "set-curve.luminance", "value": points.to_string(),
            "action": "set-curve", "field": "luminance", "applied": points,
        }])
    );
    let again = edit(
        "edit.apply-settings",
        "again",
        json!({
            "settings": reimported["preset"]["settings"],
            "origin": {"kind": "preset", "name": "Matte copy", "preset_id": reimported["preset"]["id"]},
        }),
    );
    assert_eq!(again["outcome"], json!("no-op"));
    assert_eq!(client::recipe(&owner, editor, &asset).unwrap(), preset);
    owner.stop();
    join.join().expect("the owner joined");
    let _ = fs::remove_file(catalog);
}

#[test]
fn paste_settings_keeps_provenance_matches_direct_edits_and_is_undoable() {
    let original = fs::read(jpeg()).unwrap();
    let (mut service, asset, path) = opened("paste-settings", None);
    let (mut direct, other, other_path) = opened("paste-direct", None);
    for (editor, id) in [(&mut service, &asset), (&mut direct, &other)] {
        editor
            .apply_action(
                id,
                mutation(0, "seed"),
                "set-basic",
                json!({"exposure": -1, "contrast": 30}),
            )
            .unwrap();
    }
    let before = recipe(&service, &asset);
    let parameters = json!({"settings": {"set-basic": {"exposure": 0}}, "origin": {"kind": "paste", "source": "source.jpg", "source_asset": other}});
    let pasted = service
        .apply_action(
            &asset,
            mutation(1, "paste"),
            "apply-settings",
            parameters.clone(),
        )
        .unwrap();
    direct
        .apply_action(
            &other,
            mutation(1, "reset"),
            "set-basic",
            json!({"exposure": 0}),
        )
        .unwrap();
    let entry = service.state(&asset).unwrap().current_entry;
    assert_eq!(entry.label, "Paste settings from source.jpg");
    let mut expected = parameters.clone();
    expected["amount"] = json!(100.0);
    assert_eq!(entry.parameters, expected);
    assert_eq!(
        contents(&recipe(&service, &asset).layers),
        contents(&recipe(&direct, &other).layers)
    );
    assert_eq!(
        recipe(&service, &asset).layers[0].payload["contrast"].as_f64(),
        Some(30.0)
    );
    assert_eq!(
        service.render_current(&asset).unwrap().rgba,
        direct.render_current(&other).unwrap().rgba
    );
    let count = entries(&service, &asset);
    let unchanged = service
        .apply_action(
            &asset,
            mutation(pasted.revision, "again"),
            "apply-settings",
            parameters,
        )
        .unwrap();
    assert_eq!(unchanged.outcome, MutationOutcome::NoOp);
    assert_eq!(entries(&service, &asset), count);
    service
        .undo(&asset, mutation(pasted.revision, "undo-paste"))
        .unwrap();
    assert_eq!(recipe(&service, &asset), before);
    let current = revision(&service, &asset);
    service
        .restore(&asset, mutation(current, "restore-paste"), &entry.id)
        .unwrap();
    assert_eq!(
        contents(&recipe(&service, &asset).layers),
        contents(&entry.snapshot.recipe.layers)
    );
    drop((service, direct));
    assert_eq!(fs::read(jpeg()).unwrap(), original);
    fs::remove_file(path).unwrap();
    fs::remove_file(other_path).unwrap();
}

#[test]
fn paste_settings_refuses_non_patch_steps_atomically() {
    let (mut service, asset, path) = opened("paste-refusals", None);
    for (index, settings) in [
        json!({"apply-settings": {"origin": {"kind": "paste", "source": "nested"}, "settings": {"set-basic": {"exposure": 1}}}}),
        json!({"set-basic": {"exposure": 1}, "unknown": {"value": 1}}),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            service
                .apply_action(
                    &asset,
                    mutation(0, &format!("bad-{index}")),
                    "apply-settings",
                    json!({"origin": {"kind": "paste", "source": "source.jpg"}, "settings": settings})
                )
                .is_err()
        );
        assert_eq!(revision(&service, &asset), 0);
        assert_eq!(entries(&service, &asset), 1);
    }
    drop(service);
    fs::remove_file(path).unwrap();
}

#[test]
fn paste_settings_preserves_masks_and_masked_adjustments() {
    let (mut service, asset, path) = opened("paste-masked", None);
    let mask = masked_basic(&mut service, &asset, true);
    let before = recipe(&service, &asset);
    let current = revision(&service, &asset);
    service
        .apply_action(
            &asset,
            mutation(current, "paste"),
            "apply-settings",
            json!({"origin":{"kind":"paste","source":"source.jpg"},"settings":{"set-basic":{"exposure":0.25}}}),
        )
        .unwrap();
    let after = recipe(&service, &asset);
    assert_eq!(before.masks, after.masks);
    assert_eq!(
        before
            .layers
            .iter()
            .find(|layer| layer.mask.as_ref() == Some(&mask)),
        after
            .layers
            .iter()
            .find(|layer| layer.mask.as_ref() == Some(&mask))
    );
    assert_eq!(
        after
            .layers
            .iter()
            .find(|layer| layer.mask.is_none() && layer.effect_id == BASIC_EFFECT)
            .unwrap()
            .payload["exposure"]
            .as_f64(),
        Some(0.25)
    );
    drop(service);
    fs::remove_file(path).unwrap();
}
