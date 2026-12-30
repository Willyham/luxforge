//! The desktop's GPU tile worker (`app::gpu_tiles`) on this host's adapter, headless: its reads
//! and its streams against the photo surface's own drawing (`HeadlessSurface`) on another device of
//! the same adapter, and against the reference service (`ReferenceTiles`).
//!
//! - **Reads.** Every read through the worker — of every family on both paths, of the output stage
//!   and of the stage each layer receives, as codes and as linear values — is bit for bit the
//!   pixel the photo surface draws there over the whole stage as one region at full scale, and
//!   the linear value an independent runner draws there, the worker's scratch planes starting
//!   from NaN. Against the reference service the same stages, read at the cells of a 9 × 9 grid,
//!   are within their class's display limit. A neutral pick's 25 points draw one tile, a seed is
//!   the code of the sample input, and the worker keeps nothing of a call's stack once answered.
//! - **The reference, by name.** A read of a stack the GPU cannot plan, a launch that refused the
//!   GPU, an adapter the host does not offer and a lost device are answered by the reference,
//!   naming why, and a stream of them is refused or ended naming it.
//! - **Order and bounds.** A read waits behind at most the one export tile being drawn, and not at
//!   all behind a stream whose encoder has its bands to take; a full queue refuses at once; a
//!   disconnect drops a client's waiting reads and cancels its read being answered.
//! - **Streams.** A stream's bands, stitched, are the whole stage the surface draws, bit for bit;
//!   two streams, on one device and on two, are byte-identical; a cancelled stream stops between
//!   tiles and lets go of what it held.
//! - **Resampled streams.** An output smaller than its stage, or at 16 bits, is within its class's
//!   display limit of the reference output over every pixel, in bands of a cut's rows; it lets go
//!   of its held output stage when it ends or is cancelled, ends naming `tiles-budget` when that
//!   stage and its largest cut do not fit, and an output larger than its stage is refused.
//! - **Exports.** Through a catalog owner's export lane, as the desktop's launch hands it the
//!   worker: a GPU export, decoded, is within its class's display limit of the reference export
//!   decoded, over every pixel, on generated photographs and the corpus's Presence fixture; two
//!   GPU exports, through one device and through two, are the same bytes; the original is never
//!   changed; and a launch that refused the GPU, or has not named its window's adapter yet, exports
//!   the reference's file naming why.
//!
//! A GPU test with no adapter prints that it was skipped and asserts nothing: it is not GPU
//! evidence.
use super::{
    gpu_plan::{WarpGrid, install_output_encoding, surface_plan_over},
    gpu_tiles::GpuTiles,
    gpu_tiles_tests::{families, gpu_source, host_adapter, registry as repair_registry},
    gpu_window_tests::{HEIGHT, WIDTH, source},
    tasks::call as owner_call,
    testing::{entry, fresh_stack, import_and_adopt},
};
use crate::adapters;
use luxforge_core::{
    AssetId, BASIC_EFFECT, BoundaryFormat, Cancel, ClientId, DETAIL_EFFECT, EffectStage, Error,
    Evaluation, GpuFallback, HostConfig, Layer, ModuleRegistry, OwnerHandle, PRESENCE_EFFECT,
    PreviewSource, Recipe, Region, RenderContext, SnapshotId, TilePlan, plan_read,
    plan_stream_sweeps_at,
    tiles::{
        Answered, BandStream, Depth, EXPORT_BANDS_IN_FLIGHT, MaskInputMode, OutputSpec, PixelRows,
        Pixels, ReadAnswer, ReadPixels, ReadStage, ReadValues, ReferenceTiles, TileCall,
        TileFallback, TileService, TileStatus, TileUnavailable, reference_output,
    },
};
use luxforge_gpu::{
    Derivation, GpuBoundary, GpuPlan, GpuSource, headless::HeadlessSurface,
    resample::RESAMPLE_ROWS, tiles::GPU_TILE_BUDGET, tiles::TileEnd, tiles::TilePixels,
};
use luxforge_reference::preview_error::{
    Class, Statistics, ciede2000, lab_from_srgb8, statistics_of,
};
use luxforge_test_macros::slow;
use luxforge_testbase::{Gate, HANG, paths, wait_until};
use serde_json::{Value, json};
use std::sync::{Arc, mpsc};

/// One read: the stage, the rectangle and the values asked for.
pub(super) type Read = (ReadStage, Region, ReadValues);

/// Every pixel of a stage: a read or a plan of it is the whole stage, clipped.
pub(super) const WHOLE: Region = Region {
    x0: 0,
    y0: 0,
    width: u32::MAX,
    height: u32::MAX,
};

/// The side the streams of these tests are drawn at: 24 tiles over the 360 × 240 stage, six to a
/// band, the last column and row narrower.
const SIDE: u32 = 64;

fn point(stage: ReadStage, x: u32, y: u32, values: ReadValues) -> Read {
    (
        stage,
        Region {
            x0: x,
            y0: y,
            width: 1,
            height: 1,
        },
        values,
    )
}

/// `count` client identities, which only a catalog owner hands out: one started on a scratch
/// catalog, asked, and stopped.
pub(super) fn clients(count: usize) -> Vec<ClientId> {
    let catalog = paths::temp_catalog("gpu-tiles-clients");
    let (owner, join) = OwnerHandle::start(&catalog).expect("a catalog owner");
    let clients = (0..count).map(|_| owner.register()).collect();
    owner.stop();
    join.join().expect("the owner stops");
    for path in [paths::wal(&catalog), paths::shm(&catalog), catalog] {
        let _ = std::fs::remove_file(path);
    }
    clients
}

/// `recipe` over `source`, bound as the catalog owner binds a saved entry's stack.
fn stack(source: &PreviewSource, recipe: &Recipe) -> Evaluation {
    let registry = Arc::new(repair_registry());
    let context = RenderContext::new();
    Evaluation::new(
        registry,
        context,
        source.clone(),
        entry(&AssetId::new(), 1, None),
        recipe.clone(),
        None,
    )
}

/// How layer `layer` of `recipe` receives the stage before it, as the catalog owner asks for it:
/// a colour layer inside its colour run, any other layer, and none past the stack, as the encoded
/// boundary.
fn mode(registry: &ModuleRegistry, recipe: &Recipe, layer: usize) -> MaskInputMode {
    match recipe
        .layers
        .get(layer)
        .and_then(|layer| registry.effect(&layer.effect_id))
    {
        Some((_, effect)) if effect.stage == EffectStage::Color => MaskInputMode::ColourRun,
        _ => MaskInputMode::Boundary,
    }
}

/// What one call on `service` over `stack` answers to `reads`, in order, and the thread that read
/// them.
pub(super) fn call(
    service: &dyn TileService,
    client: ClientId,
    stack: &Evaluation,
    reads: &[Read],
) -> (Vec<ReadAnswer>, String) {
    let (sender, answers) = mpsc::channel();
    let (done, finished) = mpsc::sync_channel(1);
    let (held, reads) = (stack.clone(), reads.to_vec());
    service.submit(TileCall::caller(
        client,
        Cancel::new(),
        move |tiles, cancel| {
            let mut session = tiles.session(&held, cancel);
            for (stage, rect, values) in reads {
                let _ = sender.send(session.read(stage, rect, values)?);
            }
            Ok(json!(std::thread::current().name()))
        },
        move |result| {
            let _ = done.send(result);
        },
    ));
    let thread = finished
        .recv_timeout(HANG)
        .expect("the call is answered")
        .unwrap_or_else(|error| panic!("the reads: {error:?}"));
    (
        answers.try_iter().collect(),
        thread.as_str().unwrap_or_default().to_owned(),
    )
}

/// Wait for every job queued on `service` before now to be answered, and its figures published:
/// a call that reads nothing, answered after them.
fn settle(service: &dyn TileService, client: ClientId) {
    let (done, finished) = mpsc::sync_channel(1);
    service.submit(TileCall::caller(
        client,
        Cancel::new(),
        |_, _| Ok(Value::Null),
        move |result| {
            let _ = done.send(result);
        },
    ));
    finished
        .recv_timeout(HANG)
        .expect("the call is answered")
        .expect("a call that reads nothing");
}

/// `plan` as the photo surface's plain data over its tile's window of `gpu`, a lens warp's tail
/// through its part of the whole stage's grid, as the worker converts a tile.
pub(super) fn converted(plan: &TilePlan, gpu: &GpuSource, version: u64) -> GpuPlan {
    let window = plan.tile.window;
    let boundary = GpuBoundary::derived(
        gpu,
        Derivation::Cut {
            origin: (window.x0, window.y0),
        },
        window.width,
        window.height,
        version,
    )
    .expect("a derived boundary");
    let grid = plan.warp().map(|warp| {
        let stage = warp
            .stage_grid(1.0)
            .expect("a stage grid")
            .expect("a lens warp's grid");
        WarpGrid::new(&stage.part(plan.tile.rect).expect("the tile's part"))
    });
    surface_plan_over(
        &plan.plan,
        boundary,
        (window.x0, window.y0),
        grid.as_ref(),
        Some(plan.tile.rect),
    )
    .expect("a runnable plan")
}

/// The whole of `stage` of `stack` drawn as one region at full scale by the photo surface's own
/// drawing, from the window of `gpu` the planner gives it: the plan of the stage, and its codes,
/// row by row.
fn drawn_whole(
    surface: &mut HeadlessSurface,
    gpu: &GpuSource,
    stack: &Evaluation,
    stage: ReadStage,
    version: u64,
) -> (TilePlan, Vec<[u8; 4]>) {
    let plan =
        plan_read(stack, stage, WHOLE).unwrap_or_else(|fallback| panic!("{stage:?}: {fallback:?}"));
    let codes = surface
        .tile(gpu, &converted(&plan, gpu, version))
        .unwrap_or_else(|fallback| panic!("{stage:?}: the surface's drawing: {fallback:?}"));
    (plan, codes)
}

/// A linear value's output code by the core's own thresholds: clamped to `[0, 1]`, NaN taken to
/// 0, the number of thresholds at or below it.
fn code(value: f32) -> u8 {
    let value = if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    };
    luxforge_core::colour::srgb::output_thresholds()
        .partition_point(|threshold| *threshold <= value) as u8
}

/// The full-size 8-bit output of `stack`'s output stage: today's export.
fn whole(stack: &Evaluation) -> OutputSpec {
    let identity = stack.identity().expect("the stack's identity");
    OutputSpec::full(identity.width, identity.height)
}

/// Every band of `stream` in order, stitched into its output stage's codes, each band checked to
/// start where the last ended and to be at most `side` rows.
fn stitched(stream: BandStream, side: u32) -> Vec<u8> {
    let (mut rgba, mut rows) = (Vec::new(), 0);
    for band in stream {
        let band = band.unwrap_or_else(|error| panic!("a band: {error:?}"));
        assert_eq!(band.y0, rows, "bands in order");
        assert!(band.rows <= side, "a band is one row of tiles");
        rows += band.rows;
        rgba.extend(band.into_rgba8().expect("8-bit codes"));
    }
    rgba
}

/// The first pixel two stages' codes differ at, and how many differ.
fn first_difference(width: u32, ours: &[u8], theirs: &[u8]) -> Option<String> {
    let differing: Vec<usize> = (0..ours.len() / 4)
        .filter(|index| ours[index * 4..index * 4 + 4] != theirs[index * 4..index * 4 + 4])
        .collect();
    let index = *differing.first()?;
    Some(format!(
        "{} of {} pixels differ, the first at ({}, {}): {:?} against {:?}",
        differing.len(),
        ours.len() / 4,
        index as u32 % width,
        index as u32 / width,
        &ours[index * 4..index * 4 + 4],
        &theirs[index * 4..index * 4 + 4],
    ))
}

/// A gate shut from the start.
fn shut() -> Arc<Gate> {
    let gate = Arc::new(Gate::new());
    gate.shut();
    gate
}

/// Hold `service`'s stream at the gate before its step after the one `held` holds, letting that
/// one through: the gate it is held at now.
fn next_step(service: &GpuTiles, held: &Gate) -> Arc<Gate> {
    let next = shut();
    service.hold_steps(Some(Arc::clone(&next)));
    held.open();
    wait_until("the worker held before the stream's next step", || {
        next.holding()
    });
    next
}

/// Every read of every family on both paths, of every stage a layer receives and of the output
/// stage, as codes and as linear values, at the stage's corners, its middle, two points between
/// and over a small rectangle: the codes are bit for bit those the photo surface's own drawing
/// draws over the whole stage as one region on another device of the same adapter, and the
/// linear values those an independent runner on a third device draws over that region, each as
/// the stage holds it; the worker's scratch starts from NaN, and its thread reads them.
#[test]
#[slow]
fn a_read_through_the_worker_equals_the_headless_surfaces_tile_bit_for_bit() {
    let test = "a_read_through_the_worker_equals_the_headless_surfaces_tile_bit_for_bit";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(
        install_output_encoding(),
        "the surface holds the core's output encoding"
    );
    let window = adapters::open(&backend, &name)
        .unwrap_or_else(|unopened| panic!("{test}: the surface's device: {unopened:?}"));
    let mut surface = HeadlessSurface::new(&window.device, &window.queue);
    let mut runner = crate::adapters::tile_runner(&backend, &name)
        .unwrap_or_else(|refusal| panic!("{test}: the runner: {refusal:?}"));
    let service = GpuTiles::new(Some((backend, name)), false);
    service.poison(true);
    let client = clients(1)[0];
    let registry = repair_registry();
    let mut versions = 0;
    for (format, path) in [
        (BoundaryFormat::Half, "the byte path"),
        (BoundaryFormat::Float, "the linear path"),
    ] {
        let source = source(format);
        versions += 1;
        let gpu = gpu_source(versions, &source);
        for (family, recipe) in families() {
            let what = format!("{family} on {path}");
            let stack = stack(&source, &recipe);
            let stages = (0..=recipe.layers.len())
                .map(|layer| ReadStage::Before {
                    layer,
                    mode: mode(&registry, &recipe, layer),
                })
                .chain(std::iter::once(ReadStage::Output));
            let mut compared = 0;
            for stage in stages {
                versions += 2;
                let (plan, codes) = drawn_whole(&mut surface, &gpu, &stack, stage, versions - 1);
                let held = plan.tile.window;
                let linear = match runner.run(
                    &converted(&plan, &gpu, versions),
                    &gpu,
                    [held.x0, held.y0, held.width, held.height],
                    TileEnd::Linear,
                ) {
                    Ok(TilePixels::Linear(values)) => values,
                    other => panic!("{what}, {stage:?}: the independent runner: {other:?}"),
                };
                let (width, height) = (plan.size.width, plan.size.height);
                let mut reads = Vec::new();
                for values in [ReadValues::Codes, ReadValues::Linear] {
                    for (x, y) in [
                        (0, 0),
                        (width - 1, height - 1),
                        (width / 2, height / 2),
                        (width / 3, height / 5),
                        (width * 4 / 5, height * 2 / 3),
                    ] {
                        reads.push(point(stage, x, y, values));
                    }
                    reads.push((
                        stage,
                        Region {
                            x0: width / 4,
                            y0: height / 4,
                            width: 7,
                            height: 5,
                        },
                        values,
                    ));
                }
                let (answers, thread) = call(&service, client, &stack, &reads);
                assert_eq!(thread, "luxforge-gpu-tiles", "{what}: the worker reads");
                assert_eq!(answers.len(), reads.len(), "{what}");
                for ((_, rect, values), answer) in reads.iter().zip(&answers) {
                    let at = format!("{what}, {stage:?}, {rect:?} as {values:?}");
                    assert_eq!(answer.answered, Answered::gpu(), "{at}");
                    assert_eq!((answer.stage, answer.rect), (plan.size, *rect), "{at}");
                    for y in rect.y0..rect.y1() {
                        for x in rect.x0..rect.x1() {
                            let index = (y * width + x) as usize;
                            match values {
                                ReadValues::Codes => assert_eq!(
                                    answer.code(x, y),
                                    Some(codes[index]),
                                    "{at}, ({x}, {y}): the surface's code"
                                ),
                                ReadValues::Linear => {
                                    let ReadPixels::Linear(drawn) =
                                        plan.answer(ReadValues::Linear, [linear[index]])
                                    else {
                                        panic!("{at}: linear values answer linear values");
                                    };
                                    assert_eq!(
                                        answer.linear(x, y).map(|value| value.map(f32::to_bits)),
                                        Some(drawn[0].map(f32::to_bits)),
                                        "{at}, ({x}, {y}): the runner's linear value"
                                    );
                                }
                            }
                            compared += 1;
                        }
                    }
                }
            }
            eprintln!(
                "{test}: {what}: {compared} pixels read through the worker over {} stages, bit for \
                 bit the surface's codes and the runner's linear values",
                recipe.layers.len() + 2
            );
        }
    }
    eprintln!("{test}: the worker's figures {:?}", service.figures());
}

