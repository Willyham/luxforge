//! The picture at rest in tiles (`docs/design/gpu-preview.md`, "The picture at rest"): a stage drawn
//! on the GPU tile by tile — each tile the whole stack's plan over its rectangle of the output
//! stage, from its own window of the source anchored to the plan, through its part of a lens warp's
//! grid of the whole stage — is the same stage drawn as one region, bit for bit, every scratch
//! plane of every link starting from NaN, for every family whose texels depend on more than their
//! own pixel: Presence's running sums over its reductions and Dehaze's light from the whole stage,
//! Detail's neighbourhoods, a lens warp's grid and a perspective warp's homography. So tiles carry
//! no seam, and a pixel read back from one tile is the pixel any other window of the stage draws.
//!
//! A GPU test with no adapter prints that it was skipped and asserts nothing.
use super::{
    gpu_plan::{WarpGrid, surface_plan_over},
    gpu_qualification::{headless, lit},
    gpu_window_tests::{HEIGHT, WIDTH, cut, source, whole},
};
use luxforge_core::{
    AssetId, BASIC_EFFECT, BoundaryFormat, Cancel, Component, ComponentMode, DETAIL_EFFECT,
    EntryId, Evaluation, GpuAnswer, GpuPlanRequest, GpuStaging, GpuSweeps, GpuView, HistoryEntry,
    Layer, LinearImage, LinearSettings, Mask, ModuleRegistry, PERSPECTIVE_EFFECT, PRESENCE_EFFECT,
    PreviewSource, Recipe, Region, RenderContext, RenderOptions, Snapshot, SnapshotId, SourceImage,
    Stage, anchored, gpu_plan, render,
};
use luxforge_gpu::qualification::boundary_as;
use luxforge_test_macros::slow;
use serde_json::json;
use std::sync::Arc;

/// The tiles' side: twelve of them over the 360 × 240 stage, the last column and row narrower.
const SIDE: u32 = 96;

#[test]
#[slow]
fn gpu_rest_a_stage_in_tiles_is_the_stage_in_one_region_bit_for_bit() {
    let Some(qualifier) =
        headless("gpu_rest_a_stage_in_tiles_is_the_stage_in_one_region_bit_for_bit")
    else {
        return;
    };
    qualifier.set_poison(true);
    let registry = ModuleRegistry::builtin();
    let basic = Layer::new(
        BASIC_EFFECT,
        serde_json::json!({"exposure": 0.4, "contrast": 20.0}),
    );
    let families: [(&str, Vec<Layer>); 6] = [
        (
            "Texture",
            vec![Layer::new(
                PRESENCE_EFFECT,
                serde_json::json!({"texture": 35.0}),
            )],
        ),
        (
            "Presence",
            vec![Layer::new(
                PRESENCE_EFFECT,
                serde_json::json!({"texture": 35.0, "clarity": 30.0, "dehaze": 20.0}),
            )],
        ),
        (
            "Detail",
            vec![Layer::new(
                DETAIL_EFFECT,
                serde_json::json!({"sharpening": 60.0, "luminance": 40.0, "colour": 40.0}),
            )],
        ),
        (
            "lens",
            vec![
                basic.clone(),
                luxforge_core::qualification::lens_layer(-0.004, (WIDTH, HEIGHT)),
            ],
        ),
        (
            "perspective",
            vec![
                basic.clone(),
                Layer::new(
                    PERSPECTIVE_EFFECT,
                    serde_json::json!({"horizontal": 25, "vertical": -15}),
                ),
            ],
        ),
        (
            "Presence after Detail",
            vec![
                Layer::new(DETAIL_EFFECT, serde_json::json!({"sharpening": 50.0})),
                Layer::new(
                    PRESENCE_EFFECT,
                    serde_json::json!({"texture": 20.0, "clarity": 25.0}),
                ),
            ],
        ),
    ];
    let stage = Stage {
        width: WIDTH,
        height: HEIGHT,
    };
    for format in [BoundaryFormat::Half, BoundaryFormat::Float] {
        let source = source(format);
        let pixels = whole(&source);
        for (family, layers) in &families {
            let name = format!("{format:?} {family}");
            let recipe = Recipe {
                layers: layers.clone(),
                ..Recipe::default()
            };
            // The exact render, whose boundaries name every tile's window.
            let context = RenderContext::new();
            let exact = render(
                &registry,
                source.whole().expect("a test's source is never paged"),
                &recipe,
                RenderOptions::exact(&Cancel::never()),
                &context,
            )
            .expect("the exact render");
            let request = GpuPlanRequest::exact(0, stage).qualifying();
            let request = match format {
                BoundaryFormat::Float => request.linear(),
                BoundaryFormat::Half => request,
            };
            let plan = match gpu_plan(&registry, &recipe, request).expect("a stack") {
                GpuAnswer::Plan(plan) => *plan,
                GpuAnswer::Fallback(reason) => panic!("{name}: {reason}"),
            };
            let anchor = plan.anchor();
            let output = plan.geometry.output();
            let stage_grid = plan.geometry.stage_grid(1.0).expect("a stage grid");
            let draw = |rect: Region, window: Region| {
                let held = boundary_as(
                    format,
                    window.width,
                    window.height,
                    1,
                    &cut(&pixels, window),
                )
                .expect("a boundary");
                let grid = stage_grid
                    .as_ref()
                    .map(|grid| WarpGrid::new(&grid.part(rect).expect("the tile's part")));
                let converted = surface_plan_over(
                    &plan,
                    held,
                    (window.x0, window.y0),
                    grid.as_ref(),
                    Some(rect),
                )
                .expect("a runnable plan");
                // Every tile reads the one light of the whole stage.
                lit(&qualifier, &source, &converted).expect("the plan's lights");
                qualifier
                    .evaluate_codes(&converted)
                    .unwrap_or_else(|error| panic!("{name}: {rect:?}: {error}"))
            };
            // The whole output stage as one region, over the whole source.
            let whole_rect = Region {
                x0: 0,
                y0: 0,
                width: output.width,
                height: output.height,
            };
            let reference = draw(
                whole_rect,
                Region {
                    x0: 0,
                    y0: 0,
                    width: WIDTH,
                    height: HEIGHT,
                },
            );
            assert_eq!(reference.len(), whole_rect.pixels() as usize, "{name}");
            let mut tiles = 0;
            for y0 in (0..output.height).step_by(SIDE as usize) {
                for x0 in (0..output.width).step_by(SIDE as usize) {
                    let rect = Region {
                        x0,
                        y0,
                        width: SIDE.min(output.width - x0),
                        height: SIDE.min(output.height - y0),
                    };
                    // The window the region reads, as the planner plans a tile's, anchored.
                    let frame = luxforge_core::qualification::region_boundary(
                        &exact,
                        0,
                        [rect.x0, rect.y0, rect.width, rect.height],
                        format,
                    )
                    .expect("the tile's window");
                    let window = anchored(
                        Region {
                            x0: frame.origin.0,
                            y0: frame.origin.1,
                            width: frame.width,
                            height: frame.height,
                        },
                        anchor,
                    );
                    let codes = draw(rect, window);
                    for y in 0..rect.height {
                        for x in 0..rect.width {
                            let tile = codes[(y * rect.width + x) as usize];
                            let whole = reference[((y0 + y) * output.width + x0 + x) as usize];
                            assert!(
                                tile == whole,
                                "{name}: the tile at ({x0}, {y0}), window {window:?}, draws \
                                 {tile:?} at ({x}, {y}) where the whole stage draws {whole:?}"
                            );
                        }
                    }
                    tiles += 1;
                }
            }
            assert!(tiles > 6, "{name}: {tiles} tiles");
        }
    }
}

/// A committed evaluation of `recipe` over `source`, as a displayed stack's job is.
pub(super) fn committed(source: PreviewSource, recipe: Recipe) -> Evaluation {
    let asset = AssetId::new();
    let entry = HistoryEntry {
        id: EntryId::new(),
        asset_id: asset.clone(),
        sequence: 1,
        action_id: "set-presence".into(),
        label: "Presence".into(),
        parameters: json!({}),
        actor: "test".into(),
        timestamp_ms: 0,
        request_id: None,
        base_revision: 0,
        result_revision: 1,
        snapshot: Snapshot {
            id: SnapshotId::new(),
            asset_id: asset,
            recipe: recipe.clone(),
        },
        undo_parent: None,
        restore_target: None,
    };
    Evaluation::new(
        Arc::new(super::gpu_tiles_tests::registry()),
        RenderContext::new(),
        source,
        entry,
        recipe,
        None,
    )
}

/// A JPEG of `width` × `height` whose codes are never read: planning reads no pixel.
fn jpeg_of(width: u32, height: u32) -> PreviewSource {
    PreviewSource::Jpeg(SourceImage {
        width,
        height,
        rgba: Arc::new(vec![0; (width * height * 4) as usize]),
        fingerprint: format!("sha256:gpu-rest-{width}x{height}"),
        orientation: 1,
        capture: Default::default(),
    })
}

/// A RAW development of `width` × `height`, every value one grey.
fn raw_of(width: u32, height: u32) -> PreviewSource {
    let planes = vec![0.18f32; 3 * (width * height) as usize];
    PreviewSource::Raw {
        image: LinearImage::new(width, height, planes).expect("finite planes"),
        settings: LinearSettings::default(),
    }
}

/// The generated 60 MP JPEG's size, and the DJI Air 2S's.
const SIXTY: (u32, u32) = (10_000, 6_000);
const AIR_2S: (u32, u32) = (5_472, 3_648);

