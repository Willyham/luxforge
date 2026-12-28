//! The one committed snapshot of what the built-in registry publishes: `module.list` with its
//! `host` array beside the modules, and every method `schema.list` generates from those
//! descriptors, with its parameters, the source kinds it applies to and each superseded field. It
//! is the one place the built-in modules, their actions, queries, effects (with their stage, order,
//! maskable flag and sources) and controls (with their variants) are written down, so registering
//! a module changes this file and no hand-kept list elsewhere, and a change that was meant to keep
//! the descriptors identical proves it byte for byte.
//!
//! Regenerate it after an intentional descriptor change, then review the diff:
//!
//! ```sh
//! cargo test -p luxforge-core --test modules -- --ignored generate_builtin_descriptor_snapshot
//! ```

use luxforge_core::{
    Availability, ModuleRegistry, RegistryOptions, capabilities::host::TASK_PREFIX,
};
use luxforge_testbase::paths;
use luxforge_testkit::client::Owner;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// Exercise method resolution outside core: a Provider method answers the registry's descriptor,
/// never the raw module's available one through Deref.
#[test]
fn registry_availability_is_consistent_through_public_lookups() {
    let disabled = ["luxforge.basic".to_owned()];
    let registry = ModuleRegistry::assemble(&RegistryOptions {
        disabled: &disabled,
        ..RegistryOptions::default()
    })
    .unwrap();
    let listed = registry
        .descriptors()
        .into_iter()
        .find(|descriptor| descriptor.id == disabled[0])
        .unwrap();
    assert_eq!(
        listed.availability,
        Availability::Unavailable {
            reason: "turned off when Luxforge started (--disable-module)".into(),
        }
    );
    let module = registry.module(&disabled[0]).unwrap();
    assert_eq!(module.descriptor(), listed);
    for action in &listed.actions {
        let (provider, declared) = registry.action(&action.id).unwrap();
        assert_eq!(provider.descriptor(), listed);
        assert_eq!(declared, action);
    }
    for effect in &listed.effects {
        let (provider, declared) = registry.effect(&effect.id).unwrap();
        assert_eq!(provider.descriptor(), listed);
        assert_eq!(declared, effect);
    }
    // Raw hooks remain accessible deliberately; their descriptor is not the registry answer.
    assert!((*module).descriptor().is_available());
}

fn snapshot_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/modules/builtin-descriptors.json")
}

/// The committed snapshot of what a developer run serves beyond the built-in registry: the test
/// modules' descriptors and the methods they generate, which a qualification corpus recipe driving
/// the developer candidate producer is checked against.
fn developer_snapshot_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/modules/developer-descriptors.json")
}

/// `module.list`'s developer-only modules and the methods they generate, as a JSON client reads
/// them from an owner serving [`ModuleRegistry::developer`], pretty-printed with a trailing
/// newline.
fn published_developer() -> String {
    let catalog = paths::temp_catalog("developer-descriptors");
    let owner = Owner::start(&catalog, ModuleRegistry::developer(), "descriptor-snapshot")
        .expect("an owner");
    let client = owner.client();
    let listed = owner
        .call(client, "module.list", json!({}))
        .expect("module.list");
    let schema = owner
        .call(client, "schema.list", json!({}))
        .expect("schema.list");
    owner.close().expect("the owner stops");
    let _ = std::fs::remove_file(&catalog);
    let modules: Vec<Value> = listed["modules"]
        .as_array()
        .expect("a module list")
        .iter()
        .filter(|module| module["developer"] == json!(true))
        .cloned()
        .collect();
    let registry = ModuleRegistry::developer();
    let mut names = Vec::new();
    for descriptor in registry
        .descriptors()
        .into_iter()
        .filter(|descriptor| descriptor.developer)
    {
        names.extend(descriptor.actions.iter().map(|action| {
            registry
                .resolve_action(&action.id)
                .expect("a registered action")
                .method()
        }));
        names.extend(descriptor.queries.iter().map(|query| {
            registry
                .resolve_query(&query.id)
                .expect("a registered query")
                .method()
        }));
        names.extend(
            descriptor
                .tasks
                .iter()
                .map(|task| format!("{TASK_PREFIX}{}", task.id)),
        );
    }
    let methods: Map<String, Value> = names
        .into_iter()
        .map(|name| {
            let schema = schema["methods"]
                .get(&name)
                .unwrap_or_else(|| panic!("schema.list does not list {name}"))
                .clone();
            (name, schema)
        })
        .collect();
    let snapshot = json!({
        "module.list": {"modules": modules},
        "schema.list": {"methods": methods},
    });
    let mut text = serde_json::to_string_pretty(&snapshot).expect("JSON");
    text.push('\n');
    text
}