/// The output stage and the stage the last layer receives, read through the worker and through
/// the reference service at the cells of a 9 × 9 grid, for every family on both paths: within
/// the family's class's display limit — mean ΔE00, p99 and the signed mean ΔL\*, a worst block
/// having no meaning over scattered points — with each figure printed. The worker reads each
/// stage whole, once, and its cells are taken from that read: that a point read through the
/// worker is the whole stage's code there, bit for bit, is
/// [`a_read_through_the_worker_equals_the_headless_surfaces_tile_bit_for_bit`]'s.
#[test]
#[slow]
fn a_read_is_within_the_display_limit_of_the_reference_service() {
    let test = "a_read_is_within_the_display_limit_of_the_reference_service";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    let reference = ReferenceTiles::new();
    let client = clients(1)[0];
    let registry = repair_registry();
    for (format, path) in [
        (BoundaryFormat::Half, "the byte path"),
        (BoundaryFormat::Float, "the linear path"),
    ] {
        let source = source(format);
        for (family, recipe) in families() {
            let class = if family.contains("Presence")
                || family.contains("Detail")
                || family.contains("Heal")
            {
                Class::Spatial
            } else {
                Class::Pointwise
            };
            let limits = class.limits();
            let stack = stack(&source, &recipe);
            let last = recipe.layers.len() - 1;
            for stage in [
                ReadStage::Output,
                ReadStage::Before {
                    layer: last,
                    mode: mode(&registry, &recipe, last),
                },
            ] {
                let size = plan_read(&stack, stage, WHOLE).expect("a plan").size;
                let reads: Vec<Read> = (0..9)
                    .flat_map(|row| (0..9).map(move |column| (row, column)))
                    .map(|(row, column)| {
                        point(
                            stage,
                            (2 * column + 1) * size.width / 18,
                            (2 * row + 1) * size.height / 18,
                            ReadValues::Codes,
                        )
                    })
                    .collect();
                let (whole, _) = call(
                    &service,
                    client,
                    &stack,
                    &[(stage, WHOLE, ReadValues::Codes)],
                );
                let gpu = &whole[0];
                assert_eq!(gpu.answered, Answered::gpu(), "{family} on {path}");
                let (cpu, _) = call(&reference, client, &stack, &reads);
                let (mut delta_e, mut delta_l) = (Vec::new(), Vec::new());
                for ((_, rect, _), cpu) in reads.iter().zip(&cpu) {
                    let (ours, theirs) = (
                        gpu.code(rect.x0, rect.y0).expect("the GPU's code"),
                        cpu.code(rect.x0, rect.y0).expect("the reference's code"),
                    );
                    let ours = lab_from_srgb8([ours[0], ours[1], ours[2]]);
                    let theirs = lab_from_srgb8([theirs[0], theirs[1], theirs[2]]);
                    delta_e.push(ciede2000(theirs, ours));
                    delta_l.push(ours[0] - theirs[0]);
                }
                let figures =
                    statistics_of(reads.len(), 1, &delta_e, &delta_l).expect("the statistics");
                eprintln!(
                    "{test}: {family} on {path}, {stage:?}: {} samples, mean ΔE00 {:.4}, p99 \
                     {:.3}, signed mean ΔL* {:+.4}, max {:.3}, against the {} limits {} / {} / {}",
                    figures.pixels,
                    figures.mean,
                    figures.p99,
                    figures.mean_delta_l,
                    figures.max,
                    class.name(),
                    limits.mean,
                    limits.p99,
                    limits.mean_delta_l,
                );
                assert!(
                    figures.mean <= limits.mean
                        && figures.p99 <= limits.p99
                        && figures.mean_delta_l.abs() <= limits.mean_delta_l,
                    "{family} on {path}, {stage:?}: {figures:?} past the {} limits",
                    class.name()
                );
            }
        }
    }
    reference.stop();
}

/// The neutral picker's patch, the 25 points of a 5 × 5 square read one at a time from its corner
/// before Basic, behind Detail, through one call: one tile drawn, its points the patch one
/// rectangle read answers; and once the call is answered the worker holds nothing of its stack,
/// not even the window of its source the runner kept.
#[test]
fn a_picks_25_points_render_one_window() {
    let test = "a_picks_25_points_render_one_window";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    let client = clients(1)[0];
    let registry = repair_registry();
    let recipe = Recipe {
        layers: vec![
            Layer::new(
                DETAIL_EFFECT,
                json!({"sharpening": 60.0, "luminance": 30.0}),
            ),
            Layer::new(BASIC_EFFECT, json!({"exposure": 0.3, "contrast": 15.0})),
            Layer::new(PRESENCE_EFFECT, json!({"clarity": 30.0, "dehaze": 15.0})),
        ],
        ..Recipe::default()
    };
    let stage = ReadStage::Before {
        layer: 1,
        mode: mode(&registry, &recipe, 1),
    };
    let (cx, cy) = (WIDTH / 2, HEIGHT / 3);
    let points: Vec<Read> = (cy - 2..=cy + 2)
        .flat_map(|y| (cx - 2..=cx + 2).map(move |x| point(stage, x, y, ReadValues::Codes)))
        .collect();
    let patch = Region {
        x0: cx - 2,
        y0: cy - 2,
        width: 5,
        height: 5,
    };
    for (format, path) in [
        (BoundaryFormat::Half, "the byte path"),
        (BoundaryFormat::Float, "the linear path"),
    ] {
        let stack = stack(&source(format), &recipe);
        settle(&service, client);
        let before = service.figures();
        let (answers, _) = call(&service, client, &stack, &points);
        settle(&service, client);
        let after = service.figures();
        assert_eq!(
            after.tiles - before.tiles,
            1,
            "{path}: one tile for 25 points"
        );
        assert_eq!(
            after.reads - before.reads,
            25,
            "{path}: every point the GPU's"
        );
        // The tile's times, its own and added to the runner's total, as evidence records them.
        assert!(
            after.last.encode_us + after.last.wait_us > 0,
            "{path}: {:?}",
            after.last
        );
        assert_eq!(
            after.total.wait_us - before.total.wait_us,
            after.last.wait_us,
            "{path}: the tile's wait summed"
        );
        let record = after.record();
        assert!(
            record["last_tile"]["wait_ms"].is_f64() && record["tiles_total"]["read_ms"].is_f64(),
            "{path}: {record}"
        );
        let (whole, _) = call(
            &service,
            client,
            &stack,
            &[(stage, patch, ReadValues::Codes)],
        );
        for ((_, rect, _), answer) in points.iter().zip(&answers) {
            assert_eq!(answer.answered, Answered::gpu(), "{path}");
            assert_eq!(
                answer.code(rect.x0, rect.y0),
                whole[0].code(rect.x0, rect.y0),
                "{path}: ({}, {})",
                rect.x0,
                rect.y0
            );
        }
        eprintln!("{test}: {path}: 25 points before Basic behind Detail, one tile: {after:?}");
    }

    // A stack over pixels nothing else holds: once its call is answered, the worker has let go of
    // its evaluation, its source and the window of it the runner kept.
    let (fresh, held) = fresh_stack(&stack(&source(BoundaryFormat::Half), &recipe));
    call(&service, client, &fresh, &points);
    drop(fresh);
    settle(&service, client);
    assert!(
        held.upgrade().is_none(),
        "the worker keeps nothing of an answered call's stack"
    );
    assert_eq!(
        service.figures().in_use,
        0,
        "the runner's window went with the call"
    );
}

/// A colour-limited stroke's seed reads the codes of the stage its masked layer receives, and
/// `mask.sample-input` the linear values of that stage, each in a call of its own: every seed is
/// the core quantizer's code of the sample input there, for every masked layer of every family on
/// both paths.
#[test]
#[slow]
fn a_seed_is_the_code_of_the_sample_input() {
    let test = "a_seed_is_the_code_of_the_sample_input";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    let client = clients(1)[0];
    let registry = repair_registry();
    let mut seeds = 0;
    for format in [BoundaryFormat::Half, BoundaryFormat::Float] {
        let source = source(format);
        for (family, recipe) in families() {
            let stack = stack(&source, &recipe);
            for (layer, _) in recipe
                .layers
                .iter()
                .enumerate()
                .filter(|(_, layer)| layer.mask.is_some())
            {
                let stage = ReadStage::Before {
                    layer,
                    mode: mode(&registry, &recipe, layer),
                };
                let at = [(17, 23), (WIDTH / 2, HEIGHT / 2), (WIDTH - 9, HEIGHT - 4)];
                let read = |values| -> Vec<Read> {
                    at.iter()
                        .map(|&(x, y)| point(stage, x, y, values))
                        .collect()
                };
                let (codes, _) = call(&service, client, &stack, &read(ReadValues::Codes));
                let (inputs, _) = call(&service, client, &stack, &read(ReadValues::Linear));
                for ((x, y), (seed, input)) in at.into_iter().zip(codes.iter().zip(&inputs)) {
                    let what = format!("{family} on {format:?}, before layer {layer}, ({x}, {y})");
                    assert_eq!(seed.answered, Answered::gpu(), "{what}");
                    assert_eq!(input.answered, Answered::gpu(), "{what}");
                    let value = input.linear(x, y).expect("the sample input");
                    assert_eq!(
                        seed.code(x, y),
                        Some([code(value[0]), code(value[1]), code(value[2]), 255]),
                        "{what}: the seed is the code of the sample input {value:?}"
                    );
                    seeds += 1;
                }
            }
        }
    }
    assert!(seeds > 0, "masked layers were read");
    eprintln!("{test}: {seeds} seeds, each the code of its sample input");
}

/// What the GPU cannot draw is answered by the reference, naming why, with the reference's own
/// pixels: a stack holding a colour layer with no GPU program, each read of its
/// call after the first included, and its stream refused at once, while the same stack without it,
/// Dehaze's light and all, the GPU draws; a launch that refused the GPU, which opens nothing; an
/// adapter the host does not offer by that name, which the status then names; and a desktop that
/// named no adapter.
#[test]
#[slow]
fn a_plan_the_gpu_cannot_run_is_answered_by_the_reference_naming_why() {
    let test = "a_plan_the_gpu_cannot_run_is_answered_by_the_reference_naming_why";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let client = clients(1)[0];
    let source = source(BoundaryFormat::Half);
    let (_, recipe) = families()
        .into_iter()
        .find(|(family, _)| *family == "Presence")
        .expect("the Presence family");
    let reference = ReferenceTiles::new();
    // A colour layer with no GPU program before Presence. The read of the stage before that
    // layer, which the GPU could draw, is the reference's too: what remains of a call after a read
    // the GPU cannot draw is the reference's.
    let mut unprogrammed = recipe.clone();
    unprogrammed.layers.insert(
        0,
        Layer::new(
            super::gpu_notice_tests::UNPROGRAMMED_EFFECT,
            serde_json::json!({}),
        ),
    );
    let unlit = Evaluation::new(
        super::gpu_notice_tests::UnprogrammedModule::registry(),
        RenderContext::new(),
        source.clone(),
        entry(&AssetId::new(), 1, None),
        unprogrammed,
        None,
    );
    let reads = [
        point(ReadStage::Output, 40, 30, ReadValues::Codes),
        point(
            ReadStage::Before {
                layer: 0,
                mode: MaskInputMode::Boundary,
            },
            40,
            30,
            ReadValues::Codes,
        ),
    ];
    let service = GpuTiles::new(Some((backend.clone(), name.clone())), false);
    let why = TileFallback::Plan(GpuFallback::NoProgram {
        layer: 0,
        unit: "unprogrammed".into(),
    });
    assert_eq!(
        service.stream(&unlit, whole(&unlit), &Cancel::new()).err(),
        Some(why.clone()),
        "a stream of it is refused at once"
    );
    let (answers, _) = call(&service, client, &unlit, &reads);
    let (expected, _) = call(&reference, client, &unlit, &reads);
    for (answer, expected) in answers.iter().zip(&expected) {
        assert_eq!(answer.answered, Answered::reference(Some(why.clone())));
        assert_eq!(answer.pixels, expected.pixels, "the reference's own pixels");
    }
    assert_eq!(service.status(), TileStatus::Gpu, "the runner itself draws");
    // Without it the GPU draws the stack, Presence's Dehaze light computed by the runner.
    let held = stack(&source, &recipe);
    assert!(
        recipe.layers[0].payload["dehaze"]
            .as_f64()
            .is_some_and(|dehaze| dehaze != 0.0),
        "the Presence family reads a light"
    );
    let (answers, _) = call(&service, client, &held, &reads);
    assert!(
        answers
            .iter()
            .all(|answer| answer.answered == Answered::gpu()),
        "the GPU draws a stack that reads a light"
    );
    let (expected, _) = call(&reference, client, &held, &reads);

    // A launch that refused the GPU opens nothing, and says so.
    let refused = GpuTiles::new(Some((backend.clone(), name.clone())), true);
    let refusal = TileFallback::Unavailable(TileUnavailable::Refused);
    assert_eq!(
        refused.status(),
        TileStatus::Reference(Some(refusal.clone()))
    );
    let (answers, _) = call(&refused, client, &held, &reads[..1]);
    assert_eq!(
        answers[0].answered,
        Answered::reference(Some(refusal.clone()))
    );
    assert_eq!(answers[0].pixels, expected[0].pixels);
    assert_eq!(
        refused.stream(&held, whole(&held), &Cancel::new()).err(),
        Some(refusal)
    );
    settle(&refused, client);
    assert_eq!(refused.figures().adapter, None, "nothing was opened");

    // An adapter the host does not offer by that name is refused by name, never replaced.
    let mismatched = GpuTiles::new(Some((backend, "an adapter no host offers".into())), false);
    assert_eq!(
        mismatched.status(),
        TileStatus::Gpu,
        "not known until a call opens the runner"
    );
    let (answers, _) = call(&mismatched, client, &held, &reads[..1]);
    let mismatch = TileFallback::Unavailable(TileUnavailable::AdapterMismatch);
    assert_eq!(
        answers[0].answered,
        Answered::reference(Some(mismatch.clone()))
    );
    assert_eq!(answers[0].pixels, expected[0].pixels);
    assert_eq!(mismatched.status(), TileStatus::Reference(Some(mismatch)));
    settle(&mismatched, client);
    let figures = mismatched.figures();
    assert!(
        figures
            .refusal
            .as_deref()
            .is_some_and(|refusal| refusal.contains("an adapter no host offers")),
        "the refusal names the adapter asked for: {figures:?}"
    );

    // A desktop that named no adapter.
    assert_eq!(
        GpuTiles::new(None, false).status(),
        TileStatus::Reference(Some(TileFallback::Unavailable(TileUnavailable::NoAdapter)))
    );
    reference.stop();
}

/// A read submitted while the worker is held before an export's step is answered once that step
/// is taken, before the next: the stream has at most one tile in flight then, so the read waits
/// behind at most that tile and the one the step read back; a stream whose two bands its encoder
/// has not taken draws nothing more and holds no tile in flight, and a read then waits behind no
/// tile at all; and once the encoder takes a band, the stream draws on.
#[test]
#[slow]
fn an_interactive_read_waits_behind_at_most_two_export_tiles() {
    let test = "an_interactive_read_waits_behind_at_most_two_export_tiles";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = Arc::new(GpuTiles::new(Some((backend, name)), false));
    service.draw_streams_at(vec![SIDE]);
    let client = clients(1)[0];
    let (_, recipe) = families()
        .into_iter()
        .find(|(family, _)| *family == "Presence")
        .expect("the Presence family");
    let stack = stack(&source(BoundaryFormat::Half), &recipe);
    // A read whose call notes how many tiles the worker had drawn when it began answering it.
    let observed = |service: &Arc<GpuTiles>| {
        let (seen, noted) = mpsc::sync_channel(1);
        let (done, finished) = mpsc::sync_channel(1);
        let (observer, held) = (Arc::clone(service), stack.clone());
        service.submit(TileCall::caller(
            client,
            Cancel::new(),
            move |tiles, cancel| {
                let figures = observer.figures();
                let _ = seen.send((figures.tiles, figures.in_flight));
                let (stage, rect, values) = point(ReadStage::Output, 50, 60, ReadValues::Codes);
                let answer = tiles.session(&held, cancel).read(stage, rect, values)?;
                Ok(json!(answer.answered == Answered::gpu()))
            },
            move |result| {
                let _ = done.send(result);
            },
        ));
        (noted, finished)
    };

    // Held before the stream's beginning, then before its first tile.
    let begin = shut();
    service.hold_steps(Some(Arc::clone(&begin)));
    let mut bands = service
        .stream(&stack, whole(&stack), &Cancel::new())
        .expect("a stream");
    wait_until("the worker held before the stream begins", || {
        begin.holding()
    });
    let first = next_step(&service, &begin);
    let drawn = service.figures().tiles;
    let (noted, finished) = observed(&service);
    service.hold_steps(None);
    first.open();
    let (tiles, in_flight) = noted.recv_timeout(HANG).expect("the read begins");
    assert!(
        tiles <= drawn + 1 && in_flight <= 1,
        "the read waited behind the step being taken and at most one tile in flight: {tiles} \
         read back of {drawn} before, {in_flight} in flight"
    );
    assert_eq!(
        finished
            .recv_timeout(HANG)
            .expect("answered")
            .expect("read"),
        json!(true),
        "the GPU drew the read"
    );

    // The encoder takes no band: once two wait for it the stream draws nothing more.
    wait_until("two bands wait for the encoder", || {
        service.figures().bands == EXPORT_BANDS_IN_FLIGHT as u64
    });
    settle(&*service, client);
    let parked = service.figures();
    let (noted, finished) = observed(&service);
    assert_eq!(
        noted.recv_timeout(HANG).expect("the read begins"),
        (parked.tiles, 0),
        "a read waits behind no tile of a stream with no room"
    );
    finished
        .recv_timeout(HANG)
        .expect("answered")
        .expect("read");
    settle(&*service, client);
    assert_eq!(
        service.figures().bands,
        parked.bands,
        "the stream draws no band while two wait"
    );

    // The encoder takes one: the stream draws its next band.
    let band = bands.next().expect("a band").expect("the first band");
    assert_eq!(band.y0, 0);
    wait_until("a third band", || {
        service.figures().bands == EXPORT_BANDS_IN_FLIGHT as u64 + 1
    });
    eprintln!("{test}: {:?}", service.figures());
    drop(bands);
}