/// A radial mask a little off centre, numbered `index`.
fn radial_mask(index: usize) -> Mask {
    let mut mask = Mask::new(format!("Mask {}", index + 1));
    let t = index as f64 / 3.0;
    mask.components.push(Component::new(
        "Radial 1",
        ComponentMode::Add,
        "radial",
        json!({"x": 0.25 + 0.5 * t, "y": 0.5, "radius_x": 0.2, "radius_y": 0.25,
               "angle": 10.0, "feather": 45.0}),
    ));
    mask
}

fn detail() -> Layer {
    Layer::new(
        DETAIL_EFFECT,
        json!({"sharpening": 60.0, "luminance": 40.0, "colour": 40.0}),
    )
}

/// The stacks the rest is measured on (`docs/specs/performance.md`, the GPU-first measurements),
/// each over a source of its photograph's size: the 60 MP drag stack, the
/// Air 2S's masked stack and three-segment stack, and Detail alone on a 24 MP JPEG.
pub(super) fn measured_stacks() -> Vec<(&'static str, PreviewSource, Recipe)> {
    let presence = |fields: serde_json::Value| Layer::new(PRESENCE_EFFECT, fields);
    let full_presence = || presence(json!({"texture": 100.0, "clarity": 100.0, "dehaze": 100.0}));
    let masked_presence = || presence(json!({"clarity": 50.0, "texture": 40.0}));
    // Detail, the full Basic layer and Presence's three fields at +100, in the order
    // `editor-latency --detail --basic --presence` commits them.
    let drag = Recipe {
        layers: vec![
            detail(),
            Layer::new(
                BASIC_EFFECT,
                json!({"exposure": 0.5, "contrast": 25.0, "highlights": -30.0, "shadows": 30.0,
                       "whites": -15.0, "blacks": 15.0, "temperature": 20.0, "tint": -10.0,
                       "vibrance": 30.0, "saturation": 15.0}),
            ),
            full_presence(),
        ],
        ..Recipe::default()
    };
    // Detail, a global Presence of Texture 25 and Clarity 20, and three masks each holding a
    // masked exposure and a masked Presence of Clarity 50 and Texture 40.
    let mut masked = Recipe {
        layers: vec![
            detail(),
            presence(json!({"texture": 25.0, "clarity": 20.0})),
        ],
        ..Recipe::default()
    };
    for index in 0..3 {
        let mask = radial_mask(index);
        masked.layers.push(Layer {
            mask: Some(mask.id.clone()),
            ..Layer::new(BASIC_EFFECT, json!({"exposure": 0.6}))
        });
        masked.layers.push(Layer {
            mask: Some(mask.id.clone()),
            ..masked_presence()
        });
        masked.masks.push(mask);
    }
    // Detail, Presence's three fields at +100, a radial's masked Presence and the lens profile.
    let mask = radial_mask(0);
    let three = Recipe {
        layers: vec![
            detail(),
            full_presence(),
            Layer {
                mask: Some(mask.id.clone()),
                ..masked_presence()
            },
            luxforge_core::qualification::lens_layer(-0.06, AIR_2S),
        ],
        masks: vec![mask],
        ..Recipe::default()
    };
    let detail_alone = Recipe {
        layers: vec![detail()],
        ..Recipe::default()
    };
    vec![
        ("the 60 MP drag stack", jpeg_of(SIXTY.0, SIXTY.1), drag),
        (
            "the Air 2S masked stack",
            raw_of(AIR_2S.0, AIR_2S.1),
            masked,
        ),
        (
            "the Air 2S three-segment stack",
            raw_of(AIR_2S.0, AIR_2S.1),
            three,
        ),
        ("Detail alone at 24 MP", jpeg_of(6_000, 4_000), detail_alone),
    ]
}

/// The tiles the editor plans for `evaluation`'s picture at rest at Fit in the evidence window.
fn planned_tiles(evaluation: &Evaluation) -> Box<luxforge_core::RestTiles> {
    let rest = luxforge_core::qualification::rest_plan(
        evaluation,
        GpuView::Fit(super::gpu_qualification::fit_bounds()),
    )
    .expect("a rest plan");
    match rest.tiles {
        Some(Ok(tiles)) => tiles,
        other => panic!("no tiles: {other:?}"),
    }
}

/// The measured stacks, and a colour layer before a spatial one, whose colour steps take a link of
/// their own ahead of the first spatial link: every shape of chain the charge counts.
fn charged_stacks() -> Vec<(&'static str, PreviewSource, Recipe)> {
    let mut stacks = measured_stacks();
    stacks.push((
        "Basic before Presence at 24 MP",
        jpeg_of(6_000, 4_000),
        Recipe {
            layers: vec![
                Layer::new(BASIC_EFFECT, json!({"exposure": 0.4, "contrast": 20.0})),
                Layer::new(
                    PRESENCE_EFFECT,
                    json!({"texture": 30.0, "clarity": 40.0, "dehaze": 25.0}),
                ),
            ],
            ..Recipe::default()
        },
    ));
    stacks
}

/// What the photo surface's slot for `tile` charges by the desktop's figures with no device
/// (`region_charge`'s parts): the boundary over its window, a tail's intermediate, the output in
/// its size bucket with its uniform, and the chain's charge.
fn surface_charge(tiles: &luxforge_core::RestTiles, tile: &luxforge_core::RestTile) -> u64 {
    let (plan, window, rect) = (&tiles.plan, tile.window, tile.rect);
    luxforge_gpu::texture_charge(
        (window.width, window.height),
        tiles.format,
        (rect.width, rect.height),
        super::gpu_plan::has_tail(plan).then_some((plan.geometry.clamps, plan.linear)),
        true,
        super::compare_after::DEVICE_TEXTURE_LIMIT,
    ) + super::gpu_preview::chain_charge(plan, window, tiles.format)
}

/// The core charges a picture at rest's tile what the photo surface's slot allocates for it
/// (`docs/design/gpu-preview.md`, "The picture at rest"): the boundary, an intermediate for each
/// link before the last, a tail's, the output in its bucket, each link's kept planes and
/// parameters and the scratch pool once — the widget crate's `texture_charge` and `chain_charge`,
/// byte for byte — on every measured stack, over the tiles the editor plans and over tiles of every
/// side; and its light links' textures, the surface's light charge but for the links' buffers.
#[test]
#[slow]
fn gpu_rest_a_tiles_charge_is_what_its_slot_allocates() {
    assert_eq!(
        luxforge_core::GPU_PREVIEW_BYTES,
        luxforge_gpu::GPU_PREVIEW_BUDGET,
        "the core plans within the surface's budget"
    );
    for (name, source, recipe) in charged_stacks() {
        let evaluation = committed(source, recipe);
        let mut planned = vec![planned_tiles(&evaluation)];
        for side in luxforge_core::REST_TILE_SIDES {
            planned.push(
                luxforge_core::qualification::rest_tiles(
                    &evaluation,
                    super::gpu_qualification::fit_bounds(),
                    side,
                )
                .expect("tiles"),
            );
        }
        for tiles in &planned {
            let count = tiles.tiles.len();
            for tile in [0, count / 3, count / 2, count - 1].map(|index| &tiles.tiles[index]) {
                let core = luxforge_core::rest_slot_bytes(
                    &tiles.plan,
                    tile.window,
                    tiles.format,
                    (tile.rect.width, tile.rect.height),
                    true,
                );
                assert_eq!(
                    core,
                    surface_charge(tiles, tile),
                    "{name}: the tile at {:?} over {:?}",
                    tile.rect,
                    tile.window
                );
            }
            let lights = luxforge_core::rest_light_bytes(&tiles.plan, tiles.format);
            let surface = super::gpu_preview::light_charge(&tiles.plan, tiles.format);
            assert_eq!(
                lights == 0,
                tiles.plan.lights.is_empty(),
                "{name}: light links"
            );
            assert!(
                (lights..lights + (1 << 20)).contains(&surface),
                "{name}: the light links' textures {lights} B, the surface's charge {surface} B"
            );
        }
    }
}

/// On a device, the slot the photo surface holds for a tile of the measured stacks charges the
/// core's figure, its light links' textures and the buffers the device sizes: every link's words
/// and blocks, and each light link's own, under a megabyte.
#[test]
#[slow]
fn gpu_rest_a_tiles_charge_is_the_slots_own_on_a_device() {
    let Some(qualifier) = headless("gpu_rest_a_tiles_charge_is_the_slots_own_on_a_device") else {
        return;
    };
    for (name, source, recipe) in charged_stacks() {
        let evaluation = committed(source, recipe);
        let tiles = planned_tiles(&evaluation);
        if tiles.warp().is_some() {
            // A lens warp's tail reads its part of the stage's grid, which only the desktop's grid
            // worker computes; its charge is held above without a device.
            continue;
        }
        let tile = tiles.tiles[tiles.tiles.len() / 2];
        let window = tile.window;
        let format = tiles.format;
        let texels = vec![0u8; window.pixels() as usize * format.texel_bytes()];
        let boundary = luxforge_gpu::GpuBoundary::new(
            Arc::new(texels),
            window.width,
            window.height,
            1,
            format,
        )
        .expect("a boundary");
        let plan = surface_plan_over(
            &tiles.plan,
            boundary,
            (window.x0, window.y0),
            None,
            Some(tile.rect),
        )
        .expect("a runnable plan");
        let charged = qualifier.charged_bytes(&plan).expect("a charge");
        let buffers: u64 = qualifier.buffer_bytes(&plan).expect("buffers").iter().sum();
        let core = luxforge_core::rest_slot_bytes(
            &tiles.plan,
            window,
            tiles.format,
            (tile.rect.width, tile.rect.height),
            true,
        ) + luxforge_core::rest_light_bytes(&tiles.plan, tiles.format);
        let rest = charged - buffers - core;
        assert!(
            rest < 1 << 20 && (rest == 0) == tiles.plan.lights.is_empty(),
            "{name}: the slot charges {charged} B, {buffers} B of it buffers, the core {core} B"
        );
    }
}

