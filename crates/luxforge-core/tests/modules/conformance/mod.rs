//! The field-patch conformance suite: one set of checks every registered field-patch module passes.
//!
//! Basic, the Tone curve, Detail, the colour mixer, Presence, Perspective, the vignette, grain and
//! the developer controls proof
//! share one implementation of everything but their field tables and their compilation
//! (`modules/field_patch.rs`), and the host behaviour they rely on — discovery, drafts, no-ops,
//! request deduplication, resets that keep a layer's identity, one layer per target, history,
//! sample-equals-render on both paths, unavailable providers and reopen — is the host's. So it is
//! proved here once, for every module the built-in registry and the developer controls proof hold
//! in the field-patch shape ([`shape::field_patches`]), over fields of every kind the field patch
//! holds, rather than once per module. The controls proof's layer changes no pixel, so it is held
//! to its payload rules and to rendering nothing, not to the editing journey. A module's own
//! numerics against its frozen reference, its placement and its unique behaviour stay in its own
//! tests; every `patch: true` action, field patch or not, keeps the generic patch check's rules
//! ([`rules::patch_actions`]).
//!
//! The suite is written against the public API only and returns its evidence instead of
//! asserting, so the same code runs as the core's integration test
//! (`tests/modules/field_patch.rs`, in the dev profile) and inside `cargo xtask
//! editor-acceptance` (compiled into `xtask` through a `#[path]` module, in release), which writes
//! what it returns as the acceptance evidence. The two cannot diverge because they are one
//! function. The JSON client it drives the owner with is `luxforge_testkit::client`, the one
//! xtask's acceptance chapters use.
mod journey;
pub mod pixels;
mod rules;
pub mod shape;

pub use luxforge_testkit::client::{Checked, ensure, within};

use luxforge_core::{ModuleRegistry, controls_module};
use luxforge_testkit::client::request_id;
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Arc, time::Instant};

/// Who the suite's mutations name.
pub const ACTOR: &str = "field-patch-conformance";

/// The mutation envelope every asset change the suite makes carries, with a request identity new
/// to this process.
pub fn mutation(revision: u64, tag: &str) -> Value {
    luxforge_testkit::client::mutation(revision, &request_id(tag), ACTOR)
}

/// What one module's run showed, step by step.
#[derive(Default)]
pub struct Evidence {
    checks: Vec<Value>,
}

impl Evidence {
    pub fn record(&mut self, shows: &str, detail: Value) {
        self.checks.push(json!({"shows": shows, "detail": detail}));
    }
}

/// The modules the suite must recognise: the built-in field patches and the developer controls
/// proof, whose fields are the non-numeric kinds. A new field-patch module needs no entry here to
/// be checked; this list only makes sure a descriptor change can never drop one of these from the
/// suite silently.
pub const KNOWN: [&str; 10] = [
    "luxforge.basic",
    "luxforge.curve",
    "luxforge.detail",
    "luxforge.presence",
    "luxforge.mixer",
    "luxforge.point",
    "luxforge.perspective",
    "luxforge.vignette",
    "luxforge.grain",
    "luxforge.controls",
];

/// Run the suite over every field-patch module of the built-in registry with the developer
/// controls proof registered beside them, each against its own new catalog in `out`, on the JPEG
/// `fixture`. Every module is run even when one fails, and the error names each module that failed
/// and the step and property that broke.
pub fn run(fixture: &Path, out: &Path) -> Checked<Value> {
    let started = Instant::now();
    let original = fs::read(fixture)
        .map_err(|error| format!("{} is unreadable: {error}", fixture.display()))?;
    let mut registry = ModuleRegistry::builtin();
    registry
        .register(Arc::new(controls_module()))
        .map_err(|error| format!("the controls proof did not register: {error}"))?;
    let modules = shape::field_patches(&registry);
    let found: Vec<&str> = modules.iter().map(|module| module.id.as_str()).collect();
    for known in KNOWN {
        ensure(
            found.contains(&known),
            format!(
                "{known} is no longer recognised as a field-patch module; the suite found {found:?}"
            ),
        )?;
    }
    let patch_actions = within("every patch action", || rules::patch_actions(&registry))?;
    let sources = pixels::Sources::open(fixture)?;
    // Each module has its own catalog and owner, so the modules run side by side; their results are
    // kept in registration order.
    let outcomes: Vec<Checked<Value>> = std::thread::scope(|scope| {
        let running: Vec<_> = modules
            .iter()
            .map(|module| {
                let (registry, sources) = (&registry, &sources);
                scope.spawn(move || check(registry, module, sources, fixture, out))
            })
            .collect();
        running
            .into_iter()
            .map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|_| Err("the module's check panicked".to_owned()))
            })
            .collect()
    });
    let mut results = Vec::with_capacity(modules.len());
    let mut failures = Vec::new();
    for (module, outcome) in modules.iter().zip(outcomes) {
        match outcome {
            Ok(evidence) => results.push(evidence),
            Err(error) => failures.push(format!("{}: {error}", module.id)),
        }
    }
    ensure(
        fs::read(fixture).ok().as_deref() == Some(original.as_slice()),
        "the original source changed",
    )?;
    if !failures.is_empty() {
        return Err(format!(
            "{} of {} field-patch modules failed conformance:\n{}",
            failures.len(),
            modules.len(),
            failures.join("\n")
        ));
    }
    Ok(json!({
        "status": "passed",
        "modules": found,
        "patch_actions": patch_actions,
        "results": results,
        "elapsed_ms": started.elapsed().as_secs_f64() * 1000.0,
    }))
}