/// The stage of the staged streams' photograph: large enough that Presence's reach, which grows
/// with the stage, passes the sweep split, so a stack of two Presence layers is drawn in sweeps.
const STAGED: (u32, u32) = (1600, 1000);

/// The side the staged streams' sweeps are drawn at: several tiles a sweep, each sweep's last row
/// and column narrower.
const STAGED_SIDE: u32 = 384;

/// The photograph on either path at [`STAGED`]: detail at every scale, a JPEG's codes or a RAW's
/// linear planes with values past white and below black.
fn staged_source(format: BoundaryFormat) -> PreviewSource {
    let (width, height) = STAGED;
    let value = |x: u32, y: u32, channel: u32| {
        let (x, y) = (f64::from(x), f64::from(y));
        let wave = (x * 0.031 + y * 0.017 + f64::from(channel)).sin() * 0.3
            + (x * 0.0023 - y * 0.0041 * f64::from(channel + 1)).cos() * 0.15;
        (0.45 + wave + ((x * 7.0 + y * 3.0) % 11.0) / 60.0).clamp(0.0, 1.0)
    };
    match format {
        BoundaryFormat::Half => {
            let mut rgba = Vec::with_capacity((width * height * 4) as usize);
            for y in 0..height {
                for x in 0..width {
                    for channel in 0..3 {
                        rgba.push((value(x, y, channel) * 255.0).round() as u8);
                    }
                    rgba.push(255);
                }
            }
            PreviewSource::Jpeg(luxforge_core::SourceImage {
                width,
                height,
                rgba: rgba.into(),
                fingerprint: "sha256:gpu-staged".into(),
                orientation: 1,
                capture: Default::default(),
            })
        }
        BoundaryFormat::Float => {
            let mut planes = Vec::with_capacity((width * height * 3) as usize);
            for channel in 0..3 {
                for y in 0..height {
                    for x in 0..width {
                        planes.push((value(x, y, channel) * 1.4 - 0.05) as f32);
                    }
                }
            }
            PreviewSource::Raw {
                image: luxforge_core::LinearImage::new(width, height, planes).expect("an image"),
                settings: luxforge_core::LinearSettings::default(),
            }
        }
    }
}

/// The stacks a stream draws in staged sweeps at [`STAGED`]: two Presence layers, the second
/// masked by a radial, the same before a lens warp, and a third masked one after it, so the
/// second's sweep carries what its mask leaves.
fn staged_families() -> Vec<(&'static str, Recipe)> {
    use super::gpu_tiles_tests::{radial, recipe};
    let presence = |values| Layer::new(PRESENCE_EFFECT, values);
    let layers = vec![
        presence(json!({"texture": 30.0, "clarity": 60.0, "dehaze": 30.0})),
        presence(json!({"texture": 20.0, "clarity": 40.0})),
    ];
    let mut warped = layers.clone();
    warped.push(luxforge_core::qualification::lens_layer(-0.06, STAGED));
    let mut three = layers.clone();
    three.push(presence(json!({"clarity": -30.0})));
    vec![
        (
            "a masked Presence after Presence",
            recipe(layers, vec![(1, radial())]),
        ),
        (
            "the same before a lens warp",
            recipe(warped, vec![(1, radial())]),
        ),
        (
            "Presence and two masked Presences",
            recipe(three, vec![(1, radial()), (2, radial())]),
        ),
    ]
}

/// A stack whose layers together reach past the sweep split, streamed in staged sweeps — every
/// sweep before the last drawn into the runner's stage textures, the last's tiles cut from them —
/// is bit for bit the whole output stage the photo surface's own drawing draws as one chained
/// region on another device of the same adapter, on both paths, the worker's scratch starting
/// from NaN; twice on one worker it is the same bytes; and once it ends the runner holds no stage
/// texture.
#[test]
#[slow]
fn a_staged_stream_is_the_whole_stage_render_bit_for_bit() {
    let test = "a_staged_stream_is_the_whole_stage_render_bit_for_bit";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let window = adapters::open(&backend, &name)
        .unwrap_or_else(|unopened| panic!("{test}: the surface's device: {unopened:?}"));
    let mut surface = HeadlessSurface::new(&window.device, &window.queue);
    let service = GpuTiles::new(Some((backend, name)), false);
    service.poison(true);
    service.draw_streams_at(vec![STAGED_SIDE]);
    let client = clients(1)[0];
    let budget = GPU_TILE_BUDGET - super::gpu_tiles::STREAM_READ_RESERVE;
    let mut versions = 100;
    for (format, path) in [
        (BoundaryFormat::Half, "the byte path"),
        (BoundaryFormat::Float, "the linear path"),
    ] {
        let source = staged_source(format);
        versions += 1;
        let gpu = gpu_source(versions, &source);
        for (family, recipe) in staged_families() {
            let what = format!("{family} on {path}");
            let stack = stack(&source, &recipe);
            let staging = plan_stream_sweeps_at(&stack, budget, &[STAGED_SIDE])
                .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
            let Some(sweeps) = staging.sweeps() else {
                panic!("{what}: planned chained, {staging:?}");
            };
            assert_eq!(
                sweeps.sweeps.iter().any(|sweep| sweep.carries.is_some()),
                family == "Presence and two masked Presences",
                "{what}: a masked sweep draws only its mask's part"
            );
            let tiles: Vec<usize> = sweeps
                .sweeps
                .iter()
                .map(|sweep| sweep.tiles.len())
                .collect();
            versions += 1;
            let (plan, codes) =
                drawn_whole(&mut surface, &gpu, &stack, ReadStage::Output, versions);
            settle(&service, client);
            let before = service.figures();
            let stream = |service: &GpuTiles| {
                let bands = service
                    .stream(&stack, whole(&stack), &Cancel::new())
                    .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
                assert_eq!(bands.answered(), &Answered::gpu(), "{what}");
                stitched(bands, STAGED_SIDE)
            };
            let rgba = stream(&service);
            assert_eq!(rgba.len(), codes.len() * 4, "{what}: the whole stage");
            if let Some(difference) = first_difference(plan.size.width, &rgba, &codes.concat()) {
                panic!("{what}: the staged stream against the surface's region: {difference}");
            }
            assert!(stream(&service) == rgba, "{what}: twice on one device");
            settle(&service, client);
            let after = service.figures();
            assert_eq!(
                after.staged - before.staged,
                2,
                "{what}: both streams staged"
            );
            assert_eq!(
                (after.stage_bytes, after.in_use, after.in_flight),
                (0, 0, 0),
                "{what}: nothing held once it ends"
            );
            eprintln!(
                "{test}: {what}: {} x {} in {} sweeps of {tiles:?} tiles, bit for bit the \
                 surface's chained region; peak {} B",
                plan.size.width,
                plan.size.height,
                sweeps.sweeps.len(),
                after.peak
            );
        }
    }
}

/// Every family on both paths streamed in tiles of [`SIDE`], the worker's scratch starting from
/// NaN, two tiles in flight and each band's window of the source uploaded once: its bands,
/// stitched, are bit for bit the whole output stage the photo surface's own drawing draws as one
/// region on another device of the same adapter, so its tiles carry no seam; and a full-size 8-bit
/// output is never resampled nor holds its output stage.
#[test]
#[slow]
fn a_stream_is_the_whole_stage_render_bit_for_bit() {
    let test = "a_stream_is_the_whole_stage_render_bit_for_bit";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let window = adapters::open(&backend, &name)
        .unwrap_or_else(|unopened| panic!("{test}: the surface's device: {unopened:?}"));
    let mut surface = HeadlessSurface::new(&window.device, &window.queue);
    let service = GpuTiles::new(Some((backend, name)), false);
    service.poison(true);
    service.draw_streams_at(vec![SIDE]);
    let client = clients(1)[0];
    let mut versions = 0;
    for (format, path) in [
        (BoundaryFormat::Half, "the byte path"),
        (BoundaryFormat::Float, "the linear path"),
    ] {
        let source = source(format);
        versions += 1;
        let gpu = gpu_source(versions, &source);
        for (family, recipe) in families() {
            let what = format!("{family} on {path}");
            let stack = stack(&source, &recipe);
            versions += 1;
            let (plan, codes) =
                drawn_whole(&mut surface, &gpu, &stack, ReadStage::Output, versions);
            settle(&service, client);
            let before = service.figures();
            let bands = service
                .stream(&stack, whole(&stack), &Cancel::new())
                .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
            assert_eq!(bands.answered(), &Answered::gpu(), "{what}");
            let rgba = stitched(bands, SIDE);
            assert_eq!(rgba.len(), codes.len() * 4, "{what}: the whole stage");
            if let Some(difference) = first_difference(plan.size.width, &rgba, &codes.concat()) {
                panic!("{what}: the stream against the surface's region: {difference}");
            }
            // Each band's window of the source uploaded once at most for all of its tiles, since two
            // bands whose halos reach the same rows read one window, and nothing held once the
            // stream ends.
            settle(&service, client);
            let after = service.figures();
            let uploads = after.uploads - before.uploads;
            let bands = u64::from(plan.size.height.div_ceil(SIDE));
            assert!(
                (1..=bands).contains(&uploads),
                "{what}: {uploads} uploads for {bands} bands"
            );
            assert_eq!((after.in_flight, after.in_use), (0, 0), "{what}");
            // The full-size 8-bit output is its tiles' own codes, never resampled.
            assert_eq!(after.resampled, before.resampled, "{what}: not resampled");
            assert_eq!(after.stage_bytes, 0, "{what}: no output stage held");
            eprintln!(
                "{test}: {what}: {} x {} in tiles of {SIDE}, bit for bit the surface's region",
                plan.size.width, plan.size.height
            );
        }
    }
    eprintln!("{test}: the worker's figures {:?}", service.figures());
}

/// The same export streamed twice on one worker, and once on a second worker's device of the
/// same adapter, in tiles of [`SIDE`] and at the longest side: byte-identical, for the heavier
/// families on both paths.
#[test]
#[slow]
fn two_streams_are_byte_identical() {
    let test = "two_streams_are_byte_identical";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let adapter = Some((backend, name));
    for (sides, tiles) in [
        (Some(vec![SIDE]), "tiles of 64"),
        (None, "the longest side"),
    ] {
        let (one, two) = (
            GpuTiles::new(adapter.clone(), false),
            GpuTiles::new(adapter.clone(), false),
        );
        if let Some(sides) = sides {
            one.draw_streams_at(sides.clone());
            two.draw_streams_at(sides);
        }
        for (format, path) in [
            (BoundaryFormat::Half, "the byte path"),
            (BoundaryFormat::Float, "the linear path"),
        ] {
            let source = source(format);
            for (family, recipe) in families().into_iter().filter(|(family, _)| {
                [
                    "Presence after Detail",
                    "a lens warp",
                    "a masked Presence after Basic",
                ]
                .contains(family)
            }) {
                let what = format!("{family} on {path} in {tiles}");
                let stack = stack(&source, &recipe);
                let stream = |service: &GpuTiles| {
                    stitched(
                        service
                            .stream(&stack, whole(&stack), &Cancel::new())
                            .expect("a stream"),
                        u32::MAX,
                    )
                };
                let first = stream(&one);
                assert!(
                    first.iter().any(|byte| *byte != first[0]),
                    "{what}: a picture"
                );
                assert!(stream(&one) == first, "{what}: twice on one device");
                assert!(stream(&two) == first, "{what}: on a second device");
                eprintln!("{test}: {what}: byte-identical three times, on two devices");
            }
        }
    }
}

/// A stream held before its second tile and cancelled there draws nothing more: its encoder reads
/// the cancellation and then the end, the worker lets go of its tile in flight, unread, of the
/// window of the source and the slot its runner held and of the stack itself, and its figures say
/// so.
#[test]
fn a_cancelled_stream_stops_between_tiles_and_frees_its_slots() {
    let test = "a_cancelled_stream_stops_between_tiles_and_frees_its_slots";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    service.draw_streams_at(vec![SIDE]);
    let client = clients(1)[0];
    let (_, recipe) = families()
        .into_iter()
        .find(|(family, _)| *family == "Presence after Detail")
        .expect("the family");
    let (stack, held) = fresh_stack(&stack(&source(BoundaryFormat::Half), &recipe));
    let cancel = Cancel::new();
    let begin = shut();
    service.hold_steps(Some(Arc::clone(&begin)));
    let mut bands = service
        .stream(&stack, whole(&stack), &cancel)
        .expect("a stream");
    drop(stack);
    wait_until("the worker held before the stream begins", || {
        begin.holding()
    });
    let first = next_step(&service, &begin);
    let second = next_step(&service, &first);
    let drawing = service.figures();
    assert_eq!(
        (drawing.tiles, drawing.in_flight),
        (0, 1),
        "one tile submitted and in flight"
    );
    assert!(
        drawing.in_use > 0,
        "the runner holds the band's window and the tile"
    );

    cancel.cancel();
    service.hold_steps(None);
    second.open();
    let ended = bands.next().expect("the end").expect_err("cancelled");
    assert_eq!(ended.kind.code(), "cancelled");
    assert!(bands.next().is_none(), "nothing after the cancellation");
    settle(&service, client);
    let after = service.figures();
    assert_eq!(after.tiles, drawing.tiles, "no tile after the cancellation");
    assert_eq!(after.bands, 0);
    assert_eq!(after.in_flight, 0, "the tile in flight let go unread");
    assert_eq!(after.in_use, 0, "the runner's window and slot let go");
    assert!(
        held.upgrade().is_none(),
        "the worker holds nothing of a cancelled stream's stack"
    );
    eprintln!("{test}: {after:?}");
}

/// A staged stream drawing its first sweep into its stage textures holds them charged, keeps a read
/// waiting behind at most two of its tiles — the step being taken and at most one in flight — and,
/// cancelled, lets go of them with the rest of what its runner held.
#[test]
#[slow]
fn a_staged_stream_holds_reads_to_two_tiles_and_frees_its_stages_when_cancelled() {
    let test = "a_staged_stream_holds_reads_to_two_tiles_and_frees_its_stages_when_cancelled";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = Arc::new(GpuTiles::new(Some((backend, name)), false));
    service.draw_streams_at(vec![STAGED_SIDE]);
    let client = clients(1)[0];
    let (_, recipe) = staged_families().swap_remove(0);
    let stack = stack(&staged_source(BoundaryFormat::Half), &recipe);
    let cancel = Cancel::new();
    let begin = shut();
    service.hold_steps(Some(Arc::clone(&begin)));
    let mut bands = service
        .stream(&stack, whole(&stack), &cancel)
        .expect("a stream");
    wait_until("the worker held before the stream begins", || {
        begin.holding()
    });
    let first = next_step(&service, &begin);
    let second = next_step(&service, &first);
    let drawing = service.figures();
    assert_eq!(drawing.staged, 1, "the stream is staged");
    assert!(
        drawing.stage_bytes > 0 && drawing.in_use >= drawing.stage_bytes,
        "its stage textures charged while it draws: {drawing:?}"
    );
    assert_eq!(drawing.bands, 0, "no band before the last sweep");

    // A read submitted while the worker is held before the sweep's next step.
    let (seen, noted) = mpsc::sync_channel(1);
    let (done, finished) = mpsc::sync_channel(1);
    let (observer, held) = (Arc::clone(&service), stack.clone());
    service.submit(TileCall::caller(
        client,
        Cancel::new(),
        move |tiles, cancel| {
            let figures = observer.figures();
            let _ = seen.send((figures.tiles, figures.in_flight, figures.stage_bytes));
            let (stage, rect, values) = point(ReadStage::Output, 50, 60, ReadValues::Codes);
            let answer = tiles.session(&held, cancel).read(stage, rect, values)?;
            Ok(json!(answer.answered == Answered::gpu()))
        },
        move |result| {
            let _ = done.send(result);
        },
    ));
    service.hold_steps(None);
    second.open();
    let (tiles, in_flight, stage_bytes) = noted.recv_timeout(HANG).expect("the read begins");
    assert!(
        tiles <= drawing.tiles + 1 && in_flight <= 1,
        "the read waited behind the step being taken and at most one tile in flight: {tiles} \
         read back of {} before, {in_flight} in flight",
        drawing.tiles
    );
    assert!(stage_bytes > 0, "the stages held across the read");
    assert_eq!(
        finished
            .recv_timeout(HANG)
            .expect("answered")
            .expect("read"),
        json!(true),
        "the GPU drew the read"
    );

    // Cancelled wherever it has reached: its encoder takes no band, so it cannot have ended.
    cancel.cancel();
    let ended = loop {
        match bands.next().expect("the end") {
            Ok(_) => {}
            Err(ended) => break ended,
        }
    };
    assert_eq!(ended.kind.code(), "cancelled");
    assert!(bands.next().is_none(), "nothing after the cancellation");
    settle(&*service, client);
    let after = service.figures();
    assert_eq!(
        (after.stage_bytes, after.in_use, after.in_flight),
        (0, 0, 0),
        "the stage textures let go with the rest"
    );
    eprintln!("{test}: {drawing:?} then {after:?}");
}