/// Whether `tile`'s rectangle holds the centre of `output`.
fn holds_centre(tile: &luxforge_core::RestTile, output: Stage) -> bool {
    let (x, y) = (output.width / 2, output.height / 2);
    (tile.rect.x0..tile.rect.x1()).contains(&x) && (tile.rect.y0..tile.rect.y1()).contains(&y)
}

/// The editor's tiles for the measured stacks, by the plan's own figures: within the rest's share
/// beside the view plan, the source and the accumulator, at most 1.25 GiB, and each tile's window
/// carrying at most about 24 MP·links, or the smallest side. The 60 MP drag stack's picture at rest
/// is 15 tiles of 2048 px, and a 60 MP RAW's tile fits beside its source. Prints each stack's
/// side, count, slot shapes, share and a middle tile's charge and work, and those of the tile
/// holding the stage's centre at every side.
#[test]
#[slow]
fn gpu_rest_the_measured_stacks_are_tiled_within_the_rests_share() {
    for (name, source, recipe) in measured_stacks() {
        let evaluation = committed(source, recipe);
        let tiles = planned_tiles(&evaluation);
        let side = tiles
            .tiles
            .iter()
            .map(|tile| tile.rect.width.max(tile.rect.height))
            .max()
            .expect("a tile");
        let share = tiles.share.expect("a share");
        assert!(share <= luxforge_core::REST_SHARE_MAX, "{name}");
        let output = tiles.output;
        let middle = tiles
            .tiles
            .iter()
            .find(|tile| holds_centre(tile, output))
            .expect("a tile in the middle");
        let slot = luxforge_core::rest_slot_bytes(
            &tiles.plan,
            middle.window,
            tiles.format,
            (middle.rect.width, middle.rect.height),
            true,
        ) + luxforge_core::rest_light_bytes(&tiles.plan, tiles.format);
        let links = tiles.plan.spatial.len().max(1) as u64;
        let work = middle.window.pixels() * links;
        let shapes = tiles
            .tiles
            .windows(2)
            .filter(|pair| {
                (
                    pair[0].window.width,
                    pair[0].window.height,
                    pair[0].rect.width,
                    pair[0].rect.height,
                ) != (
                    pair[1].window.width,
                    pair[1].window.height,
                    pair[1].rect.width,
                    pair[1].rect.height,
                )
            })
            .count()
            + 1;
        eprintln!(
            "{name}: {} tiles of {side} px over {}x{} in {shapes} slot shapes; share {:.1} MB; \
             the centre tile's window {}x{}, its slot {:.1} MB, {:.1} MP·links over {links} \
             spatial links",
            tiles.tiles.len(),
            output.width,
            output.height,
            share as f64 / 1e6,
            middle.window.width,
            middle.window.height,
            slot as f64 / 1e6,
            work as f64 / 1e6,
        );
        for each in luxforge_core::REST_TILE_SIDES {
            let sided = luxforge_core::qualification::rest_tiles(
                &evaluation,
                super::gpu_qualification::fit_bounds(),
                each,
            )
            .expect("tiles");
            let tile = sided
                .tiles
                .iter()
                .find(|tile| holds_centre(tile, output))
                .expect("a tile in the middle");
            let new = luxforge_core::rest_slot_bytes(
                &sided.plan,
                tile.window,
                sided.format,
                (tile.rect.width, tile.rect.height),
                true,
            ) + luxforge_core::rest_light_bytes(&sided.plan, sided.format);
            eprintln!(
                "  at {each} px: {} tiles, the centre tile's window {}x{}, its slot {:.1} MB, {:.1} \
                 MP·links",
                sided.tiles.len(),
                tile.window.width,
                tile.window.height,
                new as f64 / 1e6,
                (tile.window.pixels() * links) as f64 / 1e6
            );
        }
        let smallest = luxforge_core::REST_TILE_SIDES[luxforge_core::REST_TILE_SIDES.len() - 1];
        assert!(
            side == smallest || (slot <= share && work <= luxforge_core::REST_TILE_WORK),
            "{name}: a side of {side} px"
        );
        let area: u64 = tiles.tiles.iter().map(|tile| tile.rect.pixels()).sum();
        assert_eq!(
            area,
            u64::from(output.width) * u64::from(output.height),
            "{name}: every pixel once"
        );
    }
    // The 60 MP drag stack's 2048 px tile in the middle of the stage, a 3363 px window, takes
    // 1.10 GB, within the share's 1.25 GiB: 15 tiles.
    let (_, source, recipe) = measured_stacks().swap_remove(0);
    let tiles = planned_tiles(&committed(source, recipe.clone()));
    assert_eq!(
        (tiles.tiles.len(), tiles.tiles[0].rect.width),
        (15, 2048),
        "the 60 MP drag stack"
    );
    // On a 60 MP RAW the surface holds 723 MB of source: the share is what the budget leaves
    // beside it, the view plan and the accumulator. Dehaze's light behind Detail needs Detail's
    // output over the whole stage, a stage texture of 963 MB in `f32`, which with a sweep's slot
    // passes the share: a light sweep computes it with no stage texture, Detail's tiles reduced
    // into it, and the stack's tiles are drawn chained, within the share. Without Dehaze the stack
    // is one sweep, chained, and its tile's slot fits the share.
    let (width, height) = (9_504, 6_336);
    let rest = luxforge_core::qualification::rest_plan(
        &committed(raw_of(width, height), recipe.clone()),
        GpuView::Fit(super::gpu_qualification::fit_bounds()),
    )
    .expect("a rest plan");
    match rest.tiles {
        Some(Ok(tiles)) => {
            let share = tiles.share.expect("a share");
            assert!(tiles.staging.sweeps().is_none(), "no stage texture fits");
            let [sweep] = &tiles.light_sweeps[..] else {
                panic!("one light sweep: {:?}", tiles.light_sweeps.len());
            };
            eprintln!(
                "the 60 MP RAW drag stack: a light sweep of Detail in {} tiles of {} px, its slot \
                 {:.1} MB within the share's {:.1} MB, then {} chained tiles",
                sweep.tiles.len(),
                sweep.side,
                sweep.slot_bytes as f64 / 1e6,
                share as f64 / 1e6,
                tiles.tiles.len()
            );
            assert!(sweep.slot_bytes <= share && sweep.side % 16 == 0);
        }
        other => panic!("the 60 MP RAW drag stack: {other:?}"),
    }
    let mut recipe = recipe;
    recipe.layers[2].payload = json!({"texture": 100.0, "clarity": 100.0});
    let evaluation = committed(raw_of(width, height), recipe);
    let tiles = planned_tiles(&evaluation);
    let share = tiles.share.expect("a share");
    let source = u64::from(width) * u64::from(height) * 12;
    let output = tiles.output;
    let centre = tiles
        .tiles
        .iter()
        .find(|tile| holds_centre(tile, output))
        .expect("a centre tile");
    let slot = luxforge_core::rest_slot_bytes(
        &tiles.plan,
        centre.window,
        tiles.format,
        (centre.rect.width, centre.rect.height),
        true,
    ) + luxforge_core::rest_light_bytes(&tiles.plan, tiles.format);
    eprintln!(
        "the 60 MP RAW drag stack without Dehaze: {} tiles of {} px; source {:.1} MB, share {:.1} \
         MB, the centre tile's slot {:.1} MB",
        tiles.tiles.len(),
        tiles.tiles[0].rect.width,
        source as f64 / 1e6,
        share as f64 / 1e6,
        slot as f64 / 1e6
    );
    assert!(
        slot <= share && source + share <= luxforge_core::GPU_PREVIEW_BYTES,
        "the 60 MP RAW's tile fits beside its source"
    );
}

