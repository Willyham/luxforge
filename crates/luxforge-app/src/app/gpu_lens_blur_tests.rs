//! Lens blur on the GPU (`docs/design/lens-blur.md`), held to its CPU unit on this host's device
//! over a synthetic photograph and depth, by the spatial limits. A test with no adapter prints
//! that it was skipped and asserts nothing.
use super::{
    gpu_detail_tests::{measure_unit, photograph},
    gpu_qualification::figures,
};
use luxforge_core::{LENS_BLUR_EFFECT, Layer, ModuleRegistry, PreparedArtifact, Recipe};
use luxforge_test_macros::slow;
use serde_json::json;
use std::sync::Arc;

/// Ground that comes nearer down the frame, with a near post and a far opening.
fn depth() -> Arc<PreparedArtifact> {
    let (width, height) = (77_u32, 51_u32);
    let bytes: Vec<u8> = (0..width * height)
        .flat_map(|i| {
            let (x, y) = (i % width, i / width);
            let cell = match (x, y) {
                (30..=38, 10..) => 60_000,
                (55..=70, 5..=25) => 2_000,
                _ => 12_000 + y * 800,
            };
            (cell as u16).to_le_bytes()
        })
        .collect();
    Arc::new(PreparedArtifact::of_bytes(
        "depth-map",
        Some(width),
        Some(height),
        bytes.into(),
    ))
}

fn recipe(amount: f64, focus: f64, range: f64) -> Recipe {
    let depth = depth();
    let mut layer = Layer::new(
        LENS_BLUR_EFFECT,
        json!({"depth": depth.id.as_str(), "amount": amount, "focus": focus, "range": range}),
    );
    layer.artifacts = vec![depth.id.clone()];
    Recipe {
        layers: vec![layer],
        artifacts: [depth].into_iter().collect(),
        ..Recipe::default()
    }
}

/// Small blurs of one level and large ones of two, focused near and far. A proxy's blur is the same
/// one at its own size.
#[test]
#[slow]
fn gpu_lens_blur_meets_the_spatial_limits() {
    let test = "gpu_lens_blur_meets_the_spatial_limits";
    let Some(qualifier) = super::gpu_qualification::headless(test) else {
        return;
    };
    let registry = ModuleRegistry::builtin();
    let mut missed = Vec::new();
    for (width, height) in [(480, 320), (1536, 1024)] {
        let pixels = photograph(width, height, u64::from(width));
        for (amount, focus, range) in [(100.0, 92.0, 10.0), (60.0, 20.0, 0.0), (15.0, 50.0, 10.0)] {
            let measured = measure_unit(
                &qualifier,
                &registry,
                &recipe(amount, focus, range),
                (width, height),
                (width, height),
                &pixels,
            );
            let name = format!("{amount}/{focus}/{range} at {width}x{height}");
            eprintln!("{name}: {}", figures(&measured.program));
            if !measured.passed {
                missed.push(name);
            }
        }
    }
    assert!(missed.is_empty(), "missing the spatial limits: {missed:?}");
}