/// The outputs a resampled stream of a `stage` output stage is asked for: smaller at 8 bits, smaller
/// at 16 bits, and the stage itself at 16 bits.
fn resampled_outputs(stage: OutputSpec) -> [(&'static str, OutputSpec); 3] {
    let scaled = |numerator: u32, denominator: u32| {
        OutputSpec::full(
            (stage.width * numerator / denominator).max(1),
            (stage.height * numerator / denominator).max(1),
        )
    };
    [
        ("smaller at 8 bits", scaled(5, 12)),
        (
            "smaller at 16 bits",
            OutputSpec {
                depth: Depth::Sixteen,
                ..scaled(2, 3)
            },
        ),
        (
            "full size at 16 bits",
            OutputSpec {
                depth: Depth::Sixteen,
                ..stage
            },
        ),
    ]
}

/// Every band of a resampled `stream` in order, stitched into its output's samples at its depth,
/// each band checked to start where the last ended, to be at most [`RESAMPLE_ROWS`] rows and of the
/// output's depth: the samples and how many bands there were.
fn stitched_output(stream: BandStream) -> (Pixels, u32) {
    let output = stream.output();
    let (mut eight, mut sixteen, mut rows, mut bands) = (Vec::new(), Vec::new(), 0, 0);
    for band in stream {
        let band = band.unwrap_or_else(|error| panic!("a band: {error:?}"));
        assert_eq!(band.y0, rows, "bands in order");
        assert!(
            band.rows <= RESAMPLE_ROWS,
            "a band is at most one cut's rows"
        );
        assert_eq!(
            band.pixels.depth(),
            output.depth,
            "a band at the output's depth"
        );
        rows += band.rows;
        bands += 1;
        match band.pixels {
            Pixels::Eight(rgba) => eight.extend(rgba),
            Pixels::Sixteen(rgba) => sixteen.extend(rgba),
        }
    }
    assert_eq!(rows, output.height, "every row of the output");
    let pixels = match output.depth {
        Depth::Eight => Pixels::Eight(eight),
        Depth::Sixteen => Pixels::Sixteen(sixteen),
    };
    (pixels, bands)
}

/// `candidate` against `reference`, two outputs of `output`'s size and depth, by the preview error
/// statistics over every pixel, ΔE00 from their own depth's values.
fn output_against(candidate: &Pixels, reference: PixelRows<'_>, output: OutputSpec) -> Statistics {
    use luxforge_reference::preview_error::{Rgb8, Rgb16, compare, differences16};
    fn rgb<T: Copy>(rgba: &[T]) -> Vec<T> {
        rgba.chunks_exact(4)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect()
    }
    let (width, height) = (output.width, output.height);
    match (candidate.rows(), reference) {
        (PixelRows::Eight(ours), PixelRows::Eight(theirs)) => {
            let (ours, theirs) = (rgb(ours), rgb(theirs));
            compare(
                Rgb8::new(width, height, &ours).expect("the candidate"),
                Rgb8::new(width, height, &theirs).expect("the reference"),
                [0, 0, width, height],
            )
            .expect("the statistics")
        }
        (PixelRows::Sixteen(ours), PixelRows::Sixteen(theirs)) => {
            let (ours, theirs) = (rgb(ours), rgb(theirs));
            let (delta_e, delta_l) = differences16(
                Rgb16::new(width, height, &ours).expect("the candidate"),
                Rgb16::new(width, height, &theirs).expect("the reference"),
                0..height,
            )
            .expect("the differences");
            statistics_of(width as usize, height as usize, &delta_e, &delta_l)
                .expect("the statistics")
        }
        _ => panic!("the outputs differ in depth"),
    }
}

/// The class of display limit a family's output is judged by: spatial for a stack with a spatial
/// step, pointwise otherwise.
fn class_of(family: &str) -> Class {
    if ["Presence", "Detail", "Heal", "lens"]
        .iter()
        .any(|spatial| family.contains(spatial))
    {
        Class::Spatial
    } else {
        Class::Pointwise
    }
}

/// Every family on both paths, and a staged stack whose output stage is cut in several bands,
/// streamed smaller at 8 and 16 bits and at full size at 16 bits, in every
/// export colour space — its tiles drawn into the held
/// output stage, its cuts resampled and encoded and read back at the output's depth, the worker's
/// scratch starting from NaN — is within its class's display limit of the reference output over
/// every pixel, a 16-bit output judged from its 16-bit values. Each stream is counted resampled,
/// peaks within [`GPU_TILE_BUDGET`] and, once it ends, holds nothing but the 16-bit thresholds a
/// 16-bit cut made.
#[test]
#[slow]
fn a_resampled_stream_is_within_the_display_limit_of_the_reference_output() {
    let test = "a_resampled_stream_is_within_the_display_limit_of_the_reference_output";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    service.poison(true);
    service.draw_streams_at(vec![SIDE]);
    let client = clients(1)[0];
    let thresholds = luxforge_gpu::resample::WIDE_THRESHOLDS as u64 * 4;
    let mut wide = false;
    let mut cases: Vec<(String, PreviewSource, &'static str, Recipe)> = Vec::new();
    for (format, path) in [
        (BoundaryFormat::Half, "the byte path"),
        (BoundaryFormat::Float, "the linear path"),
    ] {
        for (family, recipe) in families() {
            cases.push((path.into(), source(format), family, recipe));
        }
    }
    let (family, recipe) = staged_families().swap_remove(0);
    cases.push((
        "the byte path, staged".into(),
        staged_source(BoundaryFormat::Half),
        family,
        recipe,
    ));
    let cases = cases
        .iter()
        .flat_map(|case| luxforge_core::ColourSpace::ALL.map(|space| (case, space)));
    for ((path, source, family, recipe), space) in cases {
        let stack = stack(source, recipe).in_space(space);
        let class = class_of(family);
        for (asked, output) in resampled_outputs(whole(&stack)) {
            let what = format!("{family} on {path}, {asked}, {}", space.label());
            settle(&service, client);
            let before = service.figures();
            let bands = service
                .stream(&stack, output, &Cancel::new())
                .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
            assert_eq!(bands.answered(), &Answered::gpu(), "{what}");
            assert_eq!(bands.output(), output, "{what}: the stream's shape");
            let (pixels, count) = stitched_output(bands);
            let reference = reference_output(&stack, output, SnapshotId::new(), &Cancel::never())
                .unwrap_or_else(|error| panic!("{what}: the reference: {error:?}"));
            let statistics = output_against(&pixels, reference.rows(), output);
            let verdict = luxforge_reference::preview_error::verdict(&statistics, class);
            eprintln!(
                "{test}: {what}: {} x {} in {count} bands, {} limits: {statistics:?}",
                output.width,
                output.height,
                class.name()
            );
            assert!(verdict.passed(), "{what}: {statistics:?} past the limits");
            assert_eq!(
                count,
                output.height.div_ceil(RESAMPLE_ROWS),
                "{what}: one band a cut's rows"
            );
            wide |= output.depth == Depth::Sixteen;
            settle(&service, client);
            let after = service.figures();
            assert_eq!(after.resampled - before.resampled, 1, "{what}: resampled");
            assert!(after.peak <= GPU_TILE_BUDGET, "{what}: {after:?}");
            let kept = if wide { thresholds } else { 0 };
            assert_eq!(
                (after.stage_bytes, after.in_use, after.in_flight),
                (kept, kept, 0),
                "{what}: nothing held once it ends but the 16-bit thresholds"
            );
        }
    }
    eprintln!("{test}: the worker's figures {:?}", service.figures());
}

/// A resampled stream held before its second tile into the held output stage holds that stage,
/// charged; cancelled there, it draws nothing more, ends `cancelled` and lets go of the held stage
/// with the rest of what its runner held.
#[test]
fn a_cancelled_resampled_stream_stops_between_tiles_and_frees_its_held_stage() {
    let test = "a_cancelled_resampled_stream_stops_between_tiles_and_frees_its_held_stage";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    service.draw_streams_at(vec![SIDE]);
    let client = clients(1)[0];
    let (_, recipe) = families()
        .into_iter()
        .find(|(family, _)| *family == "Presence after Detail")
        .expect("the family");
    let stack = stack(&source(BoundaryFormat::Half), &recipe);
    let (_, output) = resampled_outputs(whole(&stack))[0];
    let cancel = Cancel::new();
    let begin = shut();
    service.hold_steps(Some(Arc::clone(&begin)));
    let mut bands = service.stream(&stack, output, &cancel).expect("a stream");
    wait_until("the worker held before the stream begins", || {
        begin.holding()
    });
    let first = next_step(&service, &begin);
    let second = next_step(&service, &first);
    let drawing = service.figures();
    let held = u64::from(WIDTH) * u64::from(HEIGHT) * 16;
    assert_eq!(drawing.resampled, 1, "the stream is resampled");
    assert!(
        drawing.stage_bytes >= held && drawing.in_use >= drawing.stage_bytes,
        "its output stage held, charged, while it draws: {drawing:?}"
    );
    assert_eq!(drawing.bands, 0, "no band before its tiles are drawn");

    cancel.cancel();
    service.hold_steps(None);
    second.open();
    let ended = loop {
        match bands.next().expect("the end") {
            Ok(_) => {}
            Err(ended) => break ended,
        }
    };
    assert_eq!(ended.kind.code(), "cancelled");
    assert!(bands.next().is_none(), "nothing after the cancellation");
    settle(&service, client);
    let after = service.figures();
    assert_eq!(
        (after.stage_bytes, after.in_use, after.in_flight),
        (0, 0, 0),
        "the held output stage let go with the rest"
    );
    eprintln!("{test}: {drawing:?} then {after:?}");
}

/// A resampled stream whose held output stage and largest cut do not fit the stream's budget ends
/// naming `tiles-budget`, what it would hold and the budget, before it holds anything: the export
/// lane's cue to render the whole export again with the reference.
#[test]
fn a_resampled_stream_past_its_budget_ends_naming_tiles_budget() {
    let test = "a_resampled_stream_past_its_budget_ends_naming_tiles_budget";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    service.draw_streams_at(vec![SIDE]);
    let client = clients(1)[0];
    let (_, recipe) = families()
        .into_iter()
        .find(|(family, _)| *family == "a colour stack")
        .expect("the family");
    let stack = stack(&source(BoundaryFormat::Half), &recipe);
    // Room for the held output stage alone, none for a cut beside it.
    let budget = u64::from(WIDTH) * u64::from(HEIGHT) * 16;
    service.budget_streams(Some(budget));
    for (asked, output) in resampled_outputs(whole(&stack)) {
        let mut bands = service
            .stream(&stack, output, &Cancel::new())
            .expect("a stream");
        let ended = bands.next().expect("the end").expect_err("past the budget");
        let data = ended.data.as_deref().cloned().unwrap_or_default();
        assert_eq!(data["fallback"], "tiles-budget", "{asked}: {ended:?}");
        assert_eq!(data["budget"], budget, "{asked}: {ended:?}");
        assert!(
            data["requested"]
                .as_u64()
                .is_some_and(|requested| requested > budget),
            "{asked}: {ended:?}"
        );
        assert!(
            matches!(bands.fallback(), Some(TileFallback::Budget { .. })),
            "{asked}"
        );
        assert!(bands.next().is_none(), "{asked}: nothing after the end");
    }
    settle(&service, client);
    let after = service.figures();
    assert_eq!(after.resampled, 0, "no stream held its output stage");
    assert_eq!(
        (after.stage_bytes, after.in_use, after.in_flight),
        (0, 0, 0),
        "nothing held"
    );
    eprintln!("{test}: {after:?}");
}

/// A stream asked for an output larger than its output stage, or with an empty side, ends at once
/// with `validation`, drawing nothing.
#[test]
fn a_stream_larger_than_its_stage_or_empty_is_refused() {
    let test = "a_stream_larger_than_its_stage_or_empty_is_refused";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    let (_, recipe) = families().swap_remove(0);
    let stack = stack(&source(BoundaryFormat::Half), &recipe);
    let stage = whole(&stack);
    for (asked, output) in [
        ("wider", OutputSpec::full(stage.width + 1, stage.height)),
        ("taller", OutputSpec::full(stage.width, stage.height + 1)),
        ("empty", OutputSpec::full(0, stage.height)),
    ] {
        let mut bands = service
            .stream(&stack, output, &Cancel::new())
            .expect("a stream");
        let ended = bands.next().expect("the end").expect_err("refused");
        assert_eq!(ended.kind.code(), "validation", "{asked}: {ended:?}");
        assert!(bands.next().is_none(), "{asked}");
    }
    assert_eq!(service.figures().streams, 0, "nothing drawn");
}

/// A stream whose device is lost before a tile ends naming `device-lost` in its error's data, the
/// export lane's cue to render it again with the reference; from then on the status names it, a
/// read is the reference's naming it, and a stream is refused at once.
#[test]
fn a_lost_device_ends_the_stream_with_device_lost() {
    let test = "a_lost_device_ends_the_stream_with_device_lost";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some((backend, name)), false);
    service.draw_streams_at(vec![SIDE]);
    let client = clients(1)[0];
    let (_, recipe) = families()
        .into_iter()
        .find(|(family, _)| *family == "a colour stack")
        .expect("the family");
    let stack = stack(&source(BoundaryFormat::Half), &recipe);
    let begin = shut();
    service.hold_steps(Some(Arc::clone(&begin)));
    let mut bands = service
        .stream(&stack, whole(&stack), &Cancel::new())
        .expect("a stream");
    wait_until("the worker held before the stream begins", || {
        begin.holding()
    });
    let first = next_step(&service, &begin);
    service.lose_device();
    service.hold_steps(None);
    first.open();

    let ended = bands
        .next()
        .expect("the end")
        .expect_err("the device was lost");
    let data = ended.data.as_deref().cloned().unwrap_or_default();
    assert_eq!(data["fallback"], "tiles-unavailable", "{ended:?}");
    assert_eq!(data["unavailable"], "device-lost", "{ended:?}");
    assert!(bands.next().is_none());
    let lost = TileFallback::Unavailable(TileUnavailable::DeviceLost);
    assert_eq!(service.status(), TileStatus::Reference(Some(lost.clone())));
    let (answers, _) = call(
        &service,
        client,
        &stack,
        &[point(ReadStage::Output, 3, 3, ReadValues::Codes)],
    );
    assert_eq!(answers[0].answered, Answered::reference(Some(lost.clone())));
    assert_eq!(
        service.stream(&stack, whole(&stack), &Cancel::new()).err(),
        Some(lost)
    );
    eprintln!("{test}: {:?}", service.figures());
}

/// A call of `client` answering `value`, which reads nothing, and its answer.
fn plain(client: ClientId, value: Value) -> (TileCall, mpsc::Receiver<Result<Value, Error>>) {
    let (done, answer) = mpsc::sync_channel(1);
    (
        TileCall::caller(
            client,
            Cancel::new(),
            move |_, _| Ok(value),
            move |result| {
                let _ = done.send(result);
            },
        ),
        answer,
    )
}

/// No thread before the first call; past the queue's capacity a call is refused at once with
/// `resource-limit` on its own reply while the worker is held, and the calls queued before it are
/// answered once it is released, in order.
#[test]
fn a_full_queue_refuses_at_once_with_resource_limit() {
    let service = GpuTiles::with_capacity(2, None, false);
    assert!(!service.started(), "no thread before the first call");
    let gate = shut();
    service.hold_calls(Some(Arc::clone(&gate)));
    let client = clients(1)[0];
    let (first, first_answer) = plain(client, json!(1));
    service.submit(first);
    gate.wait_reached(1, "the worker, with the first call");
    assert!(service.started());
    let (second, second_answer) = plain(client, json!(2));
    let (third, third_answer) = plain(client, json!(3));
    service.submit(second);
    service.submit(third);
    assert_eq!(service.waiting(), 2);
    let (fourth, fourth_answer) = plain(client, json!(4));
    service.submit(fourth);
    assert_eq!(
        fourth_answer
            .recv_timeout(HANG)
            .expect("refused at once")
            .unwrap_err()
            .kind
            .code(),
        "resource-limit"
    );
    gate.open();
    for (answer, value) in [(first_answer, 1), (second_answer, 2), (third_answer, 3)] {
        assert_eq!(answer.recv_timeout(HANG).unwrap().unwrap(), json!(value));
    }
}

/// A disconnect drops that client's waiting calls, whose replies close unanswered, and keeps the
/// others'; a disconnect of the client whose call is being answered cancels it before it reads.
#[test]
fn a_disconnect_drops_a_clients_waiting_reads() {
    let service = GpuTiles::with_capacity(4, None, false);
    let gate = shut();
    service.hold_calls(Some(Arc::clone(&gate)));
    let ids = clients(3);
    let (first, first_answer) = plain(ids[0], json!(1));
    service.submit(first);
    gate.wait_reached(1, "the worker, with the first call");
    let (second, second_answer) = plain(ids[1], json!(2));
    let (third, third_answer) = plain(ids[2], json!(3));
    service.submit(second);
    service.submit(third);
    assert_eq!(service.waiting(), 2);
    service.disconnect(ids[1]);
    assert_eq!(service.waiting(), 1);
    assert!(
        second_answer.recv_timeout(HANG).is_err(),
        "a disconnected client's call is dropped, not answered"
    );
    service.disconnect(ids[0]);
    gate.open();
    assert_eq!(
        first_answer
            .recv_timeout(HANG)
            .unwrap()
            .unwrap_err()
            .kind
            .code(),
        "cancelled"
    );
    assert_eq!(third_answer.recv_timeout(HANG).unwrap().unwrap(), json!(3));
}

/// The side the exports of these tests are streamed at: several bands of several tiles each.
const EXPORT_SIDE: u32 = 256;

/// A catalog owner whose export lane streams through `tiles`, as the desktop's launch starts it,
/// over a photograph written as a JPEG into a directory of its own and imported.
struct Exports {
    owner: OwnerHandle,
    join: Option<std::thread::JoinHandle<()>>,
    client: ClientId,
    dir: std::path::PathBuf,
    original: std::path::PathBuf,
    asset: AssetId,
}

impl Exports {
    fn new(name: &str, tiles: Arc<GpuTiles>, photograph: &image::RgbImage) -> Self {
        let dir = paths::temp_dir(&format!("gpu-export-{name}"));
        let original = dir.join("original.jpg");
        let file = std::io::BufWriter::new(std::fs::File::create(&original).unwrap());
        image::codecs::jpeg::JpegEncoder::new_with_quality(file, 95)
            .encode_image(photograph)
            .expect("the photo is written");
        Self::of(dir, original, tiles)
    }

    /// The same over the original at `original`, imported where it is, a RAW developed and
    /// prepared as the desktop prepares it; the catalog and the exports go in `dir`.
    fn of(dir: std::path::PathBuf, original: std::path::PathBuf, tiles: Arc<GpuTiles>) -> Self {
        let (owner, join) = OwnerHandle::start_with_host(
            &dir.join("catalog.sqlite"),
            Arc::new(ModuleRegistry::builtin()),
            HostConfig {
                tiles: Some(tiles),
                ..HostConfig::unconfigured()
            },
        )
        .expect("a catalog owner");
        let client = owner.register();
        let asset = import_and_adopt(&owner, client, &original);
        Self {
            owner,
            join: Some(join),
            client,
            dir,
            original,
            asset,
        }
    }

    /// Commit `method` with `params` as the asset's next entry.
    fn edit(&self, method: &str, mut params: Value) {
        let (state, _) = owner_call(
            &self.owner,
            self.client,
            "asset.state",
            json!({"asset_id": self.asset}),
        )
        .expect("the asset's state");
        let revision = state["revision"].clone();
        params["asset_id"] = json!(self.asset);
        params["mutation"] = json!({
            "expected_revision": revision,
            "request_id": format!("{method}-{revision}"),
            "actor": "test",
        });
        owner_call(&self.owner, self.client, method, params)
            .unwrap_or_else(|error| panic!("{method}: {error}"));
    }

    /// Export the current entry to `name`, through the reference renderer when `reference` asks
    /// for it, and wait for its job to end ready: its result, and the file's bytes.
    fn export(&self, name: &str, reference: bool) -> (Value, Vec<u8>) {
        let destination = self.dir.join(name);
        let mut params = json!({
            "asset_id": self.asset,
            "settings": luxforge_core::ExportSettings::baseline(luxforge_core::MetadataLevel::None),
            "destination": destination,
            "mutation": {"request_id": format!("export-{name}"), "actor": "test"},
        });
        if reference {
            params["reference"] = json!(true);
        }
        let (queued, _) = owner_call(&self.owner, self.client, "export.write", params)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let job = queued["job_id"].clone();
        let read = luxforge_testbase::wait_for("an export to end", || {
            let (read, _) =
                owner_call(&self.owner, self.client, "job.read", json!({"job_id": job}))
                    .expect("the job");
            (!matches!(read["status"].as_str(), Some("queued" | "running"))).then_some(read)
        });
        assert_eq!(read["status"], "ready", "{name}: {read}");
        let bytes = std::fs::read(&destination).expect("the written file");
        (read["result"].clone(), bytes)
    }

    /// The original's bytes as they are now.
    fn original(&self) -> Vec<u8> {
        std::fs::read(&self.original).expect("the original")
    }
}

impl Drop for Exports {
    fn drop(&mut self) {
        self.owner.stop();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A worker on this host's adapter `adapter` streaming at [`EXPORT_SIDE`].
fn exporter(adapter: &(String, String)) -> Arc<GpuTiles> {
    let worker = Arc::new(GpuTiles::new(Some(adapter.clone()), false));
    worker.draw_streams_at(vec![EXPORT_SIDE]);
    worker
}

/// A generated photograph of `width` × `height`: smooth gradients in every channel, a hard
/// diagonal edge, fine sinusoidal texture and a flat grey patch, so every kind of step of a stack
/// has something to act on.
fn generated(width: u32, height: u32) -> image::RgbImage {
    image::RgbImage::from_fn(width, height, |x, y| {
        if x < width / 6 && y > height * 2 / 3 {
            return image::Rgb([128, 128, 128]);
        }
        let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
        let texture = 18.0 * ((x as f32 * 0.9).sin() * (y as f32 * 0.7).cos());
        let edge = if u > 0.6 + (v - 0.5) * 0.4 { 40.0 } else { 0.0 };
        let code = |base: f32| (base + texture + edge).clamp(0.0, 255.0).round() as u8;
        image::Rgb([
            code(30.0 + 190.0 * u),
            code(40.0 + 170.0 * v),
            code(200.0 - 150.0 * u * v),
        ])
    })
}

/// The corpus's Presence fixture as its generator draws it (`cargo xtask generate-fixtures`): a
/// smooth gradient, a hard step edge, a low-amplitude checker and a flat grey, one in each
/// quadrant.
fn presence_fixture() -> image::RgbImage {
    let (width, height) = (1440u32, 960u32);
    let (hw, hh) = (width / 2, height / 2);
    image::RgbImage::from_fn(width, height, |x, y| {
        let level = match (x < hw, y < hh) {
            (true, true) => (40.0 + x as f32 / hw as f32 * (255.0 - 40.0)).round() as u8,
            (false, true) if x - hw < hw / 2 => 70,
            (false, true) => 210,
            (true, false) if (x / 4 + (y - hh) / 4).is_multiple_of(2) => 118,
            (true, false) => 138,
            (false, false) => 128,
        };
        image::Rgb([level; 3])
    })
}

/// `candidate` against `reference`, two JPEG files each decoded independently, by the preview
/// error statistics over every pixel.
fn decoded_against(
    candidate: &[u8],
    reference: &[u8],
) -> luxforge_reference::preview_error::Statistics {
    let decode = |bytes: &[u8]| {
        image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
            .expect("an export decodes")
            .to_rgb8()
    };
    let (candidate, reference) = (decode(candidate), decode(reference));
    assert_eq!(candidate.dimensions(), reference.dimensions());
    let (width, height) = reference.dimensions();
    let rgb = luxforge_reference::preview_error::Rgb8::new;
    luxforge_reference::preview_error::compare(
        rgb(width, height, candidate.as_raw()).unwrap(),
        rgb(width, height, reference.as_raw()).unwrap(),
        [0, 0, width, height],
    )
    .expect("the statistics")
}

/// A GPU export through the export lane, its tiles streamed by the worker on this host's adapter,
/// is within its class's display limit of the reference export, both files decoded independently
/// and compared over every pixel: a colour stack by the pointwise limits and Presence by the
/// spatial limits, on a generated photograph and on the corpus's Presence fixture. Presence's
/// Dehaze light is computed by the worker's runner from the whole stage before any render of the
/// stack, so the GPU exports it at once.
#[test]
#[slow]
fn a_gpu_export_is_within_the_display_limit_of_the_reference_export() {
    let test = "a_gpu_export_is_within_the_display_limit_of_the_reference_export";
    let Some(adapter) = host_adapter(test) else {
        return;
    };
    let gpu = json!({"record": "gpu", "reason": null});
    for (name, photograph) in [
        ("generated", generated(1200, 800)),
        ("presence", presence_fixture()),
    ] {
        let exports = Exports::new(name, exporter(&adapter), &photograph);
        let original = exports.original();
        exports.edit(
            "edit.set-basic",
            json!({"exposure": 0.6, "contrast": 25, "saturation": 15}),
        );
        let (asked, reference) = exports.export("basic-reference.jpg", true);
        assert_eq!(
            asked["renderer"],
            json!({"record": "reference", "reason": "requested"})
        );
        let (drawn, file) = exports.export("basic-gpu.jpg", false);
        assert_eq!(drawn["renderer"], gpu, "{name}: {drawn}");
        assert_eq!(
            (drawn["width"].clone(), drawn["height"].clone()),
            (asked["width"].clone(), asked["height"].clone())
        );
        let statistics = decoded_against(&file, &reference);
        eprintln!("{test}: {name}, Basic, against the reference export: {statistics:?}");
        let verdict = luxforge_reference::preview_error::verdict(&statistics, Class::Pointwise);
        assert!(verdict.passed(), "{name}, Basic: {statistics:?}");

        exports.edit(
            "edit.set-presence",
            json!({"texture": 30, "clarity": 25, "dehaze": 20}),
        );
        let (drawn, file) = exports.export("presence-gpu.jpg", false);
        assert_eq!(drawn["renderer"], gpu, "{name}: {drawn}");
        let (_, reference) = exports.export("presence-reference.jpg", true);
        let statistics = decoded_against(&file, &reference);
        eprintln!("{test}: {name}, Presence, against the reference export: {statistics:?}");
        let verdict = luxforge_reference::preview_error::verdict(&statistics, Class::Spatial);
        assert!(verdict.passed(), "{name}, Presence: {statistics:?}");
        assert!(exports.original() == original, "{name}: the original");
    }
}

/// Two GPU exports of one stack through the export lane are the same bytes: twice through one
/// worker, and once through a second worker's own device on the same adapter, under another
/// owner, over the same photograph, Dehaze's light computed by each worker's runner.
#[test]
#[slow]
fn two_gpu_exports_are_byte_identical() {
    let test = "two_gpu_exports_are_byte_identical";
    let Some(adapter) = host_adapter(test) else {
        return;
    };
    let photograph = generated(1200, 800);
    let (first_worker, second_worker) = (exporter(&adapter), exporter(&adapter));
    let (one, two) = (
        Exports::new("identical-one", Arc::clone(&first_worker), &photograph),
        Exports::new("identical-two", Arc::clone(&second_worker), &photograph),
    );
    for exports in [&one, &two] {
        exports.edit("edit.set-basic", json!({"exposure": 0.4, "contrast": 20}));
        exports.edit(
            "edit.set-presence",
            json!({"texture": 30, "clarity": 25, "dehaze": 20}),
        );
    }
    let gpu = json!({"record": "gpu", "reason": null});
    let (first, file) = one.export("first.jpg", false);
    let (again, repeat) = one.export("again.jpg", false);
    let (other, elsewhere) = two.export("other.jpg", false);
    for result in [&first, &again, &other] {
        assert_eq!(result["renderer"], gpu, "{result}");
    }
    assert!(file == repeat, "twice through one device");
    assert!(file == elsewhere, "through a second device");
    // Each export's stream computes Presence's light once, before its tiles.
    assert_eq!(
        first_worker.figures().lights,
        2,
        "one light for each of two streams"
    );
    assert_eq!(second_worker.figures().lights, 1);
    eprintln!("{test}: {} bytes, the same three times", file.len());
}

/// A module query that reads pixels names the renderer that drew them, as `render.sample` and
/// `mask.sample-input` do: the neutral picker's patch and Auto tone's grid, each read by the GPU
/// tile worker the owner serves its reads through.
#[test]
#[slow]
fn pixel_reading_queries_name_the_gpu_that_drew_them() {
    let test = "pixel_reading_queries_name_the_gpu_that_drew_them";
    let Some(adapter) = host_adapter(test) else {
        return;
    };
    let exports = Exports::new("queries", exporter(&adapter), &generated(900, 600));
    // The generated photograph's flat grey patch, which the picker can neutralise.
    for (query, mut params) in [
        ("query.neutral-sample", json!({"x": 75, "y": 500})),
        ("query.auto-tone", json!({})),
    ] {
        params["asset_id"] = json!(exports.asset);
        let (answer, _) = owner_call(&exports.owner, exports.client, query, params)
            .unwrap_or_else(|error| panic!("{query}: {error}"));
        assert_eq!(
            answer["renderer"],
            json!({"record": "gpu", "reason": null}),
            "{query}: {answer}"
        );
    }
}

/// No export changes the original: GPU exports with and without metadata, the reference export,
/// and an export to a name already taken, which is refused and replaces nothing. The original's
/// folder holds nothing new but the exports.
#[test]
fn a_gpu_export_leaves_the_original_unchanged() {
    let test = "a_gpu_export_leaves_the_original_unchanged";
    let Some(adapter) = host_adapter(test) else {
        return;
    };
    let exports = Exports::new("original", exporter(&adapter), &generated(900, 600));
    let original = exports.original();
    exports.edit("edit.set-basic", json!({"exposure": -0.3, "contrast": 15}));
    let (stripped, file) = exports.export("stripped.jpg", false);
    assert_eq!(stripped["renderer"]["record"], "gpu", "{stripped}");
    let kept = json!({
        "asset_id": exports.asset, "destination": exports.dir.join("kept.jpg"),
        "settings": luxforge_core::ExportSettings::baseline(luxforge_core::MetadataLevel::All),
        "mutation": {"request_id": "export-kept", "actor": "test"},
    });
    owner_call(&exports.owner, exports.client, "export.write", kept).expect("an export");
    let (_, reference) = exports.export("reference.jpg", true);
    let refused = owner_call(
        &exports.owner,
        exports.client,
        "export.write",
        json!({
            "asset_id": exports.asset, "destination": exports.dir.join("stripped.jpg"),
            "settings": luxforge_core::ExportSettings::baseline(luxforge_core::MetadataLevel::None),
            "mutation": {"request_id": "export-taken", "actor": "test"},
        }),
    );
    assert!(refused.is_err(), "a name already taken is refused");
    luxforge_testbase::wait_until("the kept export", || exports.dir.join("kept.jpg").exists());
    assert!(exports.original() == original, "the original");
    assert!(std::fs::read(exports.dir.join("stripped.jpg")).unwrap() == file);
    assert!(file != reference, "the GPU's file and the reference's");
    let mut names: Vec<String> = std::fs::read_dir(&exports.dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".jpg"))
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["kept.jpg", "original.jpg", "reference.jpg", "stripped.jpg"]
    );
}

/// A launch that refused the GPU (`--no-gpu-render`) exports the reference's file, naming
/// `refused`, and one whose window has not named its adapter yet names `surface-pending`; neither
/// worker starts a thread or opens a device. Neither needs an adapter on this host.
#[test]
fn a_no_gpu_launch_exports_the_reference_naming_why() {
    let photograph = generated(240, 160);
    for (refused, reason) in [(true, "refused"), (false, "surface-pending")] {
        let worker = Arc::new(GpuTiles::pending(refused));
        let exports = Exports::new(reason, Arc::clone(&worker), &photograph);
        let original = exports.original();
        exports.edit("edit.set-basic", json!({"exposure": 0.5}));
        let (result, file) = exports.export("default.jpg", false);
        assert_eq!(
            result["renderer"],
            json!({"record": "reference", "reason": reason})
        );
        let (_, reference) = exports.export("reference.jpg", true);
        assert!(file == reference, "{reason}: the reference's own file");
        assert!(!worker.started(), "{reason}: nothing started");
        assert_eq!(worker.figures().adapter, None, "{reason}: nothing opened");
        assert!(exports.original() == original, "{reason}: the original");
    }
}

/// A worker the launch named, whose window then names another adapter while a stream has a tile
/// in flight: between jobs the worker lets go of its runner, the tile in flight unread, and the
/// stream ends at its next step naming `adapter-mismatch`, so the export lane draws it again with
/// the reference and no output mixes two adapters' tiles. The window naming the same adapter
/// confirms it, and a stream draws on to its end.
#[test]
#[slow]
fn the_windows_other_adapter_ends_a_stream_drawn_on_the_launchs() {
    use super::gpu_tiles::AdapterNaming;
    let test = "the_windows_other_adapter_ends_a_stream_drawn_on_the_launchs";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let (_, recipe) = families()
        .into_iter()
        .find(|(family, _)| *family == "Presence after Detail")
        .expect("the family");
    let client = clients(1)[0];
    for other in [false, true] {
        let service = GpuTiles::pending(false);
        assert!(service.adopt_adapter(&backend, &name, AdapterNaming::Launch));
        service.draw_streams_at(vec![SIDE]);
        let (stack, _) = fresh_stack(&stack(&source(BoundaryFormat::Half), &recipe));
        let begin = shut();
        service.hold_steps(Some(Arc::clone(&begin)));
        let mut bands = service
            .stream(&stack, whole(&stack), &Cancel::new())
            .expect("a stream");
        drop(stack);
        wait_until("the worker held before the stream begins", || {
            begin.holding()
        });
        let first = next_step(&service, &begin);
        let second = next_step(&service, &first);
        assert_eq!(service.figures().in_flight, 1, "a tile in flight");
        let window = if other { "Another GPU" } else { name.as_str() };
        assert!(service.adopt_adapter(&backend, window, AdapterNaming::Window));
        service.hold_steps(None);
        second.open();
        if other {
            let ended = bands.next().expect("the end").expect_err("ended");
            assert_eq!(
                bands.fallback(),
                Some(&TileFallback::Unavailable(TileUnavailable::AdapterMismatch)),
                "{ended}"
            );
            assert!(bands.next().is_none());
            settle(&service, client);
            let after = service.figures();
            assert_eq!(after.in_flight, 0, "the tile in flight let go unread");
            assert_eq!(after.bands, 0, "no band of the old adapter's tiles sent");
        } else {
            let stitched: Vec<_> = bands.by_ref().map(|band| band.expect("a band")).collect();
            assert!(!stitched.is_empty() && bands.fallback().is_none());
            assert_eq!(service.figures().status, TileStatus::Gpu);
        }
        assert_eq!(service.figures().named, Some(AdapterNaming::Window));
    }
}

/// The runner's figures for exports of the measured stacks streamed staged and chained, each on a
/// worker of its own, as an indication and not a timing run: the 60 MP drag stack, which plans one
/// sweep and so streams chained either way, and the Air 2S's masked stack over the corpus RAW,
/// before its lens profile, which plans staged sweeps. The two streams of each are byte-identical.
/// `LUXFORGE_RAW_MANIFEST=MANIFEST cargo test --release -p luxforge-app
/// a_measured_export_staged_is_chained -- --ignored --nocapture`.
#[test]
#[ignore = "the corpus RAWs: set LUXFORGE_RAW_MANIFEST to the private RAW manifest"]
fn a_measured_export_staged_is_chained() {
    use super::gpu_qualification::{Opened, corpus_sources};
    use super::gpu_rest_tests::{committed, measured_stacks};
    let test = "a_measured_export_staged_is_chained";
    let Some(adapter) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let read = |path: std::path::PathBuf| -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("readable")).expect("JSON")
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
    let air = found
        .iter()
        .find(|source| source.id == "raw-air2s")
        .expect("the Air 2S");
    let dir = paths::temp_dir("gpu-tiles-measured");
    let opened = Opened::new(air, &[], &dir.join("air2s.sqlite")).expect("the RAW opened");
    let job = super::tasks::ready_preview_job(
        &opened.owner,
        luxforge_core::PreviewRequest::new(opened.client, opened.asset.clone()),
    )
    .expect("a job");
    let mut stacks = measured_stacks();
    let (_, _, masked) = stacks.swap_remove(1);
    let (_, sixty, drag) = stacks.swap_remove(0);
    let mut recipe = job.evaluation.recipe().clone();
    let geometry = recipe
        .layers
        .iter()
        .position(|layer| layer.effect_id.contains("lens"))
        .unwrap_or(recipe.layers.len());
    recipe.layers.splice(geometry..geometry, masked.layers);
    recipe.masks.extend(masked.masks);
    let measured = [
        ("the 60 MP drag stack", committed(sixty, drag)),
        (
            "the Air 2S masked stack",
            committed(job.evaluation.source().clone(), recipe),
        ),
    ];
    let budget = GPU_TILE_BUDGET - super::gpu_tiles::STREAM_READ_RESERVE;
    for (what, stack) in measured {
        let staging = luxforge_core::plan_stream_sweeps(&stack, budget)
            .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
        match staging.sweeps() {
            Some(sweeps) => eprintln!(
                "{test}: {what}: {} sweeps of {:?} tiles at {:?} px, {} stage textures of {:.1} MB",
                sweeps.sweeps.len(),
                sweeps
                    .sweeps
                    .iter()
                    .map(|sweep| sweep.tiles.len())
                    .collect::<Vec<_>>(),
                sweeps
                    .sweeps
                    .iter()
                    .map(|sweep| sweep.side)
                    .collect::<Vec<_>>(),
                sweeps.textures,
                sweeps.texture_bytes as f64 / 1e6
            ),
            None => eprintln!("{test}: {what}: chained, {staging:?}"),
        }
        let mut streamed = Vec::new();
        for chained in [false, true] {
            let service = GpuTiles::new(Some(adapter.clone()), false);
            service.chain_streams(chained);
            let client = clients(1)[0];
            let started = std::time::Instant::now();
            let mut rgba = Vec::new();
            for band in service
                .stream(&stack, whole(&stack), &Cancel::new())
                .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"))
            {
                rgba.extend(
                    band.unwrap_or_else(|error| panic!("{what}: {error:?}"))
                        .into_rgba8()
                        .expect("8-bit codes"),
                );
            }
            let wall = started.elapsed();
            settle(&service, client);
            let figures = service.figures();
            let total = figures.total;
            eprintln!(
                "{test}: {what}, {}: {} tiles, {} streamed staged, {:.0} ms wall; light {:.0} ms, \
                 upload {:.0} ms, encode {:.0} ms, wait {:.0} ms, read {:.0} ms; peak {:.1} MB, \
                 {} uploads, {} slots, {} compiles, {} lights",
                if chained { "chained" } else { "as planned" },
                figures.tiles,
                figures.staged,
                wall.as_secs_f64() * 1e3,
                total.light_us as f64 / 1e3,
                total.upload_us as f64 / 1e3,
                total.encode_us as f64 / 1e3,
                total.wait_us as f64 / 1e3,
                total.read_us as f64 / 1e3,
                figures.peak as f64 / 1e6,
                figures.uploads,
                figures.slots,
                figures.compiles,
                figures.lights
            );
            assert_eq!(figures.stage_bytes, 0, "{what}: no stage held once it ends");
            streamed.push(rgba);
        }
        assert!(
            streamed[0] == streamed[1],
            "{what}: the streams as planned and chained differ"
        );
    }
}