/// The picture at rest the photo surface draws, reduced to the view, and its histogram and clipping
/// counts are the same, byte for byte and count for count, whatever side its tiles take and
/// whether they are drawn by slot shape or row by row, and so is the stage at full resolution:
/// every tile's codes are the whole stage's (the anchor contract, and a lens warp's tail
/// interpolating the stage's grid from its lattice alone, whatever node a tile's part of it starts
/// at). The reduction adds a view pixel's share of each tile it reaches in the order the tiles are
/// drawn, so a seam through a view pixel regroups its `f32` sum; here every such regrouping
/// quantizes to the same codes. On both paths, over every family whose texels depend on more than
/// their own pixel, a lens warp on a grid whose spacing is not a power of two among them.
#[test]
#[slow]
fn gpu_rest_the_picture_at_rest_is_the_same_at_every_side_and_order() {
    let test = "gpu_rest_the_picture_at_rest_is_the_same_at_every_side_and_order";
    let Some((backend, name)) = super::gpu_tiles_tests::host_adapter(test) else {
        return;
    };
    assert!(
        super::gpu_plan::install_output_encoding(),
        "the surface holds the core's output encoding"
    );
    let window = crate::adapters::open(&backend, &name)
        .unwrap_or_else(|unopened| panic!("{test}: the surface's device: {unopened:?}"));
    let mut surface = luxforge_gpu::headless::HeadlessSurface::new(&window.device, &window.queue);
    let bounds = luxforge_core::ProxyBounds {
        width: 160,
        height: 120,
    };
    // Each family's layers, made fresh for each evaluation.
    type Layers = fn() -> Vec<Layer>;
    let families: [(&str, Layers); 6] = [
        // Its spots are solved once for all its tiles, whatever their windows.
        ("Clone and Heal", || {
            vec![super::gpu_tiles_tests::corrections()]
        }),
        ("Presence", || {
            vec![Layer::new(
                PRESENCE_EFFECT,
                json!({"texture": 35.0, "clarity": 30.0, "dehaze": 20.0}),
            )]
        }),
        ("Detail", || vec![detail()]),
        ("Presence after Detail", || {
            vec![
                detail(),
                Layer::new(
                    PRESENCE_EFFECT,
                    json!({"texture": 20.0, "clarity": 25.0, "dehaze": 15.0}),
                ),
            ]
        }),
        // A lens warp, whose tail interpolates the stage's coordinate grid, each tile through its
        // part of it: a grid of a spacing whose reciprocal is inexact, so a tile's part starting at
        // another node rounds a division by the spacing otherwise.
        ("lens", || {
            vec![luxforge_core::qualification::lens_layer(
                -0.004,
                (WIDTH, HEIGHT),
            )]
        }),
        ("Detail before a lens", || {
            vec![
                detail(),
                luxforge_core::qualification::lens_layer(-0.004, (WIDTH, HEIGHT)),
            ]
        }),
    ];
    let mut version = 0;
    for (index, format) in [BoundaryFormat::Half, BoundaryFormat::Float]
        .into_iter()
        .enumerate()
    {
        let photograph = source(format);
        let gpu = super::gpu_tiles_tests::gpu_source(index as u64 + 1, &photograph);
        for (family, layers) in families {
            let what = format!("{format:?} {family}");
            let evaluation = committed(
                photograph.clone(),
                Recipe {
                    layers: layers(),
                    ..Recipe::default()
                },
            );
            let mut drawn = Vec::new();
            let mut passes = Vec::new();
            if let Some(grid) = evaluation_grid(&evaluation) {
                assert!(
                    !grid.spacing.is_power_of_two(),
                    "{what}: a grid of {} px divides exactly",
                    grid.spacing
                );
            }
            for side in [48, 96, 2048] {
                let tiles =
                    luxforge_core::qualification::rest_tiles(&evaluation, bounds, side).unwrap();
                let mut rows = tiles.clone();
                rows.tiles.sort_by_key(|tile| (tile.rect.y0, tile.rect.x0));
                for (order, tiles) in [("by shape", tiles), ("row by row", rows)] {
                    version += 1;
                    let handed = super::gpu_preview::rest_now(&gpu, &tiles, version).unwrap();
                    let rest = surface
                        .rest(&gpu, &handed)
                        .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
                    assert_eq!(
                        rest.codes.len(),
                        (tiles.reduction.as_ref().unwrap().view.0
                            * tiles.reduction.as_ref().unwrap().view.1)
                            as usize,
                        "{what}"
                    );
                    passes.push(rest.figures.evaluation.spatial_passes);
                    // The stage at full resolution, tile by tile, besides its reduction.
                    version += 1;
                    let stage = stage_codes(&mut surface, &gpu, &tiles, version);
                    drawn.push((
                        side,
                        order,
                        tiles.tiles.len(),
                        (rest.codes, stage),
                        rest.counts,
                    ));
                }
            }
            if family == "Clone and Heal" {
                assert!(passes[0] > 0, "{what}: the repair's passes");
                assert!(
                    passes.iter().all(|ran| *ran == passes[0]),
                    "{what}: solved once, not for every tile: {passes:?}"
                );
            }
            let (_, _, _, codes, counts) = &drawn[0];
            for (side, order, count, other, counted) in &drawn {
                assert!(
                    other == codes,
                    "{what}: {count} tiles of {side} px {order} draw another picture at rest"
                );
                assert_eq!(counted, counts, "{what}: {side} px {order}");
            }
            eprintln!(
                "{test}: {what}: {} pictures at rest, 1 to {} tiles, byte for byte",
                drawn.len(),
                drawn.iter().map(|(_, _, count, ..)| *count).max().unwrap()
            );
        }
    }
}

/// The coordinate grid of the whole output stage a lens warp in `evaluation`'s stack is drawn
/// through, `None` for a stack without one.
fn evaluation_grid(evaluation: &Evaluation) -> Option<luxforge_core::CoordinateGrid> {
    let tiles = planned_tiles(evaluation);
    tiles
        .warp()
        .map(|warp| warp.stage_grid(1.0).expect("a stage grid").expect("a grid"))
}

/// The output stage of `tiles` drawn tile by tile by `surface`, each tile as a picture at rest
/// draws it, laid at its place: RGBA codes row by row.
fn stage_codes(
    surface: &mut luxforge_gpu::headless::HeadlessSurface,
    gpu: &luxforge_gpu::GpuSource,
    tiles: &luxforge_core::RestTiles,
    version: u64,
) -> Vec<[u8; 4]> {
    let handed = super::gpu_preview::rest_now(gpu, tiles, version).unwrap();
    let width = tiles.output.width as usize;
    let mut frame = vec![[0u8; 4]; width * tiles.output.height as usize];
    for plan in handed.tiles.iter() {
        let [x0, y0, x1, _] = plan.region.expect("a region").rect;
        let codes = surface
            .tile(gpu, plan)
            .unwrap_or_else(|fallback| panic!("the tile at ({x0}, {y0}): {fallback:?}"));
        let across = (x1 - x0) as usize;
        for (row, line) in codes.chunks_exact(across).enumerate() {
            let at = (y0 as usize + row) * width + x0 as usize;
            frame[at..at + across].copy_from_slice(line);
        }
    }
    frame
}

/// The corpus's RAWs at full resolution in tiles of 512 and 1024 px: the same codes, pixel for
/// pixel, through each recipe `LUXFORGE_REST_RECIPES` names (comma-separated corpus recipe ids,
/// the stack as opened by default) on each RAW `LUXFORGE_GPU_CORPUS_SOURCES` names (every RAW by
/// default); and where the editor plans the stack in staged sweeps, the picture at rest at Fit the
/// same drawn staged and chained. Prints where the differences fall.
/// `LUXFORGE_RAW_MANIFEST=MANIFEST cargo test --release -p luxforge-app
/// gpu_rest_raw_tiles_are_the_same_at_every_side -- --ignored --nocapture`.
#[test]
#[ignore = "the corpus RAWs: set LUXFORGE_RAW_MANIFEST to the private RAW manifest"]
fn gpu_rest_raw_tiles_are_the_same_at_every_side() {
    use super::gpu_qualification::{Opened, corpus_sources};
    let test = "gpu_rest_raw_tiles_are_the_same_at_every_side";
    let Some((backend, name)) = super::gpu_tiles_tests::host_adapter(test) else {
        return;
    };
    assert!(super::gpu_plan::install_output_encoding());
    let window = crate::adapters::open(&backend, &name).unwrap();
    let mut surface = luxforge_gpu::headless::HeadlessSurface::new(&window.device, &window.queue);
    let read = |path: std::path::PathBuf| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let manifest = read(
        std::env::var("LUXFORGE_RAW_MANIFEST")
            .expect("a manifest")
            .into(),
    );
    let corpus = read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/preview/corpus.json"),
    );
    let wanted = |key: &str| -> Option<Vec<String>> {
        std::env::var(key)
            .ok()
            .map(|list| list.split(',').map(str::to_owned).collect())
    };
    let sources = wanted("LUXFORGE_GPU_CORPUS_SOURCES");
    let recipes = wanted("LUXFORGE_REST_RECIPES").unwrap_or_else(|| vec![String::new()]);
    let dir = luxforge_testbase::paths::temp_dir("gpu-rest-raw");
    let mut version = 0;
    let mut failures = Vec::new();
    let found = corpus_sources(
        &corpus,
        std::path::Path::new("/nonexistent"),
        Some(&manifest),
    );
    for (index, source) in found
        .iter()
        .filter(|source| source.raw)
        .filter(|source| sources.as_ref().is_none_or(|ids| ids.contains(&source.id)))
        .enumerate()
    {
        for recipe in &recipes {
            let steps: Vec<serde_json::Value> = corpus["recipes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["id"] == recipe.as_str())
                .map_or_else(Vec::new, |entry| entry["steps"].as_array().unwrap().clone());
            let what = format!("{} {recipe}", source.id);
            let catalog = dir.join(format!("{}-{recipe}.sqlite", source.id));
            let opened = Opened::new(source, &steps, &catalog).expect("the RAW opened");
            let job = super::tasks::ready_preview_job(
                &opened.owner,
                luxforge_core::PreviewRequest::new(opened.client, opened.asset.clone()),
            )
            .expect("a job");
            let mut evaluation = job.evaluation;
            // Layers whose effect holds `LUXFORGE_REST_DROP` left out, to bisect a stack.
            if let Ok(dropped) = std::env::var("LUXFORGE_REST_DROP") {
                let mut recipe = evaluation.recipe().clone();
                recipe
                    .layers
                    .retain(|layer| !layer.effect_id.contains(dropped.as_str()));
                evaluation = committed(evaluation.source().clone(), recipe);
            }
            let gpu = super::gpu_preview::gpu_source_of(index as u64 + 1, evaluation.source())
                .expect("a GPU source");
            let bounds = super::gpu_qualification::fit_bounds();
            // Staged where the editor plans it so, its codes and counts the chained tiles'.
            if let Some(failure) =
                staged_against_chained(&what, &mut surface, &gpu, &evaluation, &mut version)
            {
                failures.push(failure);
            }
            let mut frames = Vec::new();
            let sides: Vec<u32> = std::env::var("LUXFORGE_REST_SIDES").map_or_else(
                |_| vec![512, 1024],
                |list| list.split(',').map(|side| side.parse().unwrap()).collect(),
            );
            for side in sides {
                let tiles =
                    luxforge_core::qualification::rest_tiles(&evaluation, bounds, side).unwrap();
                version += 1;
                let codes = stage_codes(&mut surface, &gpu, &tiles, version);
                frames.push((tiles.output, codes));
            }
            let (output, first) = &frames[0];
            let (_, second) = &frames[1];
            let differing: Vec<(u32, u32)> = first
                .iter()
                .zip(second)
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(at, _)| (at as u32 % output.width, at as u32 / output.width))
                .collect();
            let layers: Vec<&str> = evaluation
                .recipe()
                .layers
                .iter()
                .map(|layer| layer.effect_id.as_str())
                .collect();
            eprintln!(
                "{test}: {what} {layers:?}, stage {}x{}: {} of {} pixels differ between 512 and \
                 1024 px tiles; first {:?}",
                output.width,
                output.height,
                differing.len(),
                first.len(),
                differing.iter().take(12).collect::<Vec<_>>()
            );
            if !differing.is_empty() {
                let columns: std::collections::BTreeSet<u32> =
                    differing.iter().map(|(x, _)| *x).collect();
                let rows: std::collections::BTreeSet<u32> =
                    differing.iter().map(|(_, y)| *y).collect();
                eprintln!(
                    "  columns {:?}..{:?} ({} distinct), rows {:?}..{:?} ({} distinct)",
                    columns.first(),
                    columns.last(),
                    columns.len(),
                    rows.first(),
                    rows.last(),
                    rows.len()
                );
                let largest = first
                    .iter()
                    .zip(second)
                    .flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c])))
                    .max();
                // How far each differing pixel is from the nearest seam of the 512 px tiles.
                let mut near = [0usize; 5];
                for (x, y) in &differing {
                    let seam = |at: u32| (at % 512).min(512 - at % 512);
                    let distance = seam(*x).min(seam(*y));
                    near[match distance {
                        0..=8 => 0,
                        9..=64 => 1,
                        65..=128 => 2,
                        129..=200 => 3,
                        _ => 4,
                    }] += 1;
                }
                eprintln!(
                    "  largest code difference {largest:?}; by distance to a 512 px seam \
                     (<=8, <=64, <=128, <=200, more): {near:?}"
                );
                failures.push(what);
            }
        }
    }
    assert!(
        failures.is_empty(),
        "differ at 512 and 1024 px: {failures:?}"
    );
}