/// `module.list` and the generated part of `schema.list`, as a JSON client reads them from an
/// owner serving [`ModuleRegistry::builtin`], pretty-printed with a trailing newline.
fn published() -> String {
    let catalog = paths::temp_catalog("builtin-descriptors");
    let owner =
        Owner::start(&catalog, ModuleRegistry::builtin(), "descriptor-snapshot").expect("an owner");
    let client = owner.client();
    let listed = owner
        .call(client, "module.list", json!({}))
        .expect("module.list");
    let schema = owner
        .call(client, "schema.list", json!({}))
        .expect("schema.list");
    owner.close().expect("the owner stops");
    let _ = std::fs::remove_file(&catalog);

    // `schema.list` repeats both descriptor arrays under the same keys, without what `module.list`
    // adds to each module; the snapshot holds them once.
    let mut descriptors = listed["modules"].clone();
    for module in descriptors.as_array_mut().expect("a module list") {
        let module = module.as_object_mut().expect("a module");
        for added in ["origin", "placements", "enabled"] {
            assert!(module.remove(added).is_some(), "module.list adds {added}");
        }
    }
    assert_eq!(schema["modules"], descriptors);
    assert_eq!(schema["host"], listed["host"]);

    // The methods the registry generates from the modules' and the host's descriptors, and not the
    // host's own fixed methods, which their own tests describe.
    let registry = ModuleRegistry::builtin();
    let descriptors = registry
        .descriptors()
        .into_iter()
        .chain(registry.host_descriptors());
    let mut names = Vec::new();
    for descriptor in descriptors {
        names.extend(descriptor.actions.iter().map(|action| {
            registry
                .resolve_action(&action.id)
                .expect("a registered action")
                .method()
        }));
        names.extend(descriptor.queries.iter().map(|query| {
            registry
                .resolve_query(&query.id)
                .expect("a registered query")
                .method()
        }));
        names.extend(
            descriptor
                .tasks
                .iter()
                .map(|task| format!("{TASK_PREFIX}{}", task.id)),
        );
    }
    let methods: Map<String, Value> = names
        .into_iter()
        .map(|name| {
            let schema = schema["methods"]
                .get(&name)
                .unwrap_or_else(|| panic!("schema.list does not list {name}"))
                .clone();
            (name, schema)
        })
        .collect();
    let snapshot = json!({
        "module.list": listed,
        "schema.list": {"methods": methods},
    });
    let mut text = serde_json::to_string_pretty(&snapshot).expect("JSON");
    text.push('\n');
    text
}

#[test]
fn the_built_in_descriptors_match_the_committed_snapshot() {
    matches_snapshot(
        &snapshot_path(),
        &published(),
        "generate_builtin_descriptor_snapshot",
    );
}

#[test]
fn the_developer_descriptors_match_the_committed_snapshot() {
    matches_snapshot(
        &developer_snapshot_path(),
        &published_developer(),
        "generate_developer_descriptor_snapshot",
    );
}

/// `published` is the snapshot committed at `path`, or a failure naming the first difference and
/// the `generator` that rewrites it.
fn matches_snapshot(path: &std::path::Path, published: &str, generator: &str) {
    let committed = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
    if committed == published {
        return;
    }
    let line = committed
        .lines()
        .zip(published.lines())
        .position(|(committed, published)| committed != published)
        .unwrap_or_else(|| committed.lines().count().min(published.lines().count()));
    let around = |text: &str| -> String {
        text.lines()
            .skip(line.saturating_sub(3))
            .take(7)
            .collect::<Vec<_>>()
            .join("\n")
    };
    panic!(
        "the registry no longer publishes {}: first difference at line {}\n\
         committed:\n{}\npublished:\n{}\n\
         If the change is intended, regenerate it with `cargo test -p luxforge-core --test \
         modules -- --ignored {generator}` and review the diff.",
        path.display(),
        line + 1,
        around(&committed),
        around(published),
    );
}