/// A stack whose Dehaze reads the output of a spatial layer before it — the owner's masked Dehaze
/// behind Clarity, Dehaze behind Detail, and the first before a lens warp — streamed in staged
/// sweeps, the runner reducing the light from the stage texture the sweep before it wrote, is bit
/// for bit the photo surface's own staged picture at rest drawn at full size on another device of
/// the same adapter, whose sweep reduces the same light from its own stage texture, on both
/// paths. A read through such a light
/// draws its one tile on the GPU, reading the light the worker's staged sweeps of the stack
/// computed first and kept: the stream's bytes, its stage textures let go after. With no stage
/// texture, a worker drawing the stream chained after light sweeps, and reading through them, draws
/// the same bytes.
#[test]
#[slow]
fn a_staged_stream_reads_the_light_behind_a_spatial_layer_from_its_stage() {
    let test = "a_staged_stream_reads_the_light_behind_a_spatial_layer_from_its_stage";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    assert!(install_output_encoding());
    let window = adapters::open(&backend, &name)
        .unwrap_or_else(|unopened| panic!("{test}: the surface's device: {unopened:?}"));
    let mut surface = HeadlessSurface::new(&window.device, &window.queue);
    let service = GpuTiles::new(Some((backend.clone(), name.clone())), false);
    service.poison(true);
    service.draw_streams_at(vec![STAGED_SIDE]);
    let client = clients(1)[0];
    let budget = GPU_TILE_BUDGET - super::gpu_tiles::STREAM_READ_RESERVE;
    use super::gpu_tiles_tests::{radial, recipe};
    let families = [
        (
            "a masked Dehaze behind Clarity",
            recipe(
                vec![
                    Layer::new(PRESENCE_EFFECT, json!({"clarity": 60.0})),
                    Layer::new(PRESENCE_EFFECT, json!({"dehaze": 60.0})),
                ],
                vec![(1, radial())],
            ),
        ),
        (
            "Dehaze behind Detail",
            recipe(
                vec![
                    Layer::new(DETAIL_EFFECT, json!({"sharpening": 80.0, "radius": 1.0})),
                    Layer::new(PRESENCE_EFFECT, json!({"dehaze": -60.0})),
                ],
                Vec::new(),
            ),
        ),
        (
            "Dehaze behind Clarity before a lens warp",
            recipe(
                vec![
                    Layer::new(PRESENCE_EFFECT, json!({"clarity": 60.0})),
                    Layer::new(PRESENCE_EFFECT, json!({"dehaze": 60.0})),
                    luxforge_core::qualification::lens_layer(-0.06, STAGED),
                ],
                vec![(1, radial())],
            ),
        ),
    ];
    let bounds = luxforge_core::ProxyBounds {
        width: 400,
        height: 250,
    };
    let mut versions = 300;
    for (format, path) in [
        (BoundaryFormat::Half, "the byte path"),
        (BoundaryFormat::Float, "the linear path"),
    ] {
        let source = staged_source(format);
        versions += 1;
        let gpu = gpu_source(versions, &source);
        for (family, recipe) in &families {
            let what = format!("{family} on {path}");
            let stack = stack(&source, recipe);
            let staging = plan_stream_sweeps_at(&stack, budget, &[STAGED_SIDE])
                .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
            let Some(sweeps) = staging.sweeps() else {
                panic!("{what}: planned chained, {staging:?}");
            };
            assert!(
                sweeps.sweeps.iter().any(|sweep| sweep.lights == [0]),
                "{what}: a sweep reduces the light from its stage"
            );
            // The surface's staged picture at rest at full size.
            let tiles = luxforge_core::qualification::rest_tiles(&stack, bounds, STAGED_SIDE)
                .unwrap_or_else(|reason| panic!("{what}: {reason}"));
            versions += 1;
            let mut rest = super::gpu_preview::rest_now(&gpu, &tiles, versions).unwrap();
            rest.reduction = Some(super::gpu_rest_tests::at_full_size(&tiles));
            let drawn = surface
                .rest(&gpu, &rest)
                .unwrap_or_else(|fallback| panic!("{what}: the surface: {fallback:?}"));
            assert!(drawn.figures.sweeps >= 2, "{what}: drawn in sweeps");
            settle(&service, client);
            let bands = service
                .stream(&stack, whole(&stack), &Cancel::new())
                .unwrap_or_else(|fallback| panic!("{what}: {fallback:?}"));
            assert_eq!(bands.answered(), &Answered::gpu(), "{what}");
            let rgba = stitched(bands, STAGED_SIDE);
            let width = tiles.output.width;
            assert_eq!(rgba.len(), drawn.codes.len() * 4, "{what}: the whole stage");
            if let Some(difference) = first_difference(width, &rgba, &drawn.codes.concat()) {
                panic!(
                    "{what}: the staged stream against the surface's picture at rest: {difference}"
                );
            }
            settle(&service, client);
            let figures = service.figures();
            assert_eq!(
                (figures.stage_bytes, figures.in_use, figures.in_flight),
                (0, 0, 0),
                "{what}: nothing held once it ends"
            );
            // A read through the light draws one tile, which reads the light the worker's staged
            // sweeps of the stack computed and kept: the stream's codes at every point.
            let points: Vec<Read> = [(17, 23), (800, 500), (1599, 999), (1201, 77)]
                .into_iter()
                .map(|(x, y)| point(ReadStage::Output, x, y, ReadValues::Codes))
                .collect();
            let (answers, _) = call(&service, client, &stack, &points);
            for (answer, (_, rect, _)) in answers.iter().zip(&points) {
                assert_eq!(answer.answered, Answered::gpu(), "{what}: {rect:?}");
                let ReadPixels::Codes(codes) = &answer.pixels else {
                    panic!("{what}: codes");
                };
                let at = ((rect.y0 * width + rect.x0) * 4) as usize;
                assert_eq!(
                    codes[0][..3],
                    rgba[at..at + 3],
                    "{what}: the read at {rect:?} is the stream's byte"
                );
            }
            settle(&service, client);
            assert_eq!(
                service.figures().stage_bytes,
                0,
                "{what}: the read's sweeps let their stage textures go"
            );
            // With no stage texture: a worker of its own, which keeps no light, draws the stream
            // chained after a light sweep that reduces each tile's rectangle into the light, and
            // its reads likewise: the staged stream's bytes, the light the same bits.
            let stage_free = GpuTiles::new(Some((backend.clone(), name.clone())), false);
            stage_free.poison(true);
            stage_free.draw_streams_at(vec![STAGED_SIDE]);
            stage_free.chain_streams(true);
            let (answers, _) = call(&stage_free, client, &stack, &points);
            for (answer, (_, rect, _)) in answers.iter().zip(&points) {
                assert_eq!(
                    answer.answered,
                    Answered::gpu(),
                    "{what}: stage-free {rect:?}"
                );
                let ReadPixels::Codes(codes) = &answer.pixels else {
                    panic!("{what}: codes");
                };
                let at = ((rect.y0 * width + rect.x0) * 4) as usize;
                assert_eq!(
                    codes[0][..3],
                    rgba[at..at + 3],
                    "{what}: stage-free {rect:?}"
                );
            }
            let bands = stage_free
                .stream(&stack, whole(&stack), &Cancel::new())
                .unwrap_or_else(|fallback| panic!("{what}: stage-free: {fallback:?}"));
            assert_eq!(bands.answered(), &Answered::gpu(), "{what}: stage-free");
            let free = stitched(bands, STAGED_SIDE);
            if let Some(difference) = first_difference(width, &free, &rgba) {
                panic!("{what}: the stage-free stream against the staged one: {difference}");
            }
            settle(&stage_free, client);
            let figures = stage_free.figures();
            assert_eq!(
                (
                    figures.stage_bytes,
                    figures.in_use,
                    figures.in_flight,
                    figures.staged
                ),
                (0, 0, 0, 0),
                "{what}: no stage texture, nothing held once it ends"
            );
            eprintln!(
                "{test}: {what}: {} sweeps, bit for bit the surface's staged picture at rest, and so with no stage texture",
                sweeps.sweeps.len()
            );
        }
    }
}