/// What every staged plan holds, whatever its stack: sweeps in order over the plan's spatial
/// operations, the first reading the source and every later one the stage texture the one before
/// it wrote; every sweep's tiles covering its rectangle once, each window anchored to the sweep's
/// own links; each sweep before the last covering every window the next reads, of the content
/// stage; the last covering the output stage; and the stage textures sized to the content stage.
fn assert_staged(what: &str, plan: &luxforge_core::GpuPlan, output: Stage, sweeps: &GpuSweeps) {
    let count = sweeps.sweeps.len();
    assert!(count >= 2, "{what}: {count} sweeps");
    let stage = plan.boundary.stage;
    assert_eq!(sweeps.stage, stage, "{what}");
    assert_eq!(
        sweeps.texture_bytes,
        u64::from(stage.width) * u64::from(stage.height) * sweeps.format.texel_bytes() as u64,
        "{what}"
    );
    assert_eq!(
        sweeps.textures,
        (count as u32 - 1).min(luxforge_core::SWEEP_STAGE_TEXTURES),
        "{what}"
    );
    let mut next = 0;
    for (index, sweep) in sweeps.sweeps.iter().enumerate() {
        let what = format!("{what}: sweep {index}");
        assert_eq!(sweep.spatial.start, next, "{what}: in order");
        assert!(!sweep.spatial.is_empty(), "{what}");
        next = sweep.spatial.end;
        assert_eq!(
            (sweep.first, sweep.last),
            (index == 0, index == count - 1),
            "{what}"
        );
        assert_eq!(sweep.reads.is_none(), sweep.first, "{what}");
        assert_eq!(sweep.writes.is_none(), sweep.last, "{what}");
        if index > 0 {
            assert_eq!(
                sweep.reads,
                sweeps.sweeps[index - 1].writes,
                "{what}: reads what the sweep before wrote"
            );
        }
        let area: u64 = sweep.tiles.iter().map(|tile| tile.rect.pixels()).sum();
        match sweep.carries {
            None => assert_eq!(area, sweep.covers.pixels(), "{what}: every pixel once"),
            Some(carried) => {
                assert!(
                    !sweep.first && !sweep.last,
                    "{what}: carries a stage's part"
                );
                assert_eq!(
                    carried, sweep.covers,
                    "{what}: carries what it does not draw"
                );
                assert!(area < sweep.covers.pixels(), "{what}: draws only a part");
                let before = sweeps.sweeps[index - 1].covers;
                assert!(
                    carried.x0 >= before.x0
                        && carried.y0 >= before.y0
                        && carried.x1() <= before.x1()
                        && carried.y1() <= before.y1(),
                    "{what}: {carried:?} written by the sweep before, {before:?}"
                );
            }
        }
        for tile in &sweep.tiles {
            let (rect, window) = (tile.rect, tile.window);
            assert!(
                rect.x0 >= sweep.covers.x0
                    && rect.y0 >= sweep.covers.y0
                    && rect.x1() <= sweep.covers.x1()
                    && rect.y1() <= sweep.covers.y1(),
                "{what}: {rect:?} within {:?}",
                sweep.covers
            );
            assert_eq!(
                (
                    window.x0 % sweep.anchor.multiple.0,
                    window.y0 % sweep.anchor.multiple.1
                ),
                (0, 0),
                "{what}: {window:?} anchored to {:?}",
                sweep.anchor
            );
            if !sweep.last {
                assert!(
                    window.x0 <= rect.x0
                        && window.y0 <= rect.y0
                        && window.x1() >= rect.x1()
                        && window.y1() >= rect.y1(),
                    "{what}: {window:?} holds {rect:?}"
                );
            }
        }
        if sweep.last {
            assert_eq!(
                sweep.covers,
                Region {
                    x0: 0,
                    y0: 0,
                    width: output.width,
                    height: output.height
                },
                "{what}: the output stage"
            );
        } else {
            let after = &sweeps.sweeps[index + 1];
            for tile in &after.tiles {
                let window = tile.window;
                assert!(
                    window.x0 >= sweep.covers.x0
                        && window.y0 >= sweep.covers.y0
                        && window.x1() <= sweep.covers.x1()
                        && window.y1() <= sweep.covers.y1(),
                    "{what}: the next sweep's window {window:?} within {:?}",
                    sweep.covers
                );
            }
            assert!(
                sweep.covers.x1() <= stage.width && sweep.covers.y1() <= stage.height,
                "{what}: of the content stage"
            );
        }
    }
    assert_eq!(next, plan.spatial.len(), "{what}: every spatial operation");
}

/// Each sweep's figures, as the report quotes them.
fn print_sweeps(what: &str, sweeps: &GpuSweeps) {
    eprintln!(
        "{what}: {} sweeps, {} stage textures of {:.1} MB",
        sweeps.sweeps.len(),
        sweeps.textures,
        sweeps.texture_bytes as f64 / 1e6
    );
    for sweep in &sweeps.sweeps {
        let window = sweep.tiles.iter().map(|tile| tile.window.pixels()).max();
        eprintln!(
            "  spatial {:?}: reach {} px, anchor {:?}, {} tiles of {} px over {:?}, its slot {:.1} \
             MB, the largest window {:.2} MP; reads {:?}, writes {:?}",
            sweep.spatial,
            sweep.reach,
            sweep.anchor,
            sweep.tiles.len(),
            sweep.side,
            sweep.covers,
            sweep.slot_bytes as f64 / 1e6,
            window.unwrap_or(0) as f64 / 1e6,
            sweep.reads,
            sweep.writes
        );
    }
}

