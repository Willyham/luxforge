use super::*;
use crate::{
    LayerId, ModuleRegistry, RawPayload, Stage, artifacts::ArtifactTable, modules::Processing,
};

fn frame(tag: char) -> ArtifactId {
    ArtifactId::for_hash(&tag.to_string().repeat(64)).unwrap()
}

fn layer(payload: Value, artifacts: Vec<ArtifactId>) -> Layer {
    Layer {
        id: LayerId::new(),
        effect_id: DENOISE_EFFECT.into(),
        effect_format: EFFECT_FORMAT,
        payload,
        mask: None,
        artifacts,
    }
}

fn recipe(layers: Vec<Layer>) -> Recipe {
    Recipe {
        layers,
        ..Recipe::default()
    }
}

fn held(quality: usize, amount: u8, frames: [Option<ArtifactId>; 2]) -> Stored {
    Stored {
        frames,
        quality,
        amount,
    }
}

#[test]
fn a_payload_is_read_back_and_anything_else_is_refused() {
    let read = |payload: &Value| Stored::read(DENOISE_EFFECT, EFFECT_FORMAT, payload);
    let both = held(1, 60, [Some(frame('a')), Some(frame('b'))]);
    assert_eq!(read(&both.payload()).unwrap(), Some(both.clone()));
    assert_eq!(read(&json!({})).unwrap(), None);
    let a = frame('a');
    for wrong in [
        json!({"quality": "best", "amount": 60, "fast": a}),
        json!({"quality": "fast", "amount": 101, "fast": a}),
        json!({"quality": "fast", "amount": 60}),
        json!({"quality": "fast", "amount": 60, "fast": a, "best": a}),
        json!({"quality": "fast", "amount": 60, "fast": a, "more": 1}),
        json!({"quality": "slow", "amount": 60, "fast": a}),
        json!([]),
    ] {
        assert!(read(&wrong).is_err(), "{wrong}");
    }
    assert!(Stored::read(DENOISE_EFFECT, 9, &json!({})).is_err());
}

#[test]
fn the_development_reads_the_chosen_frame_unless_its_amount_is_nothing() {
    let of = |stored: Stored| cleaned_of(&recipe(vec![layer(stored.payload(), vec![])])).unwrap();
    let frames = || [Some(frame('a')), Some(frame('b'))];
    let cleaned = |tag, amount| {
        Some(Cleaned {
            frame: frame(tag),
            amount,
        })
    };
    assert_eq!(of(held(0, 80, frames())), cleaned('a', 80));
    assert_eq!(of(held(1, 5, frames())), cleaned('b', 5));
    assert_eq!(of(held(1, 0, frames())), None);
    assert_eq!(cleaned_of(&recipe(vec![])).unwrap(), None);
    assert_eq!(
        cleaned_of(&recipe(vec![layer(json!({}), vec![])])).unwrap(),
        None
    );
    let two = recipe(vec![layer(json!({}), vec![]), layer(json!({}), vec![])]);
    assert!(cleaned_of(&two).is_err());
}

/// The layer joins the stack directly after the RAW development, whatever the photo holds, and a
/// stack with it compiles without its frame's bytes, which the development alone reads.
#[test]
fn the_layer_follows_the_raw_development_and_binds_nothing() {
    let registry = ModuleRegistry::builtin();
    let raw = RawPayload::for_as_shot([2.0, 1.0, 1.5], [[1.0; 3]; 4])
        .unwrap()
        .layer(LayerId::new());
    let basic = Layer {
        effect_id: crate::BASIC_EFFECT.into(),
        effect_format: registry.effect(crate::BASIC_EFFECT).unwrap().1.format,
        ..layer(json!({}), vec![])
    };
    let stack = vec![raw.clone(), basic.clone()];
    assert_eq!(registry.insertion_index_for(&stack, DENOISE_EFFECT), 1);
    let denoise = layer(
        held(0, 80, [Some(frame('a')), None]).payload(),
        vec![frame('a')],
    );
    let compile = |layers: &[Layer]| {
        registry
            .compile_layers(
                40,
                30,
                layers,
                &[],
                &crate::path::StrokeTable::default(),
                &ArtifactTable::default(),
            )
            .map(drop)
    };
    compile(&[raw.clone(), denoise.clone()]).unwrap();
    let misplaced = compile(&[raw, basic, denoise]).err().unwrap();
    assert!(misplaced.detail.contains("lead the stack"), "{misplaced}");
}

#[test]
fn the_layer_is_the_identity_of_its_stage() {
    let module = DenoiseModule::new();
    let stage = Stage {
        width: 9,
        height: 5,
    };
    let processing = module
        .compile(
            DENOISE_EFFECT,
            EFFECT_FORMAT,
            &json!({}),
            CompileStage::exact(stage),
        )
        .unwrap();
    assert!(matches!(
        processing,
        Processing::ExactGeometry(step) if (step.output_width, step.output_height) == (9, 5)
    ));
}
