//! Creative profiles end to end over the JSON method table: `preset.import-lut` stores a table and
//! its preset, the preset applies it, and the catalog keeps the table for both.
use luxforge_core::{CREATIVE_EFFECT, ModuleRegistry, PreviewRequest};
use luxforge_testbase::paths::{self, jpeg};
use luxforge_testkit::client::{self, Owner};
use serde_json::{Value, json};
use std::fs;

const ACTOR: &str = "creative";

fn library(tag: &str) -> Value {
    json!({"request_id": tag, "actor": ACTOR})
}

/// A cube that turns every colour into its negative, two points a side.
const NEGATIVE: &str = "LUT_3D_SIZE 2\n1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n";

#[test]
fn an_imported_cube_applies_as_a_preset_and_outlives_its_file() {
    let directory = paths::temp_dir("creative-profile");
    let catalog = directory.join("catalog.sqlite");
    let file = directory.join("Negative.cube");
    fs::write(&file, NEGATIVE).unwrap();
    let owner = Owner::start(&catalog, ModuleRegistry::builtin(), ACTOR).unwrap();
    let editor = owner.client();
    let import =
        |tag: &str, group: &str| json!({"path": file, "group": group, "mutation": library(tag)});
    let imported = owner
        .call(editor, "preset.import-lut", import("lut", "Mine"))
        .unwrap();
    let preset = imported["preset"].clone();
    assert_eq!(
        [&preset["name"], &preset["group"], &preset["unavailable"]],
        [&json!("Negative"), &json!("Mine"), &json!([])]
    );
    // A retry answers the same preset, and the same name in the same group is a conflict.
    let again = owner
        .call(editor, "preset.import-lut", import("lut", "Mine"))
        .unwrap();
    assert_eq!(again["preset"]["id"], preset["id"]);
    let refused = |method: &str, params: Value| owner.refused(editor, method, params).unwrap();
    assert_eq!(
        refused("preset.import-lut", import("other", "Mine")).0,
        "conflict"
    );
    let (code, _) = refused("preset.export", json!({"preset_id": preset["id"]}));
    assert_eq!(code, "unsupported-input");

    // The table is the catalog's own now, and no photo uses it yet: a reopened catalog, which
    // collects what nothing references, still holds it.
    fs::remove_file(&file).unwrap();
    owner.close().unwrap();
    let owner = Owner::start(&catalog, ModuleRegistry::builtin(), ACTOR).unwrap();
    let editor = owner.client();
    let asset = owner.open(editor, &jpeg()).unwrap()["asset"]["id"].clone();
    let edit = |method: &str, fields: Value| {
        let revision = owner.revision(editor, &asset).unwrap();
        let mut params = fields;
        params["asset_id"] = asset.clone();
        params["mutation"] = client::mutation(revision, &client::request_id("edit"), ACTOR);
        owner.call(editor, method, params).unwrap()
    };
    let sample = || {
        owner.prepare(editor, &asset).unwrap();
        let at = json!({"asset_id": asset, "x": 30, "y": 20});
        owner.call(editor, "render.sample", at).unwrap()["rgba"].clone()
    };
    let apply = |amount: f64| {
        let origin = json!({"kind": "preset", "name": "Negative", "preset_id": preset["id"]});
        edit(
            "edit.apply-settings",
            json!({"settings": preset["settings"], "origin": origin, "amount": amount}),
        )
    };
    let plain = sample();
    // The first hover after a restart: the set waits for the table, so the preview has it.
    let draft = owner
        .call(
            editor,
            "draft.begin",
            json!({"asset_id": asset, "action": "apply-settings"}),
        )
        .unwrap()["draft_id"]
        .clone();
    let set = json!({"draft_id": draft, "fields": {"settings": preset["settings"], "amount": 100.0,
            "origin": {"kind": "preset", "name": "Negative", "preset_id": preset["id"]}}});
    owner.call(editor, "draft.set", set).unwrap();
    let request = PreviewRequest::new(editor, serde_json::from_value(asset.clone()).unwrap())
        .draft(serde_json::from_value(draft.clone()).unwrap());
    owner.preview_job(request).unwrap();
    owner
        .call(editor, "draft.cancel", json!({"draft_id": draft}))
        .unwrap();
    apply(100.0);
    let negative = sample();
    for channel in 0..3 {
        let [before, after] = [&plain, &negative].map(|rgba| rgba[channel].as_i64().unwrap());
        assert!((before + after - 255).abs() <= 1, "{plain} {negative}");
    }
    // Half of a negative is middle grey, and the stored profile keeps its table at any amount.
    apply(50.0);
    for channel in 0..3 {
        assert!((127..=128).contains(&sample()[channel].as_i64().unwrap()));
    }
    let captured = owner
        .call(
            editor,
            "preset.capture",
            json!({"asset_id": asset, "groups": ["luxforge.creative"]}),
        )
        .unwrap();
    let mut half = preset["settings"].clone();
    half["set-creative-profile"]["amount"] = json!(50.0);
    assert_eq!(captured["settings"], half);

    edit("edit.reset-creative-profile", json!({}));
    assert_eq!(sample(), plain);
    let recipe = owner.recipe(editor, &asset).unwrap();
    let layer = recipe.layers.last().unwrap();
    assert_eq!(layer.effect_id, CREATIVE_EFFECT);
    assert!(layer.artifacts.is_empty());
    // An amount needs a profile to act on.
    let revision = owner.revision(editor, &asset).unwrap();
    let (code, _) = owner
        .refused(
            editor,
            "edit.set-creative-profile",
            json!({"asset_id": asset, "amount": 40, "mutation": client::mutation(revision, "alone", ACTOR)}),
        )
        .unwrap();
    assert_eq!(code, "validation");
    owner.close().unwrap();
    fs::remove_dir_all(directory).unwrap();
}