/// Staged sweeps for the measured stacks, planned, not yet drawn: Detail alone is one sweep, drawn
/// chained; the 60 MP drag stack is two in one stage texture, Detail then the Presence whose
/// Dehaze reads Detail's output, its light reduced from that texture; the Air 2S's masked stack is
/// four sweeps — Detail with the global Presence, which reads no light, then each masked Presence
/// layer alone — in two stage textures; and the three-segment stack three sweeps in two, Detail,
/// then the Presence whose Dehaze reads Detail's output, then the masked Presence, its lens tail
/// in the last. Every sweep's slot, light
/// links and the stage textures fit the rest's share, and each sweep's window carries about the
/// work a tile may at most; a sweep's reach is its own links' halos and leads alone.
#[test]
fn gpu_rest_the_measured_stacks_are_planned_in_staged_sweeps() {
    for (name, source, recipe) in measured_stacks() {
        let evaluation = committed(source, recipe);
        let tiles = planned_tiles(&evaluation);
        match (name, &tiles.staging) {
            ("Detail alone at 24 MP", staging) => assert_eq!(
                staging,
                &GpuStaging::Chained(luxforge_core::Chained::OneSweep),
                "{name}"
            ),
            (_, GpuStaging::Staged(sweeps)) => {
                print_sweeps(name, sweeps);
                assert_staged(name, &tiles.plan, tiles.output, sweeps);
                let share = tiles.share.expect("a share");
                for sweep in &sweeps.sweeps {
                    assert!(
                        sweep.slot_bytes + sweeps.stage_bytes() <= share,
                        "{name}: {:?} within the share",
                        sweep.spatial
                    );
                }
                let ranges: Vec<_> = sweeps
                    .sweeps
                    .iter()
                    .map(|sweep| sweep.spatial.clone())
                    .collect();
                let lit: Vec<_> = sweeps
                    .sweeps
                    .iter()
                    .map(|sweep| sweep.lights.len())
                    .collect();
                match name {
                    "the 60 MP drag stack" => {
                        assert_eq!(ranges, [0..1, 1..2], "{name}");
                        assert_eq!((sweeps.textures, lit), (1, vec![0, 1]), "{name}");
                    }
                    "the Air 2S masked stack" => {
                        assert_eq!(ranges, [0..2, 2..3, 3..4, 4..5], "{name}");
                        assert_eq!(sweeps.textures, 2, "{name}");
                    }
                    "the Air 2S three-segment stack" => {
                        assert_eq!(ranges, [0..1, 1..2, 2..3], "{name}");
                        assert_eq!((sweeps.textures, lit), (2, vec![0, 1, 0]), "{name}");
                        assert!(tiles.warp().is_some(), "{name}: the lens tail in the last");
                    }
                    _ => panic!("{name}: an unexpected stack"),
                }
                // Every sweep's reach is its own: none carries another sweep's.
                let whole: u32 = sweeps.sweeps.iter().map(|sweep| sweep.reach).sum();
                assert!(
                    sweeps.sweeps.iter().all(|sweep| sweep.reach < whole),
                    "{name}"
                );
            }
            (_, staging) => panic!("{name}: {staging:?}"),
        }
    }
}

/// An export stream in staged sweeps within the tile worker's budget: the masked stack's sweeps'
/// tiles are row by row, so the last sweep's bands are its rows; and within a budget the stage
/// textures and a tile pass, the same stack is drawn chained, the figures naming what it needs.
#[test]
#[slow]
fn gpu_rest_a_stream_is_planned_in_staged_sweeps_within_its_budget() {
    let (name, source, recipe) = measured_stacks().swap_remove(1);
    let evaluation = committed(source, recipe);
    let budget = (2 << 30) - (256 << 20);
    let staging = luxforge_core::plan_stream_sweeps(&evaluation, budget).expect("a stream");
    let GpuStaging::Staged(sweeps) = &staging else {
        panic!("{name}: {staging:?}");
    };
    print_sweeps(&format!("{name}, a stream"), sweeps);
    let plan = luxforge_core::plan_stream(&evaluation, 512).expect("a stream");
    assert_staged(name, &plan.plan, plan.output, sweeps);
    for sweep in &sweeps.sweeps {
        assert!(sweep.slot_bytes + sweeps.stage_bytes() <= budget, "{name}");
        assert!(
            sweep.tiles.windows(2).all(|pair| {
                (pair[0].rect.y0, pair[0].rect.x0) < (pair[1].rect.y0, pair[1].rect.x0)
            }),
            "{name}: row by row"
        );
    }
    let small = 400 << 20;
    match luxforge_core::plan_stream_sweeps(&evaluation, small).expect("a stream") {
        GpuStaging::Chained(luxforge_core::Chained::OverBudget { needed, budget }) => {
            assert_eq!(budget, small);
            assert!(needed > small, "{name}: {needed} B needed");
        }
        other => panic!("{name}: {other:?}"),
    }
}

/// `tiles` reduced to the output stage's own size: every view pixel one output pixel at weight
/// one, so the rest output is the stage's codes, which the reduction decodes and quantizes again
/// to the same code. The full-resolution codes a picture at rest draws, through its own drawing.
pub(super) fn at_full_size(tiles: &luxforge_core::RestTiles) -> luxforge_gpu::RestReduction {
    let output = tiles.output;
    luxforge_gpu::RestReduction {
        view: (output.width, output.height),
        across: super::gpu_preview::axis(luxforge_core::area_coverage(output.width, output.width)),
        down: super::gpu_preview::axis(luxforge_core::area_coverage(output.height, output.height)),
    }
}

/// The families that are planned in staged sweeps over the synthetic stage: a spatial layer after
/// one that reaches past the split, with content operations before them, a masked Presence layer
/// after a global one, three sweeps through both stage textures, and a lens warp in the last
/// sweep.
pub(super) fn staged_families() -> Vec<(&'static str, Recipe)> {
    let presence = || {
        Layer::new(
            PRESENCE_EFFECT,
            json!({"texture": 35.0, "clarity": 30.0, "dehaze": 20.0}),
        )
    };
    let mask = radial_mask(1);
    vec![
        (
            // No Dehaze: a light behind the repair only staged sweeps compute, which the chained
            // drawing this test compares with refuses.
            "Clone and Heal, Presence, then Detail",
            Recipe {
                layers: vec![
                    super::gpu_tiles_tests::corrections(),
                    Layer::new(PRESENCE_EFFECT, json!({"texture": 35.0, "clarity": 30.0})),
                    detail(),
                ],
                ..Recipe::default()
            },
        ),
        (
            "Detail after Presence",
            Recipe {
                layers: vec![presence(), detail()],
                ..Recipe::default()
            },
        ),
        (
            "Basic, Presence, then Detail",
            Recipe {
                layers: vec![
                    Layer::new(BASIC_EFFECT, json!({"exposure": 0.4, "contrast": 20.0})),
                    presence(),
                    detail(),
                ],
                ..Recipe::default()
            },
        ),
        (
            "a masked Presence after Presence",
            Recipe {
                layers: vec![
                    presence(),
                    Layer {
                        mask: Some(mask.id.clone()),
                        ..Layer::new(PRESENCE_EFFECT, json!({"clarity": 50.0, "texture": 40.0}))
                    },
                ],
                masks: vec![mask],
                ..Recipe::default()
            },
        ),
        ("Presence, a masked Presence, then Detail", {
            let mask = radial_mask(2);
            Recipe {
                layers: vec![
                    presence(),
                    Layer {
                        mask: Some(mask.id.clone()),
                        ..Layer::new(PRESENCE_EFFECT, json!({"clarity": 50.0, "texture": 40.0}))
                    },
                    detail(),
                ],
                masks: vec![mask],
                ..Recipe::default()
            }
        }),
        (
            // Two masked sweeps in a row, the second clamping what the first's Basic took past
            // white.
            "Presence, two masked layers with Basic between, then Detail",
            {
                let masks = [radial_mask(0), radial_mask(2)];
                let masked = |mask: &Mask, layer| Layer {
                    mask: Some(mask.id.clone()),
                    ..layer
                };
                let local =
                    || Layer::new(PRESENCE_EFFECT, json!({"clarity": 50.0, "texture": 40.0}));
                let bright = Layer::new(BASIC_EFFECT, json!({"exposure": 1.5}));
                Recipe {
                    layers: vec![
                        presence(),
                        masked(&masks[0], local()),
                        masked(&masks[0], bright),
                        masked(&masks[1], local()),
                        detail(),
                    ],
                    masks: masks.into(),
                    ..Recipe::default()
                }
            },
        ),
        (
            "Presence, Detail and a lens",
            Recipe {
                layers: vec![
                    presence(),
                    detail(),
                    luxforge_core::qualification::lens_layer(-0.004, (WIDTH, HEIGHT)),
                ],
                ..Recipe::default()
            },
        ),
    ]
}