/// The snapshot is of an ordinary run, which serves no test module. Outside developer mode
/// `schema.list` names no method a developer-only module generates; a developer run lists every
/// ordinary method unchanged and adds exactly the test modules' ones.
#[test]
fn schema_list_names_developer_only_methods_only_in_developer_mode() {
    let listed = |registry: ModuleRegistry, name: &str| -> Map<String, Value> {
        let catalog = paths::temp_catalog(name);
        let owner = Owner::start(&catalog, registry, "developer-methods").expect("an owner");
        let client = owner.client();
        let schema = owner
            .call(client, "schema.list", json!({}))
            .expect("schema.list");
        owner.close().expect("the owner stops");
        let _ = std::fs::remove_file(&catalog);
        schema["methods"].as_object().expect("a method map").clone()
    };
    let ordinary = listed(ModuleRegistry::builtin(), "schema-ordinary");
    let developer = listed(ModuleRegistry::developer(), "schema-developer");

    let registry = ModuleRegistry::developer();
    let mut generated = Vec::new();
    for descriptor in registry
        .descriptors()
        .into_iter()
        .filter(|descriptor| descriptor.developer)
    {
        generated.extend(descriptor.actions.iter().map(|action| {
            registry
                .resolve_action(&action.id)
                .expect("a registered action")
                .method()
        }));
        generated.extend(descriptor.queries.iter().map(|query| {
            registry
                .resolve_query(&query.id)
                .expect("a registered query")
                .method()
        }));
        generated.extend(
            descriptor
                .tasks
                .iter()
                .map(|task| format!("{TASK_PREFIX}{}", task.id)),
        );
    }
    assert!(
        generated.contains(&"edit.set-controls".to_owned()),
        "{generated:?}"
    );
    // A developer run's luxforge.ai also declares the scene and depth analyses: until their models
    // are qualified, only the developer fakes serve them.
    generated.extend([
        "task.analyse-scene".to_owned(),
        "task.analyse-depth".to_owned(),
    ]);
    // The host's developer-only methods: loading an external module from a folder.
    generated.extend([
        "module.folder.load".to_owned(),
        "module.folder.remove".to_owned(),
    ]);
    for method in &generated {
        assert!(
            !ordinary.contains_key(method),
            "{method} outside developer mode"
        );
        assert!(developer.contains_key(method), "{method} in developer mode");
    }
    for (method, schema) in &ordinary {
        // A developer run also offers the developer models, so the generative task's `model`
        // choice gains them first and nothing else of its schema changes.
        if method == "task.fill-generative" {
            let mut expected = schema.clone();
            let model = expected["parameters"]
                .as_array_mut()
                .expect("parameters")
                .iter_mut()
                .find(|parameter| parameter["name"] == "model")
                .expect("a model parameter");
            let mut options = vec![json!("fake-generator")];
            options.extend(model["options"].as_array().expect("model options").clone());
            model["options"] = Value::Array(options);
            assert_eq!(developer.get(method), Some(&expected), "{method}");
            continue;
        }
        assert_eq!(developer.get(method), Some(schema), "{method}");
    }
    assert_eq!(developer.len(), ordinary.len() + generated.len());
}

#[test]
#[ignore = "writes the committed snapshot; run it only after an intended descriptor change"]
fn generate_builtin_descriptor_snapshot() {
    let path = snapshot_path();
    std::fs::create_dir_all(path.parent().expect("a directory")).expect("the fixture directory");
    std::fs::write(&path, published()).expect("the snapshot is written");
}

#[test]
#[ignore = "writes the committed snapshot; run it only after an intended descriptor change"]
fn generate_developer_descriptor_snapshot() {
    let path = developer_snapshot_path();
    std::fs::write(&path, published_developer()).expect("the snapshot is written");
}