/// Integrated native before/after stream measurement. Sources/stacks match the existing ledger;
/// the consumer drops each band after counting it, so no full output buffer or JPEG encoding is timed.
#[test]
#[ignore = "integrated native export-stream timing on a quiet host, 30 samples per workload"]
fn code_structure_export_measurement() {
    use super::gpu_rest_tests::{committed, measured_stacks};
    use luxforge_testbase::Distribution;
    let adapter = host_adapter("code_structure_export_measurement").expect("a native adapter");
    assert!(install_output_encoding());
    let mut stacks = measured_stacks();
    // Keep the representative 60 MP heavy JPEG, 20 MP developed RAW masked stack and 24 MP JPEG.
    stacks.remove(2);
    for (name, source, recipe) in stacks {
        let dimensions = source.dimensions();
        let stack = committed(source, recipe);
        let service = GpuTiles::new(Some(adapter.clone()), false);
        let client = clients(1)[0];
        let mut wall = Vec::new();
        let mut compiles = Vec::new();
        let mut peak = Vec::new();
        for sample in 0..31 {
            settle(&service, client);
            let before = service.figures();
            let started = std::time::Instant::now();
            let mut bytes = 0usize;
            for band in service
                .stream(&stack, whole(&stack), &Cancel::new())
                .expect("a GPU stream")
            {
                bytes += band
                    .expect("a complete band")
                    .rgba8()
                    .expect("8-bit codes")
                    .len();
            }
            let ms = started.elapsed().as_secs_f64() * 1e3;
            assert_eq!(bytes, dimensions.0 as usize * dimensions.1 as usize * 4);
            settle(&service, client);
            let after = service.figures();
            assert_eq!(after.stage_bytes, 0, "no stage held after completion");
            if sample != 0 {
                wall.push(ms);
                compiles.push(after.compiles - before.compiles);
                peak.push(after.peak);
            }
        }
        let dist = Distribution::of(wall).unwrap();
        println!(
            "STRUCTURE_EXPORT {}",
            json!({
                "workload":name,"dimensions":dimensions,"adapter":adapter,"samples":dist.count,
                "wall_ms":{"p50":dist.p50,"p95":dist.p95,"all":dist.samples},
                "gpu_compiles":compiles,"runner_charged_peak_bytes":peak,
                "scope":"production GPU export stream, warmed worker/source/shader caches after one discarded warmup; band consumption; excludes source development/JPEG encoding and GPU resources outside current charges"
            })
        );
    }
}