/// A picture at rest drawn in staged sweeps is the one its chained tiles draw, byte for byte and
/// count for count: reduced to the view, and at the output stage's own size, its full-resolution
/// codes. On both paths, over content operations in the first sweep, masked Presence, Dehaze's
/// light and a lens warp's tail in the last, at two tile sides.
#[test]
#[slow]
fn gpu_rest_staged_sweeps_draw_the_chained_tiles_codes() {
    let test = "gpu_rest_staged_sweeps_draw_the_chained_tiles_codes";
    let Some((backend, name)) = super::gpu_tiles_tests::host_adapter(test) else {
        return;
    };
    assert!(super::gpu_plan::install_output_encoding());
    let window = crate::adapters::open(&backend, &name)
        .unwrap_or_else(|unopened| panic!("{test}: the surface's device: {unopened:?}"));
    let mut surface = luxforge_gpu::headless::HeadlessSurface::new(&window.device, &window.queue);
    let bounds = luxforge_core::ProxyBounds {
        width: 160,
        height: 120,
    };
    let mut version = 0;
    for (index, format) in [BoundaryFormat::Half, BoundaryFormat::Float]
        .into_iter()
        .enumerate()
    {
        let photograph = source(format);
        let gpu = super::gpu_tiles_tests::gpu_source(index as u64 + 1, &photograph);
        for (family, recipe) in staged_families() {
            let masked = match family {
                "Presence, a masked Presence, then Detail" => 1,
                "Presence, two masked layers with Basic between, then Detail" => 2,
                _ => 0,
            };
            let evaluation = committed(photograph.clone(), recipe);
            for side in [48, 96] {
                let what = format!("{format:?} {family} at {side} px");
                let tiles =
                    luxforge_core::qualification::rest_tiles(&evaluation, bounds, side).unwrap();
                let GpuStaging::Staged(planned) = &tiles.staging else {
                    panic!("{what}: {:?}", tiles.staging);
                };
                assert_eq!(
                    planned
                        .sweeps
                        .iter()
                        .filter(|sweep| sweep.carries.is_some())
                        .count(),
                    masked,
                    "{what}: a masked sweep draws only its mask's part"
                );
                version += 1;
                let staged = super::gpu_preview::rest_now(&gpu, &tiles, version).unwrap();
                assert!(staged.stages.is_some(), "{what}");
                for reduction in [staged.reduction.clone(), Some(at_full_size(&tiles))] {
                    let mut drawn = Vec::new();
                    for stages in [staged.stages.clone(), None] {
                        version += 1;
                        let rest = luxforge_gpu::GpuRest {
                            version,
                            stages,
                            reduction: reduction.clone(),
                            ..staged.clone()
                        };
                        let picture = surface
                            .rest(&gpu, &rest)
                            .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
                        drawn.push(picture);
                    }
                    let [staged_picture, chained] = &drawn[..] else {
                        unreachable!()
                    };
                    assert_eq!(
                        staged_picture.figures.sweeps,
                        planned.sweeps.len() as u32,
                        "{what}: drawn in its sweeps"
                    );
                    assert_eq!(chained.figures.sweeps, 0, "{what}: chained");
                    let differing = staged_picture
                        .codes
                        .iter()
                        .zip(&chained.codes)
                        .filter(|(a, b)| a != b)
                        .count();
                    assert_eq!(
                        (staged_picture.codes.len(), differing),
                        (chained.codes.len(), 0),
                        "{what}: the staged codes are the chained ones"
                    );
                    assert_eq!(staged_picture.counts, chained.counts, "{what}: the counts");
                }
                eprintln!(
                    "{test}: {what}: {} sweeps, {} staged tiles against {} chained, byte for byte",
                    planned.sweeps.len(),
                    planned
                        .sweeps
                        .iter()
                        .map(|sweep| sweep.tiles.len())
                        .sum::<usize>(),
                    tiles.tiles.len()
                );
            }
        }
    }
}

/// A picture at rest whose stack differs from the one before only after its last sweep's first
/// operation — here a vignette added, then changed — draws that sweep alone, from the stage texture
/// the one before left: the codes and counts of the same picture drawn whole. One whose stack
/// differs before it, or whose source is another, is drawn whole again; and a plan the budget has
/// no room for beside the kept texture takes its room.
#[test]
#[slow]
fn gpu_rest_a_late_edit_draws_the_last_sweep_alone() {
    let test = "gpu_rest_a_late_edit_draws_the_last_sweep_alone";
    let Some((backend, name)) = super::gpu_tiles_tests::host_adapter(test) else {
        return;
    };
    assert!(super::gpu_plan::install_output_encoding());
    let window = crate::adapters::open(&backend, &name)
        .unwrap_or_else(|unopened| panic!("{test}: the surface's device: {unopened:?}"));
    let mut surface = luxforge_gpu::headless::HeadlessSurface::new(&window.device, &window.queue);
    let bounds = luxforge_core::ProxyBounds {
        width: 160,
        height: 120,
    };
    let mut version = 0;
    for (index, format) in [BoundaryFormat::Half, BoundaryFormat::Float]
        .into_iter()
        .enumerate()
    {
        let photograph = source(format);
        let source_version = index as u64 * 2 + 1;
        let gpu = super::gpu_tiles_tests::gpu_source(source_version, &photograph);
        let other = super::gpu_tiles_tests::gpu_source(source_version + 1, &photograph);
        for (family, recipe) in staged_families() {
            let what = format!("{format:?} {family}");
            let with = |first: Option<Layer>, vignette: Option<f64>| {
                let mut recipe = recipe.clone();
                recipe.layers.splice(1..1, first);
                recipe.layers.extend(vignette.map(|amount| {
                    Layer::new(luxforge_core::VIGNETTE_EFFECT, json!({"amount": amount}))
                }));
                let evaluation = committed(photograph.clone(), recipe);
                luxforge_core::qualification::rest_tiles(&evaluation, bounds, 96).unwrap()
            };
            let mut draw = |surface: &mut luxforge_gpu::headless::HeadlessSurface,
                            gpu: &luxforge_gpu::GpuSource,
                            tiles: &luxforge_core::RestTiles,
                            whole: bool| {
                version += 1;
                if whole {
                    surface.forget_kept_stage();
                }
                let rest = super::gpu_preview::rest_now(gpu, tiles, version).unwrap();
                surface
                    .rest(gpu, &rest)
                    .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"))
            };
            let early = Layer::new(
                luxforge_core::CURVE_EFFECT,
                json!({"luminance": [[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]}),
            );
            let _ = draw(&mut surface, &gpu, &with(None, None), true);
            for vignette in [Some(-40.0), Some(30.0), None] {
                let tiles = with(None, vignette);
                let resumed = draw(&mut surface, &gpu, &tiles, false);
                assert!(resumed.figures.resumed, "{what}: {vignette:?} resumes");
                assert_eq!(resumed.figures.sweeps, 1, "{what}: its last sweep");
                let whole = draw(&mut surface, &gpu, &tiles, true);
                assert!(!whole.figures.resumed && whole.figures.sweeps > 1, "{what}");
                assert!(
                    resumed.codes == whole.codes,
                    "{what}: {vignette:?} resumed is another picture"
                );
                assert_eq!(resumed.counts, whole.counts, "{what}: the counts");
            }
            let early = with(Some(early), None);
            let drawn = draw(&mut surface, &gpu, &early, false);
            assert!(!drawn.figures.resumed, "{what}: an edit before it");
            assert!(
                drawn.codes == draw(&mut surface, &gpu, &early, true).codes,
                "{what}"
            );
            assert!(
                !draw(&mut surface, &other, &early, false).figures.resumed,
                "{what}: another source"
            );
            // The kept texture is charged, and goes when a plan needs its room: half of it short of
            // the least the plan draws in without it. That least moves a little from draw to draw,
            // with how soon the driver is done with buffers the draw outgrows.
            let tiles = with(None, None);
            let plan = super::gpu_preview::rest_now(&other, &tiles, 0)
                .unwrap()
                .tiles[0]
                .clone();
            let kept = surface.preview_bytes();
            let _ = surface.draw(&other, &plan);
            // At least: the lights kept beside it are charged too.
            assert!(
                surface.preview_bytes() >= kept,
                "{what}: a plan it leaves room keeps it"
            );
            let kept = surface.preview_bytes();
            surface.forget_kept_stage();
            let texture = kept.saturating_sub(surface.preview_bytes());
            assert!(texture > 0, "{what}: the kept texture is charged");
            let mut draws_in = |free: u64| {
                surface.leave_budget(Some(free));
                let drawn = surface.draw(&other, &plan);
                surface.leave_budget(None);
                drawn.is_ok()
            };
            let (mut short, mut room) = (0, 1 << 24);
            assert!(draws_in(room), "{what}");
            while room - short > 1 {
                let middle = (room + short) / 2;
                if draws_in(middle) {
                    room = middle;
                } else {
                    short = middle;
                }
            }
            let _ = draw(&mut surface, &other, &tiles, false);
            let kept = surface.preview_bytes();
            let free = short
                .checked_sub(texture / 2)
                .expect("a plan larger than half the kept texture");
            surface.leave_budget(Some(free));
            surface
                .draw(&other, &plan)
                .unwrap_or_else(|fallback| panic!("{what}: in the kept room: {fallback:?}"));
            surface.leave_budget(None);
            assert!(surface.preview_bytes() < kept, "{what}: the room it took");
        }
    }
}

/// `evaluation`'s picture at rest as the editor plans it at Fit, drawn by `surface` in staged
/// sweeps and chained: the reason they differ, `None` when they draw the same codes and counts or
/// the stack is chained. Prints what each drawing's tiles did.
fn staged_against_chained(
    what: &str,
    surface: &mut luxforge_gpu::headless::HeadlessSurface,
    gpu: &luxforge_gpu::GpuSource,
    evaluation: &Evaluation,
    version: &mut u64,
) -> Option<String> {
    let tiles = planned_tiles(evaluation);
    let GpuStaging::Staged(planned) = &tiles.staging else {
        eprintln!("{what}: chained, {:?}", tiles.staging);
        return None;
    };
    print_sweeps(what, planned);
    eprintln!("  {what}: share {:?}", tiles.share);
    // What the planner says each drawing's tiles carry: their windows, and those times the links
    // each runs, a spatial operation's link and its colour operations after it.
    let staged_windows: u64 = planned
        .sweeps
        .iter()
        .flat_map(|sweep| sweep.tiles.iter().map(|tile| tile.window.pixels()))
        .sum();
    let staged_links: u64 = planned
        .sweeps
        .iter()
        .map(|sweep| {
            sweep
                .tiles
                .iter()
                .map(|tile| tile.window.pixels())
                .sum::<u64>()
                * sweep.spatial.len() as u64
        })
        .sum();
    let chained_windows: u64 = tiles.tiles.iter().map(|tile| tile.window.pixels()).sum();
    eprintln!(
        "  {what}, planned: staged {} tiles, {:.1} MP of windows, {:.1} MP·links; chained {} \
         tiles, {:.1} MP of windows, {:.1} MP·links",
        planned
            .sweeps
            .iter()
            .map(|sweep| sweep.tiles.len())
            .sum::<usize>(),
        staged_windows as f64 / 1e6,
        staged_links as f64 / 1e6,
        tiles.tiles.len(),
        chained_windows as f64 / 1e6,
        (chained_windows * tiles.plan.spatial.len() as u64) as f64 / 1e6
    );
    *version += 1;
    let staged = super::gpu_preview::rest_now(gpu, &tiles, *version).unwrap();
    let mut drawn = Vec::new();
    for stages in [staged.stages.clone(), None] {
        *version += 1;
        let rest = luxforge_gpu::GpuRest {
            version: *version,
            stages,
            ..staged.clone()
        };
        let picture = surface
            .rest(gpu, &rest)
            .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
        let figures = picture.figures;
        let evaluation = figures.evaluation;
        eprintln!(
            "  {what}, {}: {} tiles, {} refits, {:.1} MP of windows, {} links run, {:.1} MP·links, \
             {} spatial passes, {} lights encoded, {} restored, {} retirement waits, {} frames",
            match figures.sweeps {
                0 => "chained".to_owned(),
                sweeps => format!("{sweeps} sweeps"),
            },
            figures.tiles,
            evaluation.refits,
            evaluation.window_texels as f64 / 1e6,
            evaluation.links_run,
            evaluation.link_texels as f64 / 1e6,
            evaluation.spatial_passes,
            evaluation.lights_encoded,
            evaluation.lights_restored,
            figures.retirement_waits,
            picture.frames
        );
        drawn.push(picture);
    }
    let [staged, chained] = &drawn[..] else {
        unreachable!()
    };
    if staged.figures.sweeps != planned.sweeps.len() as u32 {
        return Some(format!("{what}: drawn chained, its stage textures refused"));
    }
    let differing = staged
        .codes
        .iter()
        .zip(&chained.codes)
        .filter(|(a, b)| a != b)
        .count();
    (differing > 0 || staged.counts != chained.counts).then(|| {
        format!(
            "{what}: {differing} of {} view pixels differ; counts equal {}",
            chained.codes.len(),
            staged.counts == chained.counts
        )
    })
}

/// The Air 2S's masked stack — Detail, a global Presence and three masked Presence layers, before
/// its lens profile — drawn in its four staged sweeps and chained, at Fit as the editor plans it:
/// the same codes and counts. Prints what each drawing's tiles did. `LUXFORGE_GPU_CORPUS_SOURCES`
/// names another RAW of the manifest in the Air 2S's place.
/// `LUXFORGE_RAW_MANIFEST=MANIFEST cargo test --release -p luxforge-app
/// gpu_rest_the_air_2s_masked_stack_staged_is_chained -- --ignored --nocapture`.
#[test]
#[ignore = "the corpus RAWs: set LUXFORGE_RAW_MANIFEST to the private RAW manifest"]
fn gpu_rest_the_air_2s_masked_stack_staged_is_chained() {
    use super::gpu_qualification::{Opened, corpus_sources};
    let test = "gpu_rest_the_air_2s_masked_stack_staged_is_chained";
    let Some((backend, name)) = super::gpu_tiles_tests::host_adapter(test) else {
        return;
    };
    assert!(super::gpu_plan::install_output_encoding());
    let window = crate::adapters::open(&backend, &name).unwrap();
    let mut surface = luxforge_gpu::headless::HeadlessSurface::new(&window.device, &window.queue);
    let read = |path: std::path::PathBuf| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let manifest = read(
        std::env::var("LUXFORGE_RAW_MANIFEST")
            .expect("a manifest")
            .into(),
    );
    let corpus = read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/preview/corpus.json"),
    );
    let found = corpus_sources(
        &corpus,
        std::path::Path::new("/nonexistent"),
        Some(&manifest),
    );
    let source = found
        .iter()
        .find(|source| {
            source.id
                == std::env::var("LUXFORGE_GPU_CORPUS_SOURCES")
                    .unwrap_or_else(|_| "raw-air2s".into())
        })
        .expect("the Air 2S");
    let dir = luxforge_testbase::paths::temp_dir("gpu-rest-masked");
    let opened = Opened::new(source, &[], &dir.join("air2s.sqlite")).expect("the RAW opened");
    let job = super::tasks::ready_preview_job(
        &opened.owner,
        luxforge_core::PreviewRequest::new(opened.client, opened.asset.clone()),
    )
    .expect("a job");
    // The measured masked stack, before the lens profile the Air 2S opens with.
    let (_, _, masked) = measured_stacks().swap_remove(1);
    let mut recipe = job.evaluation.recipe().clone();
    let geometry = recipe
        .layers
        .iter()
        .position(|layer| layer.effect_id.contains("lens"))
        .unwrap_or(recipe.layers.len());
    recipe.layers.splice(geometry..geometry, masked.layers);
    recipe.masks.extend(masked.masks);
    let evaluation = committed(job.evaluation.source().clone(), recipe);
    let gpu = super::gpu_preview::gpu_source_of(1, evaluation.source()).expect("a GPU source");
    let mut version = 0;
    let failure = staged_against_chained(
        "the Air 2S masked stack",
        &mut surface,
        &gpu,
        &evaluation,
        &mut version,
    );
    assert!(failure.is_none(), "{failure:?}");
}

