//! The reference tile service: its reads against the reference renderer's own frames and samples,
//! and its worker's queue.

use super::{
    ReadAnswer, ReadStage, ReadValues, ReferenceReads, ReferenceTiles, TileCall, TileReads,
    TileService,
};
use crate::{
    AssetId, BASIC_EFFECT, Cancel, ClientId, Component, ComponentMode, CropPayload, DETAIL_EFFECT,
    EntryId, Error, Evaluation, HistoryEntry, Layer, LinearSettings, MIXER_EFFECT, Mask,
    ModuleRegistry, PRESENCE_EFFECT, PreviewSource, Recipe, Region, RenderContext, RenderOptions,
    RendererRecord, Snapshot, SnapshotId, VIGNETTE_EFFECT, WhiteBalanceApproximation,
    colour::srgb::quantize_pixel,
    render::tests::{assert_code_within_tolerance, gradient, varied},
};
use luxforge_test_macros::slow;
use luxforge_testbase::{Gate, HANG};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, channel, sync_channel},
};

/// Every pixel of a stage: a read of it answers the whole stage, clipped.
const EVERYTHING: Region = Region {
    x0: 0,
    y0: 0,
    width: u32::MAX,
    height: u32::MAX,
};

#[test]
fn a_jpeg_band_before_layer_zero_matches_point_evaluation_in_both_input_modes() {
    let registry = Arc::new(ModuleRegistry::builtin());
    let context = RenderContext::new();
    let cancel = Cancel::never();
    let mut image = gradient(259, 5);
    for (i, pixel) in Arc::make_mut(&mut image.rgba)
        .chunks_exact_mut(4)
        .enumerate()
    {
        let code = i as u8;
        pixel.copy_from_slice(&[code, !code, code.rotate_left(3), 255]);
    }
    let source = PreviewSource::Jpeg(image);
    let evaluation = evaluation(&registry, &context, &source, &Recipe::default());
    let mut session = ReferenceReads.session(&evaluation, &cancel);
    let rect = Region {
        x0: 3,
        y0: 1,
        width: 300,
        height: 6,
    };
    let points: Vec<_> = (1..5).flat_map(|y| (3..259).map(move |x| [x, y])).collect();
    for mode in [
        super::MaskInputMode::Boundary,
        super::MaskInputMode::ColourRun,
    ] {
        let stage = ReadStage::Before { layer: 0, mode };
        let band = session.read_band(stage, rect).unwrap();
        let expected = session.gather(stage, &points, &cancel).unwrap();
        assert_eq!(band.rect.pixels(), points.len() as u64);
        for ([x, y], value) in points.iter().copied().zip(expected.linear) {
            assert_eq!(
                band.linear(x, y).unwrap().map(f32::to_bits),
                value.map(f32::to_bits)
            );
        }
    }
}