#[test]
#[slow]
fn auto_tone_gpu_grid_and_values_agree_with_the_reference() {
    let Some((backend, name)) =
        host_adapter("auto_tone_gpu_grid_and_values_agree_with_the_reference")
    else {
        return;
    };
    assert!(install_output_encoding());
    let gpu = GpuTiles::new(Some((backend, name)), false);
    let reference = ReferenceTiles::new();
    let client = clients(1)[0];
    for format in [BoundaryFormat::Half, BoundaryFormat::Float] {
        let source = source(format);
        for (prefix, layers) in [
            (0, vec![Layer::new(BASIC_EFFECT, json!({}))]),
            (
                1,
                vec![
                    Layer::new(DETAIL_EFFECT, json!({"sharpening": 60., "luminance": 30.})),
                    Layer::new(BASIC_EFFECT, json!({})),
                    luxforge_core::qualification::lens_layer(-0.06, (WIDTH, HEIGHT)),
                    Layer::new(
                        luxforge_core::PERSPECTIVE_EFFECT,
                        json!({"horizontal":25,"vertical":-15}),
                    ),
                    Layer::new(
                        luxforge_core::CROP_EFFECT,
                        json!({"x":0.1,"y":0.1,"width":0.8,"height":0.8,"angle":3.}),
                    ),
                ],
            ),
        ] {
            let recipe = super::gpu_tiles_tests::recipe(layers, vec![]);
            let evaluation = stack(&source, &recipe);
            let analyse = |service: &dyn TileService| {
                let held = evaluation.clone();
                let (sender, receiver) = mpsc::sync_channel(1);
                service.submit(TileCall::caller(client, Cancel::new(), move |reads, cancel| {
                let sampled = luxforge_core::tiles::read_grid(&held, prefix, luxforge_core::BASIC_EFFECT, reads, cancel)?;
                let model = luxforge_core::auto_tone::forward_model(held.registry(), &held.recipe().layers, prefix, luxforge_core::CompileStage::exact(luxforge_core::Stage { width: 32, height: 32 }))?;
                let report = model.solve(&sampled.sample, Default::default(), cancel)?;
                Ok(json!({"renderer": sampled.answered.record, "rgb": sampled.sample.rgb, "values": report.values}))
            }, move |answer| { let _ = sender.send(answer); }));
                receiver.recv_timeout(HANG).unwrap().unwrap()
            };
            let gpu_result = analyse(&gpu);
            let reference_result = analyse(&reference);
            assert_eq!(gpu_result["renderer"], "gpu", "{gpu_result}");
            let pixels = |value: &Value| {
                serde_json::from_value::<Vec<[f32; 3]>>(value["rgb"].clone()).unwrap()
            };
            let ours = pixels(&gpu_result);
            let theirs = pixels(&reference_result);
            assert_eq!(ours.len(), theirs.len());
            let mut delta_e = Vec::new();
            let mut delta_l = Vec::new();
            for (ours, theirs) in ours.iter().zip(&theirs) {
                let ours = lab_from_srgb8(ours.map(code));
                let theirs = lab_from_srgb8(theirs.map(code));
                delta_e.push(ciede2000(ours, theirs));
                delta_l.push(ours[0] - theirs[0]);
            }
            let errors = statistics_of(ours.len(), 1, &delta_e, &delta_l).unwrap();
            let limits = if prefix == 0 {
                Class::Pointwise
            } else {
                Class::Spatial
            }
            .limits();
            assert!(
                errors.mean <= limits.mean
                    && errors.max <= limits.worst_block // Also bounds every possible 16 × 16 mean, including a clipped grid.
                    && errors.p99 <= limits.p99
                    && errors.mean_delta_l.abs() <= limits.mean_delta_l
            );
            eprintln!("Auto grid {format:?}, prefix {prefix}: {errors:?}");
            for field in luxforge_core::auto_tone::FIELDS {
                let difference = (gpu_result["values"][field].as_f64().unwrap()
                    - reference_result["values"][field].as_f64().unwrap())
                .abs();
                assert!(
                    difference <= if field == "exposure" { 0.0200001 } else { 2. },
                    "{field}: {difference}"
                );
            }
        }
    }
}

/// A trivial export's whole time, GPU against reference, through the owner's export lane as the
/// desktop starts it: `export.write` to its job's end, read through `job.wait`, with the moment
/// encoding began. Alternating, after one discarded export of each; the generated 24 and 60 MP
/// fixtures with Basic exposure +0.3.
#[test]
#[ignore = "release export timing on a quiet host; needs cargo xtask generate-fixtures"]
fn trivial_export_timing_gpu_against_reference() {
    use std::time::Instant;
    let adapter = host_adapter("trivial_export_timing_gpu_against_reference").expect("an adapter");
    let samples: usize = std::env::var("LUXFORGE_EXPORT_SAMPLES")
        .ok()
        .and_then(|samples| samples.parse().ok())
        .unwrap_or(7);
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/generated");
    for name in ["24mp", "60mp"] {
        let photograph = image::open(fixtures.join(format!("{name}.jpg")))
            .expect("cargo xtask generate-fixtures")
            .to_rgb8();
        let worker = Arc::new(GpuTiles::new(Some(adapter.clone()), false));
        let exports = Exports::new(&format!("timing-{name}"), Arc::clone(&worker), &photograph);
        exports.edit("edit.set-basic", json!({"exposure": 0.3}));
        let time = |file: &str, reference: bool| -> (f64, f64) {
            let mut params = json!({
                "asset_id": exports.asset, "destination": exports.dir.join(file),
                "settings": luxforge_core::ExportSettings::baseline(luxforge_core::MetadataLevel::None),
                "mutation": {"request_id": format!("export-{file}"), "actor": "test"},
            });
            if reference {
                params["reference"] = json!(true);
            }
            let started = Instant::now();
            let (queued, _) = owner_call(&exports.owner, exports.client, "export.write", params)
                .expect("an export");
            let job = queued["job_id"].clone();
            let (mut after, mut encoding) = (None, None);
            loop {
                let mut wait = json!({"job_id": job, "timeout_ms": 10_000});
                if let Some(after) = &after {
                    wait["after"] = json!(after);
                }
                let (read, _) =
                    owner_call(&exports.owner, exports.client, "job.wait", wait).expect("the job");
                let job = &read["job"];
                if encoding.is_none() && job["progress"]["message"] == "encoding" {
                    encoding = Some(started.elapsed().as_secs_f64() * 1000.0);
                }
                match job["status"].as_str() {
                    Some("queued" | "running") => after = Some(read["change"].clone()),
                    status => {
                        assert_eq!(status, Some("ready"), "{read}");
                        let total = started.elapsed().as_secs_f64() * 1000.0;
                        return (total, encoding.unwrap_or(f64::NAN));
                    }
                }
            }
        };
        let _ = (
            time("warm-gpu.jpg", false),
            time("warm-reference.jpg", true),
        );
        let (mut gpu, mut reference) = (Vec::new(), Vec::new());
        for sample in 0..samples {
            gpu.push(time(&format!("gpu-{sample}.jpg"), false));
            reference.push(time(&format!("reference-{sample}.jpg"), true));
        }
        let times = |rows: &[(f64, f64)], pick: fn(&(f64, f64)) -> f64| {
            luxforge_testbase::Distribution::of(rows.iter().map(pick))
        };
        println!(
            "TRIVIAL_EXPORT {}",
            json!({
                "source": name, "samples": samples,
                "gpu_ms": times(&gpu, |row| row.0).map(|times| times.p50),
                "reference_ms": times(&reference, |row| row.0).map(|times| times.p50),
                "gpu_encoding_at_ms": times(&gpu, |row| row.1).map(|times| times.p50),
                "reference_encoding_at_ms": times(&reference, |row| row.1).map(|times| times.p50),
                "gpu": gpu, "reference": reference, "figures": worker.figures().record(),
            })
        );
    }
}