/// An indication, not a timing claim: the 60 MP RAW drag stack's picture at rest drawn by the
/// photo surface's own drawing on this host's device as the editor plans it — a light sweep of
/// Detail with no stage texture, then the chained tiles — and, with the side named so the stage
/// texture is planned, in staged sweeps where the surface's budget holds them; beside the reference
/// renderer's whole frame. Prints each one's wall time and its tiles' summed GPU spans
/// (`RestFigures::gpu_us`), one run each on a possibly shared host.
#[test]
#[ignore = "an indication on this host's device; run on demand"]
fn gpu_rest_the_60_mp_raw_drag_stacks_light_indication() {
    let test = "gpu_rest_the_60_mp_raw_drag_stacks_light_indication";
    let Some((backend, name)) = super::gpu_tiles_tests::host_adapter(test) else {
        return;
    };
    assert!(super::gpu_plan::install_output_encoding());
    let window = crate::adapters::open(&backend, &name)
        .unwrap_or_else(|unopened| panic!("{test}: the surface's device: {unopened:?}"));
    let (_, _, recipe) = measured_stacks().swap_remove(0);
    let (width, height) = (9_504u32, 6_336u32);
    let mut planes = Vec::with_capacity(3 * (width * height) as usize);
    for channel in 0..3u32 {
        for y in 0..height {
            for x in 0..width {
                let wave = ((x as f32) * 0.013 + (y as f32) * 0.007 + channel as f32).sin();
                planes.push(0.2 + 0.15 * wave + ((x * 7 + y * 3) % 11) as f32 / 120.0);
            }
        }
    }
    let source = PreviewSource::Raw {
        image: LinearImage::new(width, height, planes).expect("finite planes"),
        settings: LinearSettings::default(),
    };
    let evaluation = committed(source.clone(), recipe.clone());
    let gpu = super::gpu_tiles_tests::gpu_source(1, &source);
    let editor = planned_tiles(&evaluation);
    let staged = luxforge_core::qualification::rest_tiles(
        &evaluation,
        super::gpu_qualification::fit_bounds(),
        1024,
    )
    .expect("tiles");
    for (what, tiles) in [
        ("as the editor plans it", editor),
        ("staged at 1024 px", staged),
    ] {
        let rest = super::gpu_preview::rest_now(&gpu, &tiles, 7).unwrap();
        let mut surface =
            luxforge_gpu::headless::HeadlessSurface::new(&window.device, &window.queue);
        // Warm: compiles and the source's upload; then the timed draw on the same surface, every
        // kept light let go so it is computed again.
        let _ = surface.rest(&gpu, &rest);
        surface.forget_lights();
        let rest = super::gpu_preview::rest_now(&gpu, &tiles, 8).unwrap();
        let started = std::time::Instant::now();
        let drawn = surface.rest(&gpu, &rest);
        let wall = started.elapsed();
        match drawn {
            Ok(drawn) => eprintln!(
                "{test}: {what}: {} light sweep tile(s) and {} chained, {} staged sweeps, {} \
                 tiles; wall {:.2} s over {} frames, tiles' GPU spans {:.2} s",
                tiles
                    .light_sweeps
                    .iter()
                    .map(|sweep| sweep.tiles.len())
                    .sum::<usize>(),
                tiles.tiles.len(),
                drawn.figures.sweeps,
                drawn.figures.tiles,
                wall.as_secs_f64(),
                drawn.frames,
                drawn.figures.gpu_us as f64 / 1e6
            ),
            Err(fallback) => eprintln!("{test}: {what}: not drawn on the surface: {fallback:?}"),
        }
    }
    let registry = ModuleRegistry::builtin();
    let PreviewSource::Raw { image, settings } = &source else {
        unreachable!()
    };
    let started = std::time::Instant::now();
    render(
        &registry,
        luxforge_core::RenderSource::Linear {
            image,
            settings: *settings,
        },
        &recipe,
        RenderOptions::exact(&Cancel::never()),
        &RenderContext::new(),
    )
    .and_then(|rendered| rendered.frame(SnapshotId::new()))
    .expect("the reference frame");
    eprintln!(
        "{test}: the reference renderer's whole frame: {:.2} s",
        started.elapsed().as_secs_f64()
    );
}