/// Long, uneven grids include exact integer boundaries and truncated short sides.
/// Test the identity shortcut against a direct read using integer cell centres.
#[test]
fn auto_tone_grid_on_an_untransformed_source_keeps_cell_centres_and_clipping() {
    let registry = Arc::new(ModuleRegistry::builtin());
    let context = RenderContext::new();
    let cancel = Cancel::never();
    for (width, height) in [(2048, 7), (11, 2053)] {
        let mut image = gradient(width, height);
        for (i, rgba) in Arc::make_mut(&mut image.rgba)
            .chunks_exact_mut(4)
            .enumerate()
        {
            if i % 7 == 0 {
                rgba[1] = 255;
            }
        }
        let source = PreviewSource::Jpeg(image.clone());
        let evaluation = evaluation(&registry, &context, &source, &Recipe::default());
        let actual =
            super::grid::read(&evaluation, 0, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
        let [nx, ny] = actual.sample.grid;
        let read = ReferenceReads
            .session(&evaluation, &cancel)
            .read(
                ReadStage::Before {
                    layer: 0,
                    mode: super::MaskInputMode::ColourRun,
                },
                EVERYTHING,
                ReadValues::Linear,
            )
            .unwrap();
        assert_eq!(actual.sample.rgb.len(), (nx * ny) as usize);
        for i in 0..nx * ny {
            let x = (2 * (i % nx) + 1) * width / (2 * nx);
            let y = (2 * (i / nx) + 1) * height / (2 * ny);
            let at = ((y * width + x) * 4) as usize;
            assert_eq!(actual.sample.rgb[i as usize], read.linear(x, y).unwrap());
            assert_eq!(
                actual.sample.source_clipped[i as usize],
                image.rgba[at..at + 3].contains(&255)
            );
        }
    }
}

#[test]
fn auto_tone_grid_reads_exact_nearest_input_pixels_after_crop_on_jpeg_and_raw() {
    let registry = Arc::new(ModuleRegistry::builtin());
    let context = RenderContext::new();
    for (_, source) in sources(64, 48).into_iter().take(2) {
        let recipe = recipe_of(
            vec![Layer::crop(CropPayload {
                angle: 0.,
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5,
            })],
            vec![],
        );
        let evaluation = evaluation(&registry, &context, &source, &recipe);
        let cancel = Cancel::never();
        let actual =
            super::grid::read(&evaluation, 0, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
        assert_eq!(actual.sample.grid, [32, 24]);
        let independent = ReferenceReads
            .session(&evaluation, &cancel)
            .read(
                ReadStage::Before {
                    layer: 0,
                    mode: super::MaskInputMode::ColourRun,
                },
                EVERYTHING,
                ReadValues::Linear,
            )
            .unwrap();
        let expected: Vec<_> = (12..36)
            .flat_map(|y| (16..48).map(move |x| (x, y)))
            .map(|(x, y)| independent.linear(x, y).unwrap())
            .collect();
        assert_eq!(actual.sample.rgb, expected);
        assert_eq!(actual.answered.record, RendererRecord::Reference);
    }
}

#[test]
fn auto_tone_grid_cache_ignores_basic_and_later_colour_but_tracks_input_and_geometry() {
    let registry = Arc::new(ModuleRegistry::developer());
    let context = RenderContext::new();
    let source = PreviewSource::Jpeg(gradient(64, 48));
    let base_recipe = recipe_of(vec![basic()], vec![]);
    let base = evaluation(&registry, &context, &source, &base_recipe);
    let cancel = Cancel::never();
    let first = super::grid::read(&base, 0, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
    let mut changed = base_recipe.clone();
    changed.layers[0].payload = json!({"exposure": -2.});
    changed
        .layers
        .push(Layer::new(MIXER_EFFECT, json!({"red-hue": 20.})));
    let next = |recipe| {
        Evaluation::new(
            registry.clone(),
            context.clone(),
            source.clone(),
            base.entry().clone(),
            recipe,
            None,
        )
    };
    let second = super::grid::read(
        &next(changed.clone()),
        0,
        BASIC_EFFECT,
        &ReferenceReads,
        &cancel,
    )
    .unwrap();
    assert!(Arc::ptr_eq(&first.sample, &second.sample));
    changed.layers.push(Layer::crop(CropPayload {
        angle: 0.,
        x: 0.25,
        y: 0.25,
        width: 0.5,
        height: 0.5,
    }));
    let cropped =
        super::grid::read(&next(changed), 0, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
    assert!(!Arc::ptr_eq(&first.sample, &cropped.sample));
    assert_eq!(cropped.sample.rgb.len(), 32 * 24);
    let input_recipe = recipe_of(
        vec![
            Layer::new(
                crate::CURVE_EFFECT,
                json!({"luminance": [[0.0, 0.1], [1.0, 1.0]]}),
            ),
            basic(),
        ],
        vec![],
    );
    let input = super::grid::read(
        &next(input_recipe.clone()),
        1,
        BASIC_EFFECT,
        &ReferenceReads,
        &cancel,
    )
    .unwrap();
    assert!(!Arc::ptr_eq(&first.sample, &input.sample));
    let mut replay = input_recipe;
    replay.layers[0].id = crate::LayerId::new();
    let replay =
        super::grid::read(&next(replay), 1, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
    assert!(
        Arc::ptr_eq(&input.sample, &replay.sample),
        "intermediate composite layer ids are not pixel identity"
    );
    context.release_grids(&base.entry().asset_id);
    let reopened = super::grid::read(&base, 0, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
    assert!(!Arc::ptr_eq(&first.sample, &reopened.sample));
}

/// An empty cache on reopen must give the same sample. Otherwise reusing a grid within
/// one session can conceal a change from the terminal JPEG boundary to a wide hand-off.
#[test]
fn auto_after_detail_reads_the_active_colour_input_even_before_basic_exists() {
    let registry = Arc::new(ModuleRegistry::builtin());
    let source = PreviewSource::Jpeg(gradient(41, 31));
    let detail = Layer::new(DETAIL_EFFECT, json!({"sharpening": 78.0}));
    let prepare = |layers| {
        evaluation(
            &registry,
            &RenderContext::new(),
            &source,
            &recipe_of(layers, vec![]),
        )
    };
    let initial = prepare(vec![detail.clone()]);
    let neutral = prepare(vec![
        detail.clone(),
        Layer::new(BASIC_EFFECT, json!({"exposure": 0.0})),
    ]);
    let applied = prepare(vec![detail, basic()]);
    let cancel = Cancel::never();
    let input = |stack: &Evaluation| {
        let stage = ReadStage::Before {
            layer: 1,
            mode: super::MaskInputMode::ColourRun,
        };
        let read = ReferenceReads
            .session(stack, &cancel)
            .read(stage, EVERYTHING, ReadValues::Linear)
            .unwrap();
        let super::ReadPixels::Linear(linear) = read.pixels else {
            panic!("expected linear values")
        };
        linear
    };
    let active = input(&applied);
    assert!(
        active != input(&initial),
        "the fixture must distinguish both boundary widths"
    );
    for stack in [&initial, &neutral, &applied] {
        let grid = super::grid::read(stack, 1, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
        assert_eq!(grid.sample.rgb, active);
    }
}

/// Auto's first press on a photograph with no Basic layer reads the stage a Basic layer inserted
/// there would receive, so the grid is the one every later press, on the Basic layer it committed,
/// finds again: same values, same retained grid. The position Basic would take holds nothing (a
/// photograph as opened) or a layer of another stage (a crop).
#[test]
fn a_grid_before_an_absent_layer_is_the_one_its_layer_receives_once_inserted() {
    let registry = Arc::new(ModuleRegistry::developer());
    let context = RenderContext::new();
    let source = PreviewSource::Jpeg(gradient(64, 48));
    let crop = Layer::crop(CropPayload {
        angle: 0.,
        x: 0.25,
        y: 0.25,
        width: 0.5,
        height: 0.5,
    });
    let cancel = Cancel::never();
    for layers in [vec![], vec![crop]] {
        let without = evaluation(&registry, &context, &source, &recipe_of(layers, vec![]));
        let index = registry.insertion_index_for(&without.recipe().layers, BASIC_EFFECT);
        let first =
            super::grid::read(&without, index, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
        let mut inserted = without.recipe().clone();
        inserted.layers.insert(index, basic());
        let with = Evaluation::new(
            registry.clone(),
            context.clone(),
            source.clone(),
            without.entry().clone(),
            inserted,
            None,
        );
        let again =
            super::grid::read(&with, index, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
        assert_eq!(first.sample.rgb, again.sample.rgb);
        assert!(
            Arc::ptr_eq(&first.sample, &again.sample),
            "the grid before an absent Basic layer is read again once it is inserted"
        );
    }
}

/// A sensor stand-in saturated on a fixed lattice of upright content pixels.
struct Lattice;

impl super::SensorClip for Lattice {
    fn clipped_at(&self, x: u32, y: u32) -> bool {
        (x + 2 * y).is_multiple_of(7)
    }
}

/// Each grid point's clipped flag is the source's under the content pixel it maps to through the
/// crop: a JPEG's code 255 in any channel, a RAW's sensor when the read holds it, and nothing on a
/// RAW without one. How clipping was detected is part of the grid's identity.
#[test]
fn a_grids_clipped_flags_read_the_source_under_each_point_through_the_crop() {
    let registry = Arc::new(ModuleRegistry::builtin());
    let context = RenderContext::new();
    let recipe = recipe_of(
        vec![Layer::crop(CropPayload {
            angle: 0.,
            x: 0.25,
            y: 0.25,
            width: 0.5,
            height: 0.5,
        })],
        vec![],
    );
    // The crop shows content x 16..48 and y 12..36, one grid point per pixel.
    let points: Vec<(u32, u32)> = (12..36)
        .flat_map(|y| (16..48).map(move |x| (x, y)))
        .collect();
    let cancel = Cancel::never();
    let mut jpeg = gradient(64, 48);
    let mut rgba = jpeg.rgba.to_vec();
    for &(x, y) in points.iter().step_by(5) {
        rgba[((y * 64 + x) * 4 + 1) as usize] = 255;
    }
    jpeg.rgba = rgba.clone().into();
    let read = super::grid::read(
        &evaluation(&registry, &context, &PreviewSource::Jpeg(jpeg), &recipe),
        0,
        BASIC_EFFECT,
        &ReferenceReads,
        &cancel,
    )
    .unwrap();
    let expected: Vec<bool> = points
        .iter()
        .map(|&(x, y)| rgba[((y * 64 + x) * 4) as usize..][..3].contains(&255))
        .collect();
    assert!(expected.iter().filter(|&&flag| flag).count() >= points.len() / 5);
    assert_eq!(read.sample.source_clipped, expected);
    assert_eq!(read.clipping, super::ClipDetection::JpegCode255);

    let raw = PreviewSource::Raw {
        image: varied(64, 48),
        settings: LinearSettings::default(),
    };
    let without = evaluation(&registry, &context, &raw, &recipe);
    let with = without.clone().with_sensor(Some(Arc::new(Lattice)));
    let sensed = super::grid::read(&with, 0, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
    assert_eq!(
        sensed.sample.source_clipped,
        points
            .iter()
            .map(|&(x, y)| (x + 2 * y).is_multiple_of(7))
            .collect::<Vec<_>>()
    );
    assert_eq!(sensed.clipping, super::ClipDetection::RawSensorWhite);
    let unsensed = super::grid::read(&without, 0, BASIC_EFFECT, &ReferenceReads, &cancel).unwrap();
    assert!(!Arc::ptr_eq(&sensed.sample, &unsensed.sample));
    assert!(unsensed.sample.source_clipped.iter().all(|&flag| !flag));
    assert_eq!(unsensed.clipping, super::ClipDetection::Unavailable);
    assert_eq!(sensed.sample.rgb, unsensed.sample.rgb);
}

/// `recipe` over `source`, bound for evaluation as the catalog owner binds a saved entry's stack.
pub(super) fn evaluation(
    registry: &Arc<ModuleRegistry>,
    context: &RenderContext,
    source: &PreviewSource,
    recipe: &Recipe,
) -> Evaluation {
    let asset_id = AssetId::new();
    let entry = HistoryEntry {
        id: EntryId::new(),
        asset_id: asset_id.clone(),
        sequence: 1,
        action_id: "test".into(),
        label: "Test".into(),
        parameters: json!({}),
        actor: "test".into(),
        timestamp_ms: 0,
        request_id: None,
        base_revision: 0,
        result_revision: 1,
        snapshot: Snapshot::original(asset_id),
        undo_parent: None,
        restore_target: None,
    };
    Evaluation::new(
        registry.clone(),
        context.clone(),
        source.clone(),
        entry,
        recipe.clone(),
        None,
    )
}

/// A JPEG and a developed RAW, exact and approximately white-balanced, `width` × `height`.
fn sources(width: u32, height: u32) -> Vec<(&'static str, PreviewSource)> {
    let balance = WhiteBalanceApproximation::from_matrix([
        [1.21, -0.11, -0.02],
        [-0.06, 1.08, -0.02],
        [0.01, -0.13, 1.12],
    ])
    .unwrap();
    vec![
        ("JPEG", PreviewSource::Jpeg(gradient(width, height))),
        (
            "RAW",
            PreviewSource::Raw {
                image: varied(width, height),
                settings: LinearSettings::default(),
            },
        ),
        (
            "RAW, white-balanced",
            PreviewSource::Raw {
                image: varied(width, height),
                settings: LinearSettings {
                    white_balance: Some(balance),
                },
            },
        ),
    ]
}

fn basic() -> Layer {
    Layer::new(
        BASIC_EFFECT,
        json!({"exposure": 0.4, "contrast": 20.0, "vibrance": 15.0}),
    )
}

fn presence() -> Layer {
    // Dehaze reads a global estimate of its whole input stage.
    Layer::new(
        PRESENCE_EFFECT,
        json!({"clarity": 40.0, "texture": 25.0, "dehaze": 20.0}),
    )
}

fn recipe_of(layers: Vec<Layer>, masks: Vec<Mask>) -> Recipe {
    Recipe {
        format: crate::RECIPE_FORMAT,
        layers,
        masks,
        ..Recipe::default()
    }
}

/// Stacks through two spatial segments with geometry and colour around them, through a colour run
/// right after a spatial layer and a masked colour layer after that, and through no spatial
/// segment at all.
fn stacks() -> Vec<(&'static str, Recipe)> {
    let mut mask = Mask::new("Mask 1");
    mask.components.push(Component::new(
        "Linear 1",
        ComponentMode::Add,
        "linear",
        json!({"x0": 0.2, "y0": 0.1, "x1": 0.8, "y1": 0.9}),
    ));
    let masked = Layer {
        mask: Some(mask.id.clone()),
        ..Layer::new(BASIC_EFFECT, json!({"exposure": -0.6, "saturation": 30.0}))
    };
    let crop = Layer::crop(CropPayload {
        angle: 4.0,
        x: 0.15,
        y: 0.1,
        width: 0.7,
        height: 0.75,
    });
    vec![
        (
            "Detail, Basic, Presence, a straightened crop, a vignette and grain",
            recipe_of(
                vec![
                    Layer::new(
                        DETAIL_EFFECT,
                        json!({"sharpening": 40.0, "luminance": 25.0}),
                    ),
                    basic(),
                    presence(),
                    crop.clone(),
                    Layer::new(VIGNETTE_EFFECT, json!({"amount": -40.0, "midpoint": 30.0})),
                    Layer::new(
                        crate::GRAIN_EFFECT,
                        json!({"amount": 70.0, "size": 20.0, "roughness": 60.0}),
                    ),
                ],
                Vec::new(),
            ),
        ),
        (
            "Presence, Basic and a masked Basic",
            recipe_of(vec![presence(), basic(), masked], vec![mask]),
        ),
        (
            "Basic, the colour mixer and a straightened crop",
            recipe_of(
                vec![
                    basic(),
                    Layer::new(
                        MIXER_EFFECT,
                        json!({"red-hue": 20.0, "aqua-saturation": -35.0, "blue-luminance": 15.0}),
                    ),
                    crop,
                ],
                Vec::new(),
            ),
        ),
    ]
}

/// The stage before `layer` as the call's owner would ask for it: read as that layer receives it.
fn before(registry: &ModuleRegistry, recipe: &Recipe, layer: usize) -> ReadStage {
    ReadStage::Before {
        layer,
        mode: crate::render::MaskInputMode::for_layer(registry, recipe, layer).into(),
    }
}

fn codes(answer: &ReadAnswer) -> Vec<[u8; 4]> {
    let rect = answer.rect;
    (rect.y0..rect.y1())
        .flat_map(|y| (rect.x0..rect.x1()).map(move |x| (x, y)))
        .map(|(x, y)| answer.code(x, y).expect("a code inside the rectangle"))
        .collect()
}

/// Every pixel of every prefix of every stack, on a JPEG and on RAW planes, read through the
/// reference service as codes and as linear values: the codes are the frame the reference renders
/// of that prefix, byte for byte, and the very values the point path reads there today (codes, and
/// linear values rounded to `f32`); the codes are the quantizer's codes of the linear values, a
/// code apart only at a code's threshold; and the output stage's codes are the stack's own frame.
/// The stacks hold a Presence and a Detail layer, so spatial segments are materialized as frames.
#[test]
#[slow]
fn reference_reads_of_every_prefix_equal_the_prefix_frame() {
    let registry = Arc::new(ModuleRegistry::developer());
    for (domain, source) in sources(157, 101) {
        for (stack, recipe) in stacks() {
            let context = RenderContext::new();
            let evaluation = evaluation(&registry, &context, &source, &recipe);
            let cancel = Cancel::never();
            let mut session = ReferenceReads.session(&evaluation, &cancel);
            let (width, height) = source.dimensions();
            let full = registry
                .compile_layers(
                    width,
                    height,
                    &recipe.layers,
                    &recipe.masks,
                    &recipe.strokes,
                    &recipe.artifacts,
                )
                .unwrap();
            for layer in 0..=recipe.layers.len() {
                let what = format!("{domain}, {stack}, before layer {layer}");
                let stage = before(&registry, &recipe, layer);
                let read = session.read(stage, EVERYTHING, ReadValues::Codes).unwrap();
                let linear = session.read(stage, EVERYTHING, ReadValues::Linear).unwrap();
                assert_eq!(read.answered.record, RendererRecord::Reference, "{what}");
                assert_eq!(read.answered.reason, None, "{what}");
                assert_eq!(
                    read.rect,
                    Region::whole(read.stage),
                    "{what}: the whole stage"
                );
                assert_eq!(
                    (linear.stage, linear.rect),
                    (read.stage, read.rect),
                    "{what}"
                );

                // The frame the reference renders of the prefix, on a context of its own.
                let prefix = Recipe {
                    layers: recipe.layers[..layer].to_vec(),
                    ..recipe.clone()
                };
                let frame = crate::render(
                    &registry,
                    source.input(),
                    &prefix,
                    RenderOptions::default(),
                    &RenderContext::new(),
                )
                .unwrap()
                .frame(SnapshotId::new())
                .unwrap();
                assert_eq!(
                    (read.stage.width, read.stage.height),
                    (frame.width, frame.height),
                    "{what}: the prefix's stage"
                );

                // The host's own read of the prefix, as a plan reads it off the owner.
                let compiled = registry
                    .compile_layers(
                        width,
                        height,
                        &recipe.layers[..layer],
                        &recipe.masks,
                        &recipe.strokes,
                        &recipe.artifacts,
                    )
                    .unwrap();
                let wide = full.prefix_spatial_input_wide(&compiled);
                let point_context = RenderContext::new();
                let point = crate::render::prefix_pixels(
                    source.input(),
                    compiled,
                    &point_context,
                    &Cancel::never(),
                    wide,
                    crate::render::MaskInputMode::for_layer(&registry, &recipe, layer),
                )
                .unwrap();

                for y in 0..read.stage.height {
                    for x in 0..read.stage.width {
                        let at = format!("{what}, ({x}, {y})");
                        let code = read.code(x, y).unwrap();
                        let value = linear.linear(x, y).unwrap();
                        assert_eq!(Some(code), frame.pixel(x, y), "{at}: the prefix frame");
                        assert_eq!(
                            Some(code),
                            point.rgba(x, y).unwrap(),
                            "{at}: the point path"
                        );
                        assert_eq!(
                            Some(value),
                            point
                                .linear(x, y)
                                .unwrap()
                                .map(|value| value.map(|channel| channel as f32)),
                            "{at}: the point path's linear value"
                        );
                        let quantized = quantize_pixel(value);
                        for channel in 0..3 {
                            assert_code_within_tolerance(
                                code[channel],
                                quantized[channel],
                                f64::from(value[channel]),
                                &at,
                            );
                        }
                    }
                }
            }

            // The output stage is the stack's own frame, and its linear values quantize to it.
            let what = format!("{domain}, {stack}, the output");
            let read = session
                .read(ReadStage::Output, EVERYTHING, ReadValues::Codes)
                .unwrap();
            let linear = session
                .read(ReadStage::Output, EVERYTHING, ReadValues::Linear)
                .unwrap();
            let frame = crate::render(
                &registry,
                source.input(),
                &recipe,
                RenderOptions::default(),
                &RenderContext::new(),
            )
            .unwrap()
            .frame(SnapshotId::new())
            .unwrap();
            assert_eq!(
                (read.stage.width, read.stage.height),
                (frame.width, frame.height),
                "{what}"
            );
            assert!(
                codes(&read).concat() == frame.rgba.as_slice(),
                "{what}: the stack's frame"
            );
            for y in 0..read.stage.height {
                for x in 0..read.stage.width {
                    let (code, value) = (read.code(x, y).unwrap(), linear.linear(x, y).unwrap());
                    let quantized = quantize_pixel(value);
                    for channel in 0..3 {
                        assert_code_within_tolerance(
                            code[channel],
                            quantized[channel],
                            f64::from(value[channel]),
                            &format!("{what}, ({x}, {y})"),
                        );
                    }
                }
            }
        }
    }
}

/// A neutral pick's 25 points, read one at a time before Basic through one call on the reference
/// service, evaluate the stack before Basic once: its Presence frame is materialized once for the
/// whole call, on the service's own thread, never the caller's. Through a stack with no spatial
/// layer the points materialize nothing. The points are the patch one rectangle read answers.
#[test]
fn a_call_evaluates_one_prefix_for_its_25_points() {
    let registry = Arc::new(ModuleRegistry::developer());
    let source = PreviewSource::Jpeg(gradient(61, 43));
    let pointwise = recipe_of(
        vec![basic(), Layer::new(MIXER_EFFECT, json!({"red-hue": 20.0}))],
        Vec::new(),
    );
    for (recipe, frames) in [
        (recipe_of(vec![presence(), basic()], Vec::new()), 1),
        (pointwise, 0),
    ] {
        let context = RenderContext::new();
        let evaluation = evaluation(&registry, &context, &source, &recipe);
        let stage = before(&registry, &recipe, 1);
        let (cx, cy) = (30, 20);
        let service = ReferenceTiles::new();
        let (sender, answer) = sync_channel(1);
        let held = evaluation.clone();
        service.submit(TileCall::caller(
            ClientId::testing(1),
            Cancel::new(),
            move |reads, cancel| {
                let mut session = reads.session(&held, cancel);
                let mut points = Vec::new();
                for y in cy - 2..=cy + 2 {
                    for x in cx - 2..=cx + 2 {
                        let read = session.read(
                            stage,
                            Region {
                                x0: x,
                                y0: y,
                                width: 1,
                                height: 1,
                            },
                            ReadValues::Codes,
                        )?;
                        points.push(read.code(x, y).expect("the point read"));
                    }
                }
                Ok(json!({
                    "points": points,
                    "thread": std::thread::current().name(),
                }))
            },
            move |result| {
                let _ = sender.send(result);
            },
        ));
        let answered = answer.recv_timeout(HANG).unwrap().unwrap();
        assert_eq!(
            answered["thread"], "luxforge-tiles",
            "the service's thread reads the pixels"
        );
        assert_eq!(
            context.spatial_frames(),
            frames,
            "one evaluation of the prefix for all 25 points"
        );
        let patch = ReferenceReads
            .session(&evaluation, &Cancel::never())
            .read(
                stage,
                Region {
                    x0: cx - 2,
                    y0: cy - 2,
                    width: 5,
                    height: 5,
                },
                ReadValues::Codes,
            )
            .unwrap();
        let points: Vec<[u8; 4]> = serde_json::from_value(answered["points"].clone()).unwrap();
        assert_eq!(points, codes(&patch));
        service.stop();
    }
}

/// A rectangle read in frame mode is the samples it covers, byte for byte, through spatial
/// segments and a resample on both pixel domains: inside the stage, over the whole stage and at its
/// edge, both through the render's own read and through the reference service, which answers the
/// part of a rectangle the stage holds. A rectangle past the stage is not a render's to read. Over
/// the whole stage the samples are the point evaluator's, the evaluation a sample makes, made once
/// for every pixel rather than once per pixel.
#[test]
#[slow]
fn a_rect_read_equals_the_samples_it_covers() {
    let registry = Arc::new(ModuleRegistry::developer());
    for (domain, source) in sources(61, 43) {
        for (stack, recipe) in stacks() {
            let what = format!("{domain}, {stack}");
            let context = RenderContext::new();
            let render = crate::render(
                &registry,
                source.input(),
                &recipe,
                RenderOptions::default(),
                &context,
            )
            .unwrap();
            let sample = |x: u32, y: u32| render.sample(x, y).unwrap();
            let first = sample(0, 0);
            let (width, height) = (first.width, first.height);
            let (_, _, every) = crate::render::testing::point_evaluated(
                &context,
                &registry,
                source.input(),
                &recipe,
                crate::render::SpatialMode::Frames,
            )
            .unwrap();
            let every: Vec<[u8; 4]> = every
                .chunks_exact(4)
                .map(|pixel| pixel.try_into().unwrap())
                .collect();
            assert_eq!(Some(every[0]), first.rgba, "{what}: the first pixel");
            let evaluation = evaluation(&registry, &context, &source, &recipe);
            let cancel = Cancel::never();
            let mut session = ReferenceReads.session(&evaluation, &cancel);
            for rect in [
                Region {
                    x0: 3,
                    y0: 5,
                    width: 17,
                    height: 13,
                },
                Region::whole(crate::Stage { width, height }),
                Region {
                    x0: width - 1,
                    y0: height - 1,
                    width: 1,
                    height: 1,
                },
            ] {
                let samples: Vec<[u8; 4]> = if rect == Region::whole(crate::Stage { width, height })
                {
                    every.clone()
                } else {
                    (rect.y0..rect.y1())
                        .flat_map(|y| (rect.x0..rect.x1()).map(move |x| (x, y)))
                        .map(|(x, y)| sample(x, y).rgba.unwrap())
                        .collect()
                };
                assert_eq!(render.read_rect(rect).unwrap(), samples, "{what}, {rect:?}");
                let read = session
                    .read(ReadStage::Output, rect, ReadValues::Codes)
                    .unwrap();
                assert_eq!(read.rect, rect, "{what}, {rect:?}");
                assert_eq!(
                    codes(&read),
                    samples,
                    "{what}, {rect:?}: the service's read"
                );
            }
            // Past the stage's edge, the service answers the part the stage holds, and a render
            // refuses it.
            let edge = Region {
                x0: width - 2,
                y0: height - 3,
                width: 5,
                height: 5,
            };
            let read = session
                .read(ReadStage::Output, edge, ReadValues::Codes)
                .unwrap();
            assert_eq!(
                read.rect,
                Region {
                    x0: width - 2,
                    y0: height - 3,
                    width: 2,
                    height: 3,
                },
                "{what}"
            );
            for (x, y) in [(width - 2, height - 3), (width - 1, height - 1)] {
                assert_eq!(read.code(x, y), sample(x, y).rgba, "{what}, ({x}, {y})");
            }
            assert_eq!(
                read.code(width, height - 1),
                None,
                "{what}: outside the stage"
            );
            let outside = session
                .read(
                    ReadStage::Output,
                    Region {
                        x0: width + 3,
                        y0: 0,
                        width: 2,
                        height: 2,
                    },
                    ReadValues::Codes,
                )
                .unwrap();
            assert!(outside.rect.is_empty(), "{what}: nothing of the stage");
            assert_eq!(
                render.read_rect(edge).unwrap_err().kind.code(),
                "validation",
                "{what}"
            );
        }
    }
}

/// What a test call's caller receives: its request's identity, the sequence it was planned at and
/// its result.
type Answer = (String, u64, Result<Value, Error>);

/// A call from `client` answering `value`, whose caller receives `id`, a planned sequence of ten
/// times its client, and the result.
fn call(client: u64, id: &str, value: Value) -> (TileCall, Receiver<Answer>) {
    let (sender, answer) = sync_channel(1);
    let id = id.to_owned();
    (
        TileCall::caller(
            ClientId::testing(client),
            Cancel::new(),
            move |_, _| Ok(value),
            move |result| {
                let _ = sender.send((id, client * 10, result));
            },
        ),
        answer,
    )
}

/// A service whose worker is held at a shut gate before it answers each call.
fn held(capacity: usize) -> (ReferenceTiles, Arc<Gate>) {
    let service = ReferenceTiles::with_capacity(capacity);
    let gate = Arc::new(Gate::new());
    gate.shut();
    let held = gate.clone();
    service.hold(Some(Arc::new(move || held.pass())));
    (service, gate)
}

#[test]
fn calls_are_answered_in_order_with_their_identity_and_planned_sequence() {
    let service = ReferenceTiles::new();
    assert!(!service.started(), "no thread before the first call");
    let (sender, answers) = channel();
    for client in 1..=3_u64 {
        let sender = sender.clone();
        let id = format!("s{client}");
        service.submit(TileCall::caller(
            ClientId::testing(client),
            Cancel::new(),
            move |_, _| Ok(json!(client)),
            move |result| {
                let _ = sender.send((id, client * 10, result));
            },
        ));
    }
    assert!(service.started());
    for client in 1..=3_u64 {
        let (id, sequence, result) = answers.recv_timeout(HANG).unwrap();
        assert_eq!(id, format!("s{client}"), "answered in the order queued");
        assert_eq!(sequence, client * 10);
        assert_eq!(result.unwrap(), json!(client));
    }
    service.stop();
}

#[test]
fn a_full_queue_refuses_with_resource_limit_and_a_disconnect_drops_only_that_clients_calls() {
    let (service, gate) = held(2);
    // The first call is taken and held; two more fill the queue behind it.
    let (first, first_answer) = call(1, "running", json!(1));
    service.submit(first);
    gate.wait_reached(1, "the worker, with the first call");
    let (second, second_answer) = call(2, "queued-2", json!(2));
    let (third, third_answer) = call(3, "queued-3", json!(3));
    service.submit(second);
    service.submit(third);
    assert_eq!(service.waiting(), 2);
    let (fourth, fourth_answer) = call(4, "refused", json!(4));
    service.submit(fourth);
    let (id, sequence, refused) = fourth_answer.recv_timeout(HANG).unwrap();
    assert_eq!(refused.unwrap_err().kind.code(), "resource-limit");
    assert_eq!(
        (id.as_str(), sequence),
        ("refused", 40),
        "a refusal answers the call's own reply"
    );

    // Client 2 goes; its waiting call closes unanswered and client 3's stays.
    service.disconnect(ClientId::testing(2));
    assert_eq!(service.waiting(), 1);
    assert!(
        second_answer.recv_timeout(HANG).is_err(),
        "a disconnected client's call is dropped, not answered"
    );
    gate.open();
    assert_eq!(
        first_answer.recv_timeout(HANG).unwrap().2.unwrap(),
        json!(1)
    );
    assert_eq!(
        third_answer.recv_timeout(HANG).unwrap().2.unwrap(),
        json!(3)
    );
    service.stop();
}

#[test]
fn a_panicking_call_answers_internal_and_the_worker_answers_the_next() {
    let service = ReferenceTiles::new();
    let (sender, panicked) = sync_channel(1);
    service.submit(TileCall::caller(
        ClientId::testing(1),
        Cancel::new(),
        |_, _| -> Result<Value, Error> { panic!("a call panicked") },
        move |result| {
            let _ = sender.send(result);
        },
    ));
    assert_eq!(
        panicked
            .recv_timeout(HANG)
            .unwrap()
            .unwrap_err()
            .kind
            .code(),
        "internal"
    );
    let (next, answer) = call(1, "next", json!("fine"));
    service.submit(next);
    assert_eq!(answer.recv_timeout(HANG).unwrap().2.unwrap(), json!("fine"));
    service.stop();
}

#[test]
fn disconnect_cancels_the_active_call_before_its_next_pixel_read() {
    let (service, gate) = held(2);
    let executed = Arc::new(AtomicBool::new(false));
    let ran = executed.clone();
    let (sender, answer) = sync_channel(1);
    service.submit(TileCall::caller(
        ClientId::testing(1),
        Cancel::new(),
        move |_, _| {
            ran.store(true, Ordering::Relaxed);
            Ok(json!(1))
        },
        move |result| {
            let _ = sender.send(result);
        },
    ));
    gate.wait_reached(1, "the worker, with the call");
    service.disconnect(ClientId::testing(1));
    gate.open();
    assert_eq!(
        answer.recv_timeout(HANG).unwrap().unwrap_err().kind.code(),
        "cancelled"
    );
    assert!(!executed.load(Ordering::Relaxed));
    service.stop();
}

/// A region read is the block means of the stage it names, exactly: on JPEG and RAW sources,
/// through stacks with spatial layers, at reductions whose blocks are cut by the stage's edge and
/// across band boundaries, each mean summed row by row, left to right, in `f64`, over one whole
/// read of the same stage.
#[test]
fn a_region_read_is_the_exact_block_means_of_its_stage() {
    use super::region::{RegionRequest, RegionStage, read};
    let registry = Arc::new(ModuleRegistry::developer());
    let context = RenderContext::default();
    let cancel = Cancel::never();
    for (kind, source) in sources(61, 47) {
        for (name, recipe) in stacks() {
            let evaluation = evaluation(&registry, &context, &source, &recipe);
            for layer in [0, recipe.layers.len().min(2)] {
                for (reduction, rect) in [
                    (
                        1,
                        Region {
                            x0: 3,
                            y0: 5,
                            width: 20,
                            height: 11,
                        },
                    ),
                    (
                        4,
                        Region {
                            x0: 9,
                            y0: 2,
                            width: 60,
                            height: 60,
                        },
                    ),
                    (16, EVERYTHING),
                ] {
                    let request = RegionRequest {
                        stage: RegionStage::Before(layer),
                        rect,
                        reduction,
                        mode: None,
                        measure: None,
                    };
                    let what = format!("{kind} {name} before {layer} at {reduction}");
                    let region = read(&evaluation, &request, &ReferenceReads, &cancel)
                        .unwrap_or_else(|error| panic!("{what}: {error}"));
                    assert_eq!(region.rect.x0 % reduction, 0, "{what}");
                    let whole = ReferenceReads
                        .session(&evaluation, &cancel)
                        .read(
                            before(&registry, &recipe, layer),
                            region.rect,
                            ReadValues::Linear,
                        )
                        .unwrap();
                    for by in 0..region.size[1] {
                        for bx in 0..region.size[0] {
                            let mut sum = [0.0_f64; 3];
                            let mut count = 0.0;
                            let (x0, y0) = (
                                region.rect.x0 + bx * reduction,
                                region.rect.y0 + by * reduction,
                            );
                            for y in y0..(y0 + reduction).min(region.rect.y1()) {
                                for x in x0..(x0 + reduction).min(region.rect.x1()) {
                                    let value = whole.linear(x, y).unwrap();
                                    for channel in 0..3 {
                                        sum[channel] += f64::from(value[channel]);
                                    }
                                    count += 1.0;
                                }
                            }
                            assert_eq!(
                                region.at(bx, by),
                                Some(sum.map(|channel| channel / count)),
                                "{what} block ({bx}, {by})"
                            );
                        }
                    }
                }
            }
        }
    }
}