/// What each export setting costs, GPU against reference, through the owner's export lane as the
/// desktop starts it: the built-in presets (Web, Print, Master), Optimise on and off for a
/// full-size JPEG and for a TIFF, a full-size WebP with Optimise on and off, a full-size JPEG
/// limited to halfway between its unlimited files at qualities 10 and 90, and a plain resize to
/// Web's long edge. Each configuration on a fresh owner and tile worker over the original as it
/// is, with Basic exposure +0.3, one export of each renderer kept apart as the warm-up, then
/// `LUXFORGE_EXPORT_SAMPLES` (5) of each, alternating. Per export: the wall time from
/// `export.write` to its job's end, read through `job.wait`; every progress change, so each phase's
/// span; and the file's bytes, its quality and a limit search's attempts. Per configuration: the
/// footprint before and after the warm-up, and the tile worker's figures, its peak charge among
/// them. With `LUXFORGE_EXPORT_MEMORY=gpu|reference` each configuration instead exports once on
/// that renderer and records the process's lifetime peak footprint above its footprint before
/// (`EXPORT_MEMORY`), which a process of one configuration and renderer reads as what the export
/// adds; `LUXFORGE_EXPORT_LIMIT_BYTES` then gives the limit search its limit. The generated 24 and
/// 60 MP fixtures (`LUXFORGE_GENERATED_FIXTURES`, else the checkout's) and the RAW at
/// `LUXFORGE_EXPORT_RAW` when it is set; `LUXFORGE_EXPORT_SOURCES=24mp,60mp,raw` and
/// `LUXFORGE_EXPORT_CONFIGURATIONS=NAME,...` run only those. Each configuration's figures are
/// printed as `EXPORT_SETTINGS {json}` and appended to `LUXFORGE_EXPORT_OUTPUT` when set.
#[test]
#[ignore = "release export-settings measurement on a quiet host; needs cargo xtask generate-fixtures"]
fn export_settings_measurement() {
    use std::{
        io::Write,
        time::{Duration, Instant},
    };
    let adapter = host_adapter("export_settings_measurement").expect("an adapter");
    let samples: usize = std::env::var("LUXFORGE_EXPORT_SAMPLES")
        .ok()
        .and_then(|samples| samples.parse().ok())
        .unwrap_or(5);
    let memory = std::env::var("LUXFORGE_EXPORT_MEMORY").ok();
    let only: Option<Vec<String>> = std::env::var("LUXFORGE_EXPORT_CONFIGURATIONS")
        .ok()
        .map(|names| names.split(',').map(str::to_owned).collect());
    let fixtures = std::env::var_os("LUXFORGE_GENERATED_FIXTURES").map_or_else(
        || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/generated"),
        std::path::PathBuf::from,
    );
    let mut sources = vec![
        ("24mp".to_owned(), fixtures.join("24mp.jpg")),
        ("60mp".to_owned(), fixtures.join("60mp.jpg")),
    ];
    if let Some(raw) = std::env::var_os("LUXFORGE_EXPORT_RAW") {
        sources.push(("raw".to_owned(), raw.into()));
    }
    if let Ok(names) = std::env::var("LUXFORGE_EXPORT_SOURCES") {
        sources.retain(|(source, _)| names.split(',').any(|name| name == source));
    }
    let mut output = std::env::var_os("LUXFORGE_EXPORT_OUTPUT").map(|path| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("the output file")
    });
    // Settings over a full-size, unsharpened base without metadata, or a built-in preset's own.
    let base = |format: Value| {
        let mut settings = json!({
            "size": {"fit": "full"}, "optimise": false, "sharpen": null, "metadata": "none",
            "pixels_per_inch": null, "folder": "original", "suffix": "",
        });
        for (key, value) in format.as_object().expect("an object") {
            settings[key] = value.clone();
        }
        settings
    };
    let jpeg = |quality: u8, optimise: bool| {
        base(
            json!({"format": "jpeg", "quality": quality, "chroma": "444", "limit_bytes": null,
            "optimise": optimise}),
        )
    };
    // A built-in preset's settings, as `export.presets.list` answers them, with `patch` over them.
    let preset = |id: &str, patch: Value| json!({"preset": id, "patch": patch});
    let configurations: Vec<(&str, Value, &str)> = vec![
        ("jpeg", jpeg(90, false), "jpg"),
        ("jpeg-optimised", jpeg(90, true), "jpg"),
        ("web", preset("luxforge.web", json!({})), "jpg"),
        ("print", preset("luxforge.print", json!({})), "jpg"),
        ("master", preset("luxforge.master", json!({})), "tif"),
        (
            "master-uncompressed",
            preset("luxforge.master", json!({"optimise": false})),
            "tif",
        ),
        (
            "webp",
            base(json!({"format": "webp", "quality": 80, "limit_bytes": null})),
            "webp",
        ),
        (
            "webp-optimised",
            base(json!({"format": "webp", "quality": 80, "limit_bytes": null, "optimise": true})),
            "webp",
        ),
        ("jpeg-limited", jpeg(90, false), "jpg"),
        (
            "resized",
            {
                let mut resized = jpeg(90, false);
                resized["size"] = json!({"fit": "long_edge", "pixels": 2048});
                resized
            },
            "jpg",
        ),
    ];
    let middle = |values: Vec<f64>| luxforge_testbase::Distribution::of(values).map(|d| d.p50);
    for (source, original) in &sources {
        assert!(original.is_file(), "{} is missing", original.display());
        for (name, settings, extension) in &configurations {
            if only
                .as_ref()
                .is_some_and(|only| !only.iter().any(|only| only == name))
            {
                continue;
            }
            let mut settings = settings.clone();
            let worker = Arc::new(GpuTiles::new(Some(adapter.clone()), false));
            let exports = Exports::of(
                paths::temp_dir(&format!("export-settings-{source}-{name}")),
                original.clone(),
                Arc::clone(&worker),
            );
            exports.edit("edit.set-basic", json!({"exposure": 0.3}));
            if let Some(id) = settings.get("preset").cloned() {
                let (list, _) = owner_call(
                    &exports.owner,
                    exports.client,
                    "export.presets.list",
                    json!({}),
                )
                .expect("the presets");
                let mut preset = list["presets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|preset| preset["preset_id"] == id)
                    .expect("a built-in preset")["settings"]
                    .clone();
                for (key, value) in settings["patch"].as_object().expect("a patch") {
                    preset[key] = value.clone();
                }
                settings = preset;
            }
            let footprint = || {
                luxforge_core::resources::reading(Duration::ZERO)
                    .reading
                    .memory_bytes
            };
            let export = |file: &str, reference: bool, settings: &Value| -> Value {
                let mut params = json!({
                    "asset_id": exports.asset, "destination": exports.dir.join(file),
                    "settings": settings,
                    "mutation": {"request_id": format!("export-{file}"), "actor": "test"},
                });
                if reference {
                    params["reference"] = json!(true);
                }
                let started = Instant::now();
                let (queued, _) =
                    owner_call(&exports.owner, exports.client, "export.write", params)
                        .unwrap_or_else(|error| panic!("{source} {name}: {error}"));
                let job = queued["job_id"].clone();
                let (mut after, mut timeline) = (None, Vec::new());
                let read = loop {
                    let mut wait = json!({"job_id": job, "timeout_ms": 10_000});
                    if let Some(after) = &after {
                        wait["after"] = json!(after);
                    }
                    let (read, _) = owner_call(&exports.owner, exports.client, "job.wait", wait)
                        .expect("the job");
                    let at = started.elapsed().as_secs_f64() * 1000.0;
                    let job = &read["job"];
                    timeline.push(json!([
                        at,
                        job["progress"]["message"],
                        job["progress"]["fraction"]
                    ]));
                    match job["status"].as_str() {
                        Some("queued" | "running") => after = Some(read["change"].clone()),
                        status => {
                            assert_eq!(status, Some("ready"), "{source} {name}: {read}");
                            break job.clone();
                        }
                    }
                };
                let total = started.elapsed().as_secs_f64() * 1000.0;
                // Each phase from the first read naming it to the first naming the next.
                let mut phases: Vec<(String, f64)> = Vec::new();
                let mut previous_at = 0.0;
                for entry in &timeline {
                    let (at, message) = (entry[0].as_f64().unwrap(), &entry[1]);
                    let phase = message
                        .as_str()
                        .map(|message| message.split(' ').next().unwrap_or_default().to_owned());
                    if let Some(last) = phases.last_mut() {
                        last.1 += at - previous_at;
                    }
                    if let Some(phase) = phase
                        && phases.last().is_none_or(|(last, _)| *last != phase)
                    {
                        phases.push((phase, 0.0));
                    }
                    previous_at = at;
                }
                if let Some(last) = phases.last_mut() {
                    last.1 += total - previous_at;
                }
                let attempts = timeline
                    .iter()
                    .filter_map(|entry| {
                        entry[1]
                            .as_str()?
                            .strip_prefix("limiting ")?
                            .split('/')
                            .next()?
                            .parse::<u32>()
                            .ok()
                    })
                    .max();
                let first_progress = timeline
                    .iter()
                    .find(|entry| entry[2].as_f64().is_some_and(|fraction| fraction > 0.0))
                    .and_then(|entry| entry[0].as_f64());
                let _ = std::fs::remove_file(exports.dir.join(file));
                json!({
                    "ms": total,
                    "first_progress_ms": first_progress,
                    "phases": phases,
                    "bytes": read["result"]["bytes"], "quality": read["result"]["quality"],
                    "width": read["result"]["width"], "height": read["result"]["height"],
                    "renderer": read["result"]["renderer"], "attempts": attempts,
                    "timeline": timeline,
                })
            };
            // A limit halfway between the unlimited files at qualities 10 and 90 on the GPU, which
            // a search can always reach and which leaves it work to do.
            if *name == "jpeg-limited"
                && let Some(limit) = std::env::var("LUXFORGE_EXPORT_LIMIT_BYTES")
                    .ok()
                    .and_then(|limit| limit.parse::<u64>().ok())
            {
                settings["limit_bytes"] = json!(limit);
            } else if *name == "jpeg-limited" {
                let bytes = |quality: u8| {
                    let mut unlimited = settings.clone();
                    unlimited["quality"] = json!(quality);
                    export(
                        &format!("unlimited-{quality}.{extension}"),
                        false,
                        &unlimited,
                    )["bytes"]
                        .as_f64()
                        .expect("the file's bytes")
                };
                let (low, high) = (bytes(10), bytes(90));
                settings["limit_bytes"] = json!(((low + high) / 2.0).round().max(10_240.0) as u64);
            }
            // The memory an export adds to a process that has prepared the photograph and not
            // exported yet: the process's lifetime peak footprint after one export of the
            // renderer, above its footprint before it. An export that peaks under the process's
            // earlier peak (a RAW's development) is bounded by that peak instead.
            if let Some(renderer) = &memory {
                let context = luxforge_core::RenderContext::new();
                // The first read opens the GPU device the allocations are read from.
                let read = || luxforge_core::resources::read(&context).memory;
                let _ = read();
                let before = read();
                let row = export(
                    &format!("memory.{extension}"),
                    renderer == "reference",
                    &settings,
                );
                let after = read();
                let (Some(bytes), Some(peak_before), Some(peak_after)) =
                    (before.bytes, before.peak_bytes, after.peak_bytes)
                else {
                    panic!("this platform reports no footprint");
                };
                let record = json!({
                    "source": source, "original": original, "configuration": name,
                    "settings": settings, "renderer": renderer,
                    "footprint_before": bytes, "peak_before": peak_before,
                    "peak_after": peak_after,
                    "peak_additional_bytes": (peak_after > peak_before)
                        .then(|| peak_after - bytes),
                    "under_earlier_peak_by_at_most": (peak_after <= peak_before)
                        .then(|| peak_before - bytes),
                    "export": row, "worker": worker.figures().record(),
                });
                println!("EXPORT_MEMORY {record}");
                if let Some(output) = &mut output {
                    writeln!(output, "{record}").expect("the output is written");
                }
                continue;
            }
            let footprint_before_warm = footprint();
            let warm = [
                export(&format!("warm-gpu.{extension}"), false, &settings),
                export(&format!("warm-reference.{extension}"), true, &settings),
            ];
            let footprint_after_warm = footprint();
            let (mut gpu, mut reference) = (Vec::new(), Vec::new());
            for sample in 0..samples {
                gpu.push(export(
                    &format!("gpu-{sample}.{extension}"),
                    false,
                    &settings,
                ));
                reference.push(export(
                    &format!("reference-{sample}.{extension}"),
                    true,
                    &settings,
                ));
            }
            let summary = |rows: &[Value]| {
                let figure =
                    |key: &str| middle(rows.iter().filter_map(|row| row[key].as_f64()).collect());
                let mut phases = serde_json::Map::new();
                for row in rows {
                    for phase in row["phases"].as_array().into_iter().flatten() {
                        phases
                            .entry(phase[0].as_str().unwrap_or_default())
                            .or_insert_with(|| json!([]));
                    }
                }
                for (phase, spans) in &mut phases {
                    *spans = json!(middle(
                        rows.iter()
                            .map(|row| row["phases"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter(|entry| entry[0] == phase.as_str())
                                .filter_map(|entry| entry[1].as_f64())
                                .sum::<f64>())
                            .collect()
                    ));
                }
                json!({
                    "ms": figure("ms"), "min_ms": rows.iter().filter_map(|row| row["ms"].as_f64()).reduce(f64::min),
                    "max_ms": rows.iter().filter_map(|row| row["ms"].as_f64()).reduce(f64::max),
                    "first_progress_ms": figure("first_progress_ms"),
                    "bytes": figure("bytes"), "quality": rows.first().map(|row| row["quality"].clone()),
                    "attempts": rows.first().map(|row| row["attempts"].clone()),
                    "width": rows.first().map(|row| row["width"].clone()),
                    "height": rows.first().map(|row| row["height"].clone()),
                    "renderers": rows.iter().map(|row| row["renderer"].clone()).collect::<Vec<_>>(),
                    "phases_ms": phases,
                })
            };
            let record = json!({
                "source": source, "original": original, "configuration": name,
                "settings": settings, "samples": samples,
                "gpu": summary(&gpu), "reference": summary(&reference),
                "worker": worker.figures().record(),
                "footprint_before_warm": footprint_before_warm,
                "footprint_after_warm": footprint_after_warm,
                "warm": warm,
                "gpu_samples": gpu, "reference_samples": reference,
            });
            println!("EXPORT_SETTINGS {record}");
            if let Some(output) = &mut output {
                writeln!(output, "{record}").expect("the output is written");
            }
        }
    }
}

/// What a repair step costs a stream and a call's reads: a generated 6000 × 4000 photograph
/// carrying six Clone and Heal corrections — a far source among them — and a Basic layer, streamed
/// whole through the worker as an export streams it, then twelve point reads of the output stage
/// in one call, each its own tile. Prints each sample's wall time and the runner's tiles and repair
/// steps solved for each, one discarded warm-up first; `LUXFORGE_REPAIR_SAMPLES` sets the samples.
#[test]
#[ignore = "release timing of a repair step over a stream's tiles and a call's reads, photo-sized"]
fn repair_step_stream_and_reads_measurement() {
    use super::gpu_repair_plan_tests::{op, repair};
    use std::time::Instant;
    let adapter = host_adapter("repair_step_stream_and_reads_measurement").expect("an adapter");
    assert!(install_output_encoding());
    let samples: usize = std::env::var("LUXFORGE_REPAIR_SAMPLES")
        .ok()
        .and_then(|samples| samples.parse().ok())
        .unwrap_or(5);
    let (width, height) = (6000u32, 4000u32);
    let rgba: Vec<u8> = generated(width, height)
        .pixels()
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
        .collect();
    let source = PreviewSource::Jpeg(luxforge_core::SourceImage {
        width,
        height,
        rgba: Arc::new(rgba),
        fingerprint: "sha256:repair-step-measurement".into(),
        orientation: 1,
        capture: Default::default(),
    });
    let size = (width, height);
    let recipe = Recipe {
        layers: vec![
            repair(vec![
                op(
                    1,
                    true,
                    size,
                    &[[1500.0, 1000.0]],
                    60.0,
                    [150.0, 40.0],
                    50,
                    100,
                ),
                op(
                    2,
                    true,
                    size,
                    &[[4200.0, 2600.0]],
                    45.0,
                    [-120.0, 80.0],
                    50,
                    100,
                ),
                op(
                    3,
                    false,
                    size,
                    &[[3000.0, 800.0]],
                    50.0,
                    [0.0, 200.0],
                    50,
                    100,
                ),
                op(
                    4,
                    true,
                    size,
                    &[[800.0, 3000.0], [1100.0, 3150.0]],
                    35.0,
                    [0.0, -150.0],
                    50,
                    100,
                ),
                op(
                    5,
                    true,
                    size,
                    &[[5600.0, 600.0]],
                    40.0,
                    [-5000.0, 2800.0],
                    50,
                    100,
                ),
                op(
                    6,
                    false,
                    size,
                    &[[2500.0, 3500.0]],
                    30.0,
                    [90.0, 0.0],
                    50,
                    100,
                ),
            ]),
            Layer::new(BASIC_EFFECT, json!({"exposure": 0.3})),
        ],
        ..Recipe::default()
    };
    let stack = stack(&source, &recipe);
    let service = GpuTiles::new(Some(adapter.clone()), false);
    let client = clients(1)[0];
    let reads: Vec<Read> = (0..12u32)
        .map(|k| {
            let x = (k % 4) * width / 4 + width / 8;
            let y = (k / 4) * height / 3 + height / 6;
            point(ReadStage::Output, x, y, ReadValues::Codes)
        })
        .collect();
    let mut rows = Vec::new();
    for sample in 0..=samples {
        settle(&service, client);
        let before = service.figures();
        let started = Instant::now();
        let mut bytes = 0usize;
        for band in service
            .stream(&stack, whole(&stack), &Cancel::new())
            .expect("a GPU stream")
        {
            bytes += band
                .expect("a complete band")
                .rgba8()
                .expect("8-bit codes")
                .len();
        }
        let stream_ms = started.elapsed().as_secs_f64() * 1e3;
        assert_eq!(bytes, width as usize * height as usize * 4);
        settle(&service, client);
        let streamed = service.figures();
        let started = Instant::now();
        let (answers, _) = call(&service, client, &stack, &reads);
        let reads_ms = started.elapsed().as_secs_f64() * 1e3;
        assert_eq!(answers.len(), reads.len());
        assert!(
            answers
                .iter()
                .all(|answer| answer.answered == Answered::gpu())
        );
        settle(&service, client);
        let after = service.figures();
        // The runner's thread's encoding and its wait for the device, summed over the tiles.
        let spent = |from: &super::gpu_tiles::TileWorkerFigures,
                     to: &super::gpu_tiles::TileWorkerFigures| {
            let ms = |us: u64| us as f64 / 1e3;
            json!({
                "encode_ms": ms(to.total.encode_us - from.total.encode_us),
                "wait_ms": ms(to.total.wait_us - from.total.wait_us),
            })
        };
        let row = json!({
            "sample": sample,
            "stream_ms": stream_ms,
            "stream_runner": spent(&before, &streamed),
            "reads_runner": spent(&streamed, &after),
            "stream_tiles": streamed.tiles - before.tiles,
            "stream_repairs_solved": streamed.repairs - before.repairs,
            "reads_ms": reads_ms,
            "reads": reads.len(),
            "read_tiles": after.tiles - streamed.tiles,
            "read_repairs_solved": after.repairs - streamed.repairs,
        });
        println!("REPAIR_STEP_SAMPLE {row}");
        if sample > 0 {
            rows.push(row);
        }
    }
    let times = |key: &str| {
        luxforge_testbase::Distribution::of(rows.iter().filter_map(|row| row[key].as_f64()))
            .map(|times| json!({"p50": times.p50, "p95": times.p95}))
    };
    println!(
        "REPAIR_STEP {}",
        json!({
            "dimensions": [width, height], "adapter": adapter, "samples": samples,
            "stream_ms": times("stream_ms"), "reads_ms": times("reads_ms"),
            "rows": rows, "figures": service.figures().record(),
            "scope": "GPU tile worker on a warmed device and caches after one discarded warm-up: a whole 24 MP stage streamed in bands as an export streams it, band consumption only (no JPEG encoding), then 12 point reads of the output stage in one call",
        })
    );
}

/// A band transfers its pixels, leaving no retained tile for the subsequent ordinary read.
#[test]
#[slow]
fn a_disjoint_band_matches_a_clipped_linear_read_without_retaining_it() {
    let Some(adapter) = host_adapter("disjoint_band") else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some(adapter), false);
    let client = clients(1)[0];
    for format in [BoundaryFormat::Half, BoundaryFormat::Float] {
        let held = stack(&staged_source(format), &Recipe::default());
        let rect = Region {
            x0: 31,
            y0: STAGED.1 - 17,
            width: STAGED.0,
            height: 23,
        };
        let (done, finished) = mpsc::sync_channel(1);
        settle(&service, client);
        let before = service.figures();
        service.submit(TileCall::caller(
            client,
            Cancel::new(),
            move |tiles, cancel| {
                let mut session = tiles.session(&held, cancel);
                let stage = ReadStage::Before {
                    layer: 0,
                    mode: MaskInputMode::ColourRun,
                };
                let band = session.read_band(stage, rect)?;
                let ordinary = session.read(stage, rect, ReadValues::Linear)?;
                assert_eq!(band.answered, Answered::gpu());
                assert_eq!(band.rect.width, STAGED.0 - 31);
                assert_eq!(band.rect.height, 17);
                assert!(band == ordinary, "the band changed the linear answer");
                Ok(Value::Null)
            },
            move |result| {
                let _ = done.send(result);
            },
        ));
        finished
            .recv_timeout(HANG)
            .expect("band finishes")
            .expect("GPU read");
        settle(&service, client);
        assert_eq!(service.figures().tiles - before.tiles, 2);
    }
}

/// A grid of nearest samples in a different order from the input, including repeats and
/// a short final row. The packed read must use the requested texels at both precisions.
#[test]
#[slow]
fn packed_source_gather_matches_the_same_points_in_their_original_tiles() {
    let Some(adapter) = host_adapter("packed_source_gather") else {
        return;
    };
    assert!(install_output_encoding());
    let service = GpuTiles::new(Some(adapter), false);
    let client = clients(1)[0];
    for format in [BoundaryFormat::Half, BoundaryFormat::Float] {
        let held = stack(&staged_source(format), &Recipe::default());
        let stage = ReadStage::Before {
            layer: 0,
            mode: MaskInputMode::ColourRun,
        };
        let points: Vec<_> = (0..3 * 256 * 256 + 7u32)
            .map(|i| [(i * 71) % STAGED.0, ((i / 17) * 13) % STAGED.1])
            .collect();
        let gather = |packed: bool| {
            let (done, finished) = mpsc::sync_channel(1);
            let (send, answer) = mpsc::sync_channel(1);
            let (held, points) = (held.clone(), points.clone());
            service.submit(TileCall::caller(
                client,
                Cancel::new(),
                move |tiles, cancel| {
                    let mut session = tiles.session(&held, cancel);
                    let result = if packed {
                        let stopped = Cancel::new();
                        stopped.cancel();
                        assert!(session.gather(stage, &points, &stopped).is_err());
                        session.gather(stage, &points, cancel)?
                    } else {
                        luxforge_core::tiles::gather_tiles(&mut *session, stage, &points, cancel)?
                    };
                    let _ = send.send(result);
                    Ok(Value::Null)
                },
                move |result| {
                    let _ = done.send(result);
                },
            ));
            finished
                .recv_timeout(HANG)
                .expect("gather finishes")
                .expect("GPU gather");
            answer.recv_timeout(HANG).expect("gathered samples")
        };
        settle(&service, client);
        let before = service.figures();
        let packed = gather(true);
        settle(&service, client);
        assert_eq!(packed.answered, Some(Answered::gpu()));
        assert_eq!(
            service.figures().tiles - before.tiles,
            4,
            "draw only the packed points"
        );
        let ordinary = gather(false);
        assert_eq!(ordinary.answered, packed.answered);
        assert_eq!(ordinary.linear.len(), packed.linear.len());
        for (i, (a, b)) in ordinary.linear.iter().zip(&packed.linear).enumerate() {
            assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "point {i}");
        }
    }
}