/// Every check for one module: the payload rules in process, then the whole editing journey
/// through the owner, the same catalog with the module unavailable, and the catalog reopened.
fn check(
    registry: &ModuleRegistry,
    module: &shape::FieldPatch,
    sources: &pixels::Sources,
    fixture: &Path,
    out: &Path,
) -> Checked<Value> {
    let started = Instant::now();
    let mut evidence = Evidence::default();
    let payloads = within("payloads", || pixels::payloads(registry, module, sources))?;
    evidence.record(
        "every neutral spelling compiles to nothing, is reported neutral and Neutral, renders the shared source allocation and changes no byte on the linear path; each field retains its declared values independently of compiled pixel work; an inactive stored configuration preserves exact byte and linear identity with source sharing; active payloads compile processing, whole payloads render distinct images, and a developer proof renders nothing",
        payloads,
    );
    let rules = within("the field-patch rules", || {
        rules::rules(registry, module, sources.stage())
    })?;
    evidence.record(
        "every field of every kind reads at the edges of its declaration while a value its declaration refuses, a non-object, another effect and an undeclared format are refused by name; a patch commits only a non-neutral layer holding the canonical payload, merges over the stored layer in place, is a no-op when it changes nothing however spelled, drops a field set back to its default, and a reset keeps the layer and stores {}; each field alone commits, updates and clears by value; two layers for one target refuse planning by name; labels and descriptions follow the declared rules and values fill every default",
        rules,
    );
    let refusals = within("stored payloads", || {
        pixels::stored_refusals(registry, module, sources)
    })?;
    evidence.record(
        "a stored layer of an undeclared format is incompatible and is not rendered, an unknown field, a value its declaration refuses and a non-object payload are refused by name, and nothing is rewritten",
        refusals,
    );
    let ambiguous = within("two global layers", || {
        let first = pixels::layer(module, &module.full_high());
        let second = pixels::layer(module, &module.full_low());
        pixels::refuses_as_ambiguous(
            registry,
            module,
            sources,
            &pixels::stack(vec![first, second]),
        )
    })?;
    evidence.record(
        "a stack holding two global layers of the effect is refused by rendering and sampling with ambiguous <title> layers and stays readable",
        ambiguous,
    );
    if !module.renders {
        return Ok(json!({
            "module": module.id,
            "effect": module.effect.id,
            "set": module.set,
            "reset": module.reset,
            "fields": module.fields.iter().map(|field| field.name.clone()).collect::<Vec<_>>(),
            "renders": false,
            "checks": evidence.checks,
            "elapsed_ms": started.elapsed().as_secs_f64() * 1000.0,
        }));
    }

    let catalog = out.join(format!("{}-conformance.sqlite", module.id));
    ensure(
        !catalog.exists(),
        format!(
            "{} already exists; the suite needs a new catalog",
            catalog.display()
        ),
    )?;
    let state = journey::journey(module, sources, fixture, &catalog, &mut evidence)?;
    let unavailable = within("an unavailable provider", || {
        journey::unavailable(module, &catalog, &state)
    })?;
    evidence.record(
        "the same catalog served with the module unavailable keeps every layer stored and readable, lists the module unavailable, and refuses sampling, analysis and a new edit by name",
        unavailable,
    );
    let reopened = within("reopen", || journey::reopen(&catalog, &state))?;
    evidence.record(
        "the catalog reopened returns the same revision, entry, layer and mask identities, rows, pixels and analysis identity",
        reopened,
    );
    Ok(json!({
        "module": module.id,
        "effect": module.effect.id,
        "stage": module.effect.stage,
        "order": module.effect.order,
        "maskable": module.effect.maskable,
        "set": module.set,
        "reset": module.reset,
        "fields": module.fields.iter().map(|field| field.name.clone()).collect::<Vec<_>>(),
        "catalog": catalog.file_name().map(|name| name.to_string_lossy().into_owned()),
        "checks": evidence.checks,
        "elapsed_ms": started.elapsed().as_secs_f64() * 1000.0,
    }))
}
