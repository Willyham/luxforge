//! The tile runner on a device of its own, on this host's adapter (`docs/design/gpu-preview.md`,
//! "Qualifying a program"): the window of the source it holds cuts what the whole source cuts, a
//! run past its budget creates nothing, a lost device answers `device-lost`, and an adapter it was
//! not asked for is never opened in the place of one it was. Its bit-for-bit identity with the photo
//! surface's own tiles, over the core's stacks, is the desktop's test (`app::gpu_tiles_tests`).
//!
//! A test with no adapter prints that it was skipped and asserts nothing: it is not GPU evidence,
//! whatever `cargo test` counts it as.
use super::super::tests::{SIDE, held, identity};
use super::super::{GpuBoundary, GpuRegion, TexelMap};
use super::*;
use luxforge_reference::srgb;
use luxforge_test_macros::slow;

/// This host's default adapter, the one the headless tests draw on, by its backend and name;
/// `None`, having printed that `test` was skipped, without one.
fn host_adapter(test: &str) -> Option<(String, String)> {
    let (_, _, info) = super::super::headless::device(test, wgpu::Limits::default())?;
    Some((format!("{:?}", info.backend), info.name))
}

/// A runner on this host's default adapter, its adapter printed; `None` without one.
fn runner(test: &str) -> Option<TileRunner> {
    let (backend, name) = host_adapter(test)?;
    let runner = TileRunner::open(&backend, &name)
        .unwrap_or_else(|refusal| panic!("{test}: no runner on {backend} {name:?}: {refusal:?}"));
    eprintln!("{test}: the runner's adapter {:?}", runner.adapter());
    Some(runner)
}

/// The identity's plan of the `size` cut of `source` at `origin`, drawn as a tile of its stage
/// is: a region plan of the stage over its own boundary, its texels at the cut's origin.
fn cut_plan(source: &GpuSource, origin: (u32, u32), size: (u32, u32), version: u64) -> GpuPlan {
    let boundary =
        GpuBoundary::derived(source, Derivation::Cut { origin }, size.0, size.1, version)
            .expect("a derived boundary");
    GpuPlan {
        boundary,
        texels: TexelMap {
            origin: [origin.0 as f32, origin.1 as f32],
            step: [1.0, 1.0],
        },
        steps: vec![GpuStep::colour(identity())],
        region: Some(GpuRegion {
            rect: [origin.0, origin.1, origin.0 + size.0, origin.1 + size.1],
            stage: source.stage(),
            full_stage: source.stage(),
        }),
        lights: Vec::new(),
        lean: false,
    }
}

/// Codes of every channel that vary along both axes, so a texel read from the wrong place is told
/// apart: `width` × `height` pixels, four bytes each.
fn codes(width: u32, height: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            rgba.extend([
                ((x * 7 + y * 3) % 256) as u8,
                ((x * 2 + y * 11 + 5) % 256) as u8,
                ((x ^ y) % 256) as u8,
                255,
            ]);
        }
    }
    rgba
}

/// The held texel of a crop window of `width` × `height` that content pixel `(x, y)` shows under
/// EXIF `orientation`.
fn viewed(orientation: u8, (width, height): (u32, u32), x: u32, y: u32) -> (u32, u32) {
    let (w, h) = (width - 1, height - 1);
    match orientation {
        1 => (x, y),
        2 => (w - x, y),
        3 => (w - x, h - y),
        4 => (x, h - y),
        5 => (y, x),
        6 => (y, h - x),
        7 => (w - y, h - x),
        _ => (w - y, x),
    }
}

fn run_codes(
    runner: &mut TileRunner,
    plan: &GpuPlan,
    source: &GpuSource,
    window: [u32; 4],
) -> Vec<u8> {
    match runner.run(plan, source, window, TileEnd::Codes) {
        Ok(TilePixels::Codes(codes)) => codes,
        other => panic!("the codes of {window:?}: {other:?}"),
    }
}

fn run_linear(
    runner: &mut TileRunner,
    plan: &GpuPlan,
    source: &GpuSource,
    window: [u32; 4],
) -> Vec<[f32; 3]> {
    match runner.run(plan, source, window, TileEnd::Linear) {
        Ok(TilePixels::Linear(values)) => values,
        other => panic!("the linear values of {window:?}: {other:?}"),
    }
}

/// The bits of every channel, so a NaN and the sign of a zero count.
fn bits(values: &[[f32; 3]]) -> Vec<[u32; 3]> {
    values.iter().map(|value| value.map(f32::to_bits)).collect()
}

/// The bytes of the window of the source `runner` holds, checked against its figures: what it
/// holds between runs is that window, its slot and the readback copies its tiles left.
fn window_held(runner: &TileRunner) -> u64 {
    let window = runner.window.as_ref().map_or(0, |(_, bytes)| *bytes);
    let slot = runner.slot.as_ref().map_or(0, |slot| slot.bytes);
    assert_eq!(runner.in_flight(), 0, "no tile in flight between runs");
    assert_eq!(
        runner.figures().in_use,
        window + slot + runner.spare(),
        "the window, the slot and the spare readback copies"
    );
    window
}

/// A runner holds a window of the source and cuts from it what the whole source cuts, bit for bit,
/// codes and linear values alike: a JPEG's codes over a window away from every edge, and a RAW's
/// planes, viewed from a crop window of them through every orientation. Each pixel is the
/// identity's of its own content pixel: a JPEG code's linear value held as the nearest half float,
/// a RAW's `f32` as it is. The window held is the window's texels alone, kept for the next run of
/// the same window and let go for another.
#[test]
fn a_window_of_the_source_cuts_what_the_whole_source_cuts() {
    let test = "a_window_of_the_source_cuts_what_the_whole_source_cuts";
    let Some(mut runner) = runner(test) else {
        return;
    };
    let (width, height) = (300u32, 200u32);
    let rgba = codes(width, height);
    let source = GpuSource::codes(1, Arc::new(rgba.clone()), width, height).expect("a source");
    let rect = [100u32, 60, 120, 90];
    let origin = (120u32, 70u32);
    let plan = cut_plan(&source, origin, (SIDE, SIDE), 1);
    let whole = [0, 0, width, height];
    let from_whole = run_codes(&mut runner, &plan, &source, whole);
    assert_eq!(
        window_held(&runner),
        source.bytes(),
        "the whole source held"
    );
    let from_window = run_codes(&mut runner, &plan, &source, rect);
    assert_eq!(from_window, from_whole, "a JPEG's codes");
    assert_eq!(
        window_held(&runner),
        u64::from(rect[2] * rect[3] * 4),
        "the window's texels alone"
    );
    let windowed = source.window(rect).expect("a window");
    assert_eq!(
        run_codes(&mut runner, &plan, &windowed, rect),
        from_whole,
        "a window handed as one"
    );
    let linear_whole = run_linear(&mut runner, &plan, &source, whole);
    let linear_window = run_linear(&mut runner, &plan, &source, rect);
    assert_eq!(bits(&linear_window), bits(&linear_whole), "a JPEG's values");
    for index in 0..(SIDE * SIDE) as usize {
        let (x, y) = (
            origin.0 + index as u32 % SIDE,
            origin.1 + index as u32 / SIDE,
        );
        let at = ((y * width + x) * 4) as usize;
        let values = [0, 1, 2].map(|channel| held(rgba[at + channel]));
        assert_eq!(
            linear_window[index].map(f32::to_bits),
            values.map(f32::to_bits),
            "({x}, {y})"
        );
        let codes = values.map(|value| srgb::code(f64::from(value)));
        assert_eq!(
            from_window[index * 4..index * 4 + 4],
            [codes[0], codes[1], codes[2], 255],
            "({x}, {y})"
        );
    }
    // A RAW's planes: a 300 × 200 crop window of 320 × 210 base planes, viewed through each
    // orientation, a window of the content stage and a cut inside it.
    let base = (320u32, 210u32);
    let crop = [12u32, 5, 300, 200];
    let plane = (base.0 * base.1) as usize;
    let value = |channel: usize, x: u32, y: u32| {
        (channel as f32 + 1.0) * 0.001 * (x as f32) + 0.0007 * (y as f32) - 0.05 * channel as f32
    };
    let mut planes = vec![0f32; 3 * plane];
    for channel in 0..3 {
        for y in 0..base.1 {
            for x in 0..base.0 {
                planes[channel * plane + (y * base.0 + x) as usize] = value(channel, x, y);
            }
        }
    }
    let planes = Arc::new(planes);
    for orientation in 1..=8u8 {
        let version = 10 + u64::from(orientation);
        let source = GpuSource::planes(version, Arc::clone(&planes), base, crop, orientation)
            .expect("a viewed source");
        let stage = source.stage();
        let rect = [stage.0 / 2 - 50, stage.1 / 2 - 40, 100, 80];
        let origin = (rect[0] + 10, rect[1] + 8);
        let plan = cut_plan(&source, origin, (SIDE, SIDE), version);
        let whole = [0, 0, stage.0, stage.1];
        let from_whole = run_linear(&mut runner, &plan, &source, whole);
        let from_window = run_linear(&mut runner, &plan, &source, rect);
        assert_eq!(
            bits(&from_window),
            bits(&from_whole),
            "orientation {orientation}"
        );
        assert_eq!(
            window_held(&runner),
            u64::from(rect[2] * rect[3] * 12),
            "orientation {orientation}: the window's planes alone"
        );
        let codes = run_codes(&mut runner, &plan, &source, rect);
        assert_eq!(
            codes,
            run_codes(&mut runner, &plan, &source, whole),
            "orientation {orientation}"
        );
        for index in 0..(SIDE * SIDE) as usize {
            let (x, y) = (
                origin.0 + index as u32 % SIDE,
                origin.1 + index as u32 / SIDE,
            );
            let (hx, hy) = viewed(orientation, (crop[2], crop[3]), x, y);
            let values = [0, 1, 2].map(|channel| value(channel, crop[0] + hx, crop[1] + hy));
            assert_eq!(
                from_window[index].map(f32::to_bits),
                values.map(f32::to_bits),
                "orientation {orientation}: ({x}, {y})"
            );
            let expected = values.map(|value| srgb::code(f64::from(value)));
            assert_eq!(
                codes[index * 4..index * 4 + 3],
                expected,
                "orientation {orientation}: ({x}, {y})"
            );
        }
    }
    eprintln!("{test}: {:?}", runner.figures());
}

/// A paged source's level 0 read a window at a time ([`SourceReader`]): reads the held window
/// alone, and the run cuts from it bit for bit what a source holding every plane cuts; a window
/// filled with its own planes ([`GpuSource::filled`]) cuts the same; and a read that fails uploads
/// nothing, so the run names the source missing.
#[test]
fn paged_source_render_windows_read_a_window_at_a_time_cut_what_the_whole_source_cuts() {
    struct Reader {
        planes: Arc<Vec<f32>>,
        width: u32,
        height: u32,
        reads: std::sync::Mutex<Vec<[u32; 4]>>,
        fail: bool,
    }
    impl crate::SourceReader for Reader {
        fn read(&self, rect: [u32; 4]) -> Option<Arc<dyn AsRef<[f32]> + Send + Sync>> {
            self.reads.lock().unwrap().push(rect);
            if self.fail {
                return None;
            }
            let [x, y, width, height] = rect;
            let plane = (self.width * self.height) as usize;
            let mut window = Vec::with_capacity((width * height * 3) as usize);
            for channel in 0..3 {
                for row in y..y + height {
                    let at = channel * plane + (row * self.width + x) as usize;
                    window.extend_from_slice(&self.planes[at..at + width as usize]);
                }
            }
            Some(Arc::new(window))
        }
    }
    let test = "paged_source_render_windows_read_a_window_at_a_time_cut_what_the_whole_source_cuts";
    let Some(mut runner) = runner(test) else {
        return;
    };
    let (width, height) = (300u32, 200u32);
    let plane = (width * height) as usize;
    let mut planes = vec![0f32; 3 * plane];
    for (index, value) in planes.iter_mut().enumerate() {
        let (channel, at) = (index / plane, (index % plane) as u32);
        *value = (channel as f32 + 1.0) * 0.001 * (at % width) as f32
            + 0.0007 * (at / width) as f32
            - 0.3;
    }
    let planes = Arc::new(planes);
    let whole = GpuSource::planes(
        5,
        Arc::clone(&planes),
        (width, height),
        [0, 0, width, height],
        1,
    )
    .expect("whole planes");
    let reader = Arc::new(Reader {
        planes: Arc::clone(&planes),
        width,
        height,
        reads: std::sync::Mutex::new(Vec::new()),
        fail: false,
    });
    let paged = GpuSource::reading(5, (width, height), reader.clone()).expect("a stage");
    let rect = [150u32, 90, 120, 80];
    let origin = (160u32, 100u32);
    let plan = cut_plan(&whole, origin, (SIDE, SIDE), 5);
    let expected = run_linear(&mut runner, &plan, &whole, [0, 0, width, height]);
    let read = run_linear(&mut runner, &plan, &paged, rect);
    assert_eq!(bits(&read), bits(&expected), "read a window at a time");
    assert_eq!(
        *reader.reads.lock().unwrap(),
        vec![rect],
        "the window alone, once"
    );
    assert_eq!(window_held(&runner), u64::from(rect[2] * rect[3] * 12));
    let filled = {
        let held = GpuSource::paged(5, (width, height))
            .expect("a stage")
            .window(rect)
            .expect("inside");
        let planes = crate::SourceReader::read(&*reader, rect).expect("read");
        let planes: Vec<f32> = (*planes).as_ref().to_vec();
        held.filled(Arc::new(planes)).expect("its own planes")
    };
    let from_filled = run_linear(&mut runner, &plan, &filled, rect);
    assert_eq!(
        bits(&from_filled),
        bits(&expected),
        "a window filled with its planes"
    );

    let failing = GpuSource::reading(
        6,
        (width, height),
        Arc::new(Reader {
            planes,
            width,
            height,
            reads: std::sync::Mutex::new(Vec::new()),
            fail: true,
        }),
    )
    .expect("a stage");
    let plan = cut_plan(&failing, origin, (SIDE, SIDE), 6);
    match runner.run(&plan, &failing, rect, TileEnd::Linear) {
        Err(TileFailure::Plan(GpuFallback::SourceMissing)) => {}
        other => panic!("a failed read uploads nothing: {other:?}"),
    }
}

/// A run whose charge passes [`GPU_TILE_BUDGET`] is refused with what it asked for, having created
/// and compiled nothing — no window held, no sequence compiled, nothing ever charged — and the
/// charge is the run's every texture and buffer: a whole 8192-pixel JPEG's window of codes, its
/// boundary of half floats, its output and its readback copy, and three buffers of the
/// smallest size; read back as linear values, its output and readback copy 16 bytes a texel each.
/// A run within the budget then draws, and a second of the same window and shape reuses both.
#[test]
fn a_tile_runner_refuses_past_its_budget_before_creating_anything() {
    let test = "a_tile_runner_refuses_past_its_budget_before_creating_anything";
    let Some(mut runner) = runner(test) else {
        return;
    };
    let side = runner.device.limits().max_texture_dimension_2d.min(8192);
    // Zeroed and never read: the run is refused before any of it is uploaded.
    let rgba = vec![0u8; side as usize * side as usize * 4];
    let source = GpuSource::codes(1, Arc::new(rgba), side, side).expect("a source");
    let whole = [0, 0, side, side];
    let plan = cut_plan(&source, (0, 0), (side, side), 1);
    let charge = runner
        .charge(&plan, &source, whole, TileEnd::Linear)
        .expect("a charge");
    let pixels = u64::from(side) * u64::from(side);
    assert_eq!(charge, pixels * (4 + 8 + 16 + 16) + 3 * MIN_BUFFER);
    if charge <= GPU_TILE_BUDGET {
        eprintln!("skipped: a device of {side} px textures holds no run past the budget");
        return;
    }
    assert_eq!(
        runner.run(&plan, &source, whole, TileEnd::Linear),
        Err(TileFailure::Budget {
            requested: charge,
            budget: GPU_TILE_BUDGET,
        })
    );
    assert_eq!(
        TileFailure::Budget {
            requested: charge,
            budget: GPU_TILE_BUDGET
        }
        .code(),
        "tiles-budget"
    );
    assert_eq!(
        runner.figures(),
        TileFigures::default(),
        "nothing held, charged or compiled"
    );
    assert!(runner.window.is_none());
    assert_eq!(runner.sequences.len(), 0);
    let small = cut_plan(&source, (0, 0), (SIDE, SIDE), 2);
    let window = [0, 0, SIDE, SIDE];
    let charge = runner
        .charge(&small, &source, window, TileEnd::Codes)
        .expect("a charge");
    let codes = run_codes(&mut runner, &small, &source, window);
    assert_eq!(codes.len(), (SIDE * SIDE * 4) as usize);
    let figures = runner.figures();
    assert_eq!(
        (figures.peak, figures.compiles, figures.runs),
        (charge, 1, 1)
    );
    assert_eq!(window_held(&runner), u64::from(SIDE * SIDE * 4));
    // Where the tile's time went: its own times are the total's, a second tile's added to them.
    let first = figures.last;
    assert_eq!(figures.total, first, "one tile's times");
    assert!(first.encode_us + first.wait_us > 0, "{first:?}");
    run_codes(&mut runner, &small, &source, window);
    let figures = runner.figures();
    let mut both = first;
    both.add(&figures.last);
    assert_eq!(figures.total, both, "the tiles' times summed");
    assert_eq!(
        (figures.uploads, figures.slots),
        (1, 1),
        "the window and the slot held for the second tile of the same window and shape"
    );
    eprintln!("{test}: first {first:?}, second {:?}", figures.last);
    runner.release();
    assert_eq!(runner.figures().in_use, 0);
}

/// Tiles submitted two at a time over one window read back, in any order, the bytes each draws on
/// its own on a runner of its own, the window uploaded once and the slot created once for tiles of
/// one shape and again for another; a third tile is refused while two are in flight, having
/// created nothing; and abandoning the tiles in flight lets go of what they hold.
#[test]
fn tiles_in_flight_read_back_what_each_draws_alone() {
    let test = "tiles_in_flight_read_back_what_each_draws_alone";
    let (Some(mut runner), Some(mut alone)) = (runner(test), runner(test)) else {
        return;
    };
    let (width, height) = (300u32, 200u32);
    let source =
        GpuSource::codes(1, Arc::new(codes(width, height)), width, height).expect("a source");
    let band = [0, 40, width, 120];
    let plans: Vec<GpuPlan> = [(0, 50), (64, 50), (128, 60), (200, 70)]
        .into_iter()
        .enumerate()
        .map(|(at, origin)| {
            let size = if at < 3 {
                (SIDE, SIDE)
            } else {
                (SIDE / 2, SIDE)
            };
            cut_plan(&source, origin, size, at as u64 + 1)
        })
        .collect();
    let expected: Vec<Vec<u8>> = plans
        .iter()
        .map(|plan| run_codes(&mut alone, plan, &source, band))
        .collect();
    let codes = |pixels| match pixels {
        Ok(TilePixels::Codes(codes)) => codes,
        other => panic!("{test}: {other:?}"),
    };
    let first = runner
        .submit(&plans[0], &source, band, TileEnd::Codes)
        .expect("the first tile");
    let second = runner
        .submit(&plans[1], &source, band, TileEnd::Codes)
        .expect("the second tile");
    assert_eq!(runner.in_flight(), 2);
    let figures = runner.figures();
    assert_eq!(
        runner.submit(&plans[2], &source, band, TileEnd::Codes),
        Err(TileFailure::PIPELINE_FAILED),
        "a third tile waits for one of two in flight"
    );
    assert_eq!(runner.figures(), figures, "nothing created for it");
    // Read back out of order: the second first, the first still the first's.
    assert_eq!(codes(runner.finish(second)), expected[1]);
    let third = runner
        .submit(&plans[2], &source, band, TileEnd::Codes)
        .expect("the third tile");
    assert_eq!(codes(runner.finish(first)), expected[0]);
    // Another shape refits the slot while the third is in flight.
    let fourth = runner
        .submit(&plans[3], &source, band, TileEnd::Codes)
        .expect("the fourth tile");
    assert_eq!(codes(runner.finish(third)), expected[2]);
    assert_eq!(codes(runner.finish(fourth)), expected[3]);
    assert_eq!(runner.finish(fourth), Err(TileFailure::PIPELINE_FAILED));
    let figures = runner.figures();
    assert_eq!(
        (
            figures.runs,
            figures.uploads,
            figures.slots,
            figures.in_flight
        ),
        (4, 1, 2, 0),
        "{figures:?}"
    );
    assert_eq!(window_held(&runner), u64::from(band[2] * band[3] * 4));
    // Abandoned in flight: nothing they held stays.
    runner
        .submit(&plans[0], &source, band, TileEnd::Codes)
        .expect("a tile");
    runner.abandon();
    runner.release();
    assert_eq!(
        (runner.in_flight(), runner.figures().in_use),
        (0, 0),
        "everything let go"
    );
    eprintln!("{test}: {figures:?}");
}

/// A spatial step's program for the slot's planes: its input into a scratch plane at full
/// resolution, that plane's 4 x 4 blocks averaged into a kept one, and an apply mixing the two.
const PLANES_PROGRAM: &str = "
fn lf_tilestest_copy(at: vec2<i32>, words: u32, block: u32) {
    lf_store(at, vec4<f32>(lf_source(at), 1.0));
}

fn lf_tilestest_blocks(at: vec2<i32>, words: u32, block: u32) {
    let first = lf_origin() / 4;
    var sum = vec4<f32>(0.0);
    for (var y = 0; y < 4; y++) {
        for (var x = 0; x < 4; x++) {
            sum += lf_plane(0u, (first + at) * 4 - lf_origin() + vec2<i32>(x, y));
        }
    }
    lf_store(at, sum / 16.0);
}

fn lf_tilestest_mix(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    let texel = (lf_origin() + at) / 4 - lf_origin() / 4;
    return 0.5 * rgb + 0.5 * lf_plane(planes, texel).xyz;
}
";

/// [`cut_plan`] through a step of [`PLANES_PROGRAM`].
fn planes_plan(source: &GpuSource, origin: (u32, u32), version: u64) -> GpuPlan {
    use luxforge_gpu_types::PlaneSize as Extent;
    use spatial::{GpuApply, GpuPass, GpuPlane, GpuSpatial, PassShape, PlaneFormat, PlaneSize};
    let plane = |s| GpuPlane {
        format: PlaneFormat::Quad,
        size: PlaneSize::Extent(Extent::Reduced(s)),
        kept: false,
    };
    let pass = |kernel: &'static str, inputs: &[u32], output| GpuPass {
        kernel: kernel.into(),
        inputs: inputs.to_vec(),
        output,
        words: 0,
        source: 0,
        reads_source: inputs.is_empty(),
        shape: PassShape::Texels { span: [1, 1] },
        unit: 0,
    };
    GpuPlan {
        steps: vec![GpuStep::Spatial(Box::new(GpuSpatial {
            program: super::super::GpuProgram {
                words: vec![0],
                ..super::super::GpuProgram::new("lf_tilestest", PLANES_PROGRAM)
            },
            planes: vec![plane(1), plane(4)],
            passes: vec![
                pass("lf_tilestest_copy", &[], 0),
                pass("lf_tilestest_blocks", &[0], 1),
            ],
            applies: vec![GpuApply {
                function: "lf_tilestest_mix".into(),
                planes: vec![1],
                words: 0,
                identity: false,
            }],
            clamps: false,
            mask: None,
            halos: vec![3],
            contained: false,
            resident: Vec::new(),
            resident_key: 0,
            reads: None,
        }))],
        ..cut_plan(source, origin, (SIDE, SIDE), version)
    }
}

/// Two tiles in flight are charged everything they hold: tiles whose spatial planes fit the slot's
/// share them, kept planes and scratch pool alike, and the slot is counted once; a tile whose
/// reduced plane takes another extent, its window lying elsewhere against the plane's blocks, takes
/// a slot of its own, and the tile still in flight is charged the whole slot it drew into. Each
/// still draws what it draws alone, its passes starting from NaN in the pool.
#[test]
fn tiles_in_flight_are_charged_the_planes_they_hold() {
    let test = "tiles_in_flight_are_charged_the_planes_they_hold";
    let (Some(mut runner), Some(mut alone)) = (runner(test), runner(test)) else {
        return;
    };
    let (width, height) = (300u32, 200u32);
    let source =
        GpuSource::codes(1, Arc::new(codes(width, height)), width, height).expect("a source");
    let band = [0, 40, width, 120];
    let plans = [(0, 48), (64, 48), (130, 50)].map(|origin| planes_plan(&source, origin, 1));
    let expected = plans.each_ref().map(|plan| {
        let codes = run_codes(&mut alone, plan, &source, band);
        alone.release();
        codes
    });
    let charges = plans.each_ref().map(|plan| {
        runner
            .charge(plan, &source, band, TileEnd::Codes)
            .expect("a charge")
    });
    let window = u64::from(band[2] * band[3] * 4);
    let readback = u64::from(padded(SIDE * 4) * SIDE);
    // The planes a tile holds: 16 bytes a texel of the scratch plane and of the kept one's blocks.
    let planes = u64::from(SIDE * SIDE + (SIDE / 4) * (SIDE / 4)) * 16;
    assert!(charges[0] > window + readback + planes);
    let codes = |pixels| match pixels {
        Ok(TilePixels::Codes(codes)) => codes,
        other => panic!("{test}: {other:?}"),
    };
    runner.set_poison(true);
    let submit = |runner: &mut TileRunner, at: usize| {
        let ticket = runner
            .submit(&plans[at], &source, band, TileEnd::Codes)
            .unwrap_or_else(|failure| panic!("tile {at}: {failure:?}"));
        (ticket, runner.figures())
    };
    let (first, _) = submit(&mut runner, 0);
    let (second, two) = submit(&mut runner, 1);
    assert_eq!(two.slots, 1, "one slot serves both");
    assert_eq!(two.in_use, charges[0] + readback, "and is counted once");
    assert_eq!(codes(runner.finish(first)), expected[0]);
    let third = runner
        .submit(&plans[2], &source, band, TileEnd::Codes)
        .expect("a tile at another alignment");
    let moved = runner.figures();
    assert_eq!(moved.slots, 2, "its planes take a slot of their own");
    assert_eq!(
        moved.in_use,
        charges[2] + (charges[1] - window),
        "beside the whole slot of the tile still in flight"
    );
    assert!(moved.peak >= moved.in_use);
    assert_eq!(codes(runner.finish(second)), expected[1]);
    assert_eq!(codes(runner.finish(third)), expected[2]);
    assert_eq!(window_held(&runner), window);
    eprintln!("{test}: {moved:?}");
}

/// A device lost while the runner holds a window answers `device-lost` from then on, whether the
/// loss reached the runner's lost callback before the run began or the run itself met it: no run
/// waits for a recovery, and the window it held is let go with the device.
#[test]
#[slow]
fn a_lost_device_answers_device_lost() {
    let test = "a_lost_device_answers_device_lost";
    let lost = TileFailure::Unavailable(TileUnavailable::DeviceLost);
    let rgba = codes(128, 96);
    let source = GpuSource::codes(1, Arc::new(rgba), 128, 96).expect("a source");
    let plan = cut_plan(&source, (16, 8), (SIDE, SIDE), 1);
    let window = [16, 8, SIDE, SIDE];
    // Lost through its callback before the run.
    let Some(mut first) = runner(test) else {
        return;
    };
    run_codes(&mut first, &plan, &source, window);
    first.simulate_device_loss();
    assert!(first.lost(), "the lost callback ran");
    assert_eq!(first.run(&plan, &source, window, TileEnd::Codes), Err(lost));
    assert_eq!(first.figures().in_use, 0, "nothing held of a lost device");
    assert_eq!(
        first.run(&plan, &source, window, TileEnd::Linear),
        Err(lost)
    );
    assert_eq!(lost.code(), "tiles-unavailable");
    // Destroyed with no poll after it, so the run itself meets the loss.
    let Some(mut second) = runner(test) else {
        return;
    };
    run_codes(&mut second, &plan, &source, window);
    second.device.destroy();
    assert_eq!(
        second.run(&plan, &source, window, TileEnd::Codes),
        Err(lost)
    );
    assert!(second.lost(), "the run's wait reached the lost callback");
    assert_eq!(
        second.run(&plan, &source, window, TileEnd::Codes),
        Err(lost)
    );
    assert_eq!(second.figures().in_use, 0);
}

/// An adapter the host does not offer under the backend and name asked for is refused by name —
/// the window's adapter under another backend's name, or another name on its backend — naming
/// what was asked for and what the host offers, and never opened in its place; a launch that
/// refused the GPU stage opens nothing at all; the adapter asked for opens.
#[test]
fn an_adapter_mismatch_is_refused_by_name() {
    let test = "an_adapter_mismatch_is_refused_by_name";
    let Some((backend, name)) = host_adapter(test) else {
        return;
    };
    let offered = adapters::enumerate(wgpu::Backends::from_env().unwrap_or(wgpu::Backends::all()));
    let other = ["Metal", "Vulkan", "Dx12", "Gl"]
        .into_iter()
        .find(|other| adapters::matching(&offered, other, &name).is_none());
    let mut asked = vec![(backend.clone(), "No such adapter".to_owned())];
    asked.extend(other.map(|other| (other.to_owned(), name.clone())));
    for (asked_backend, asked_name) in &asked {
        let refusal = TileRunner::open(asked_backend, asked_name)
            .expect_err("an adapter the host does not offer");
        assert_eq!(refusal.reason, TileUnavailable::AdapterMismatch);
        assert_eq!(refusal.reason.as_str(), "adapter-mismatch");
        for named in [asked_backend, asked_name, &backend, &name] {
            assert!(
                refusal.detail.contains(named.as_str()),
                "{named} in {}",
                refusal.detail
            );
        }
        eprintln!("{test}: {}", refusal.detail);
    }
    let refusal = TileRunner::open_with(
        true,
        &backend,
        &name,
        wgpu::Backends::all(),
        &super::test_limits(),
    )
    .expect_err("a refused launch");
    assert_eq!(refusal.reason, TileUnavailable::Refused);
    let runner = TileRunner::open(&backend, &name).expect("the adapter asked for");
    assert_eq!(
        (
            runner.adapter().backend.as_str(),
            runner.adapter().name.as_str()
        ),
        (backend.as_str(), name.as_str())
    );
    eprintln!("{test}: the runner's adapter {:?}", runner.adapter());
}

/// What the runner cannot draw is refused before anything is created: a boundary of texels rather
/// than a cut, a cut of another source, a cut that leaves the window it is asked to hold, a window
/// that leaves the source, and clipping marks, whose colours are not codes; and a resident source
/// whose pixels were let go is `source-missing` until a window of it is held.
#[test]
fn only_a_cut_of_its_source_inside_its_window_runs() {
    let test = "only_a_cut_of_its_source_inside_its_window_runs";
    let Some(mut runner) = runner(test) else {
        return;
    };
    let failed = Err(TileFailure::Plan(GpuFallback::PipelineFailed));
    let rgba = Arc::new(codes(128, 96));
    let source = GpuSource::codes(1, Arc::clone(&rgba), 128, 96).expect("a source");
    let plan = cut_plan(&source, (16, 8), (SIDE, SIDE), 1);
    let window = [16, 8, SIDE, SIDE];
    let texels = GpuPlan {
        boundary: GpuBoundary::from_linear(
            super::super::BoundaryFormat::Half,
            SIDE,
            SIDE,
            1,
            std::iter::repeat_n([0.5; 4], (SIDE * SIDE) as usize),
        )
        .expect("a boundary of texels"),
        ..plan.clone()
    };
    let another = GpuSource::codes(2, Arc::clone(&rgba), 128, 96).expect("another source");
    let marked = GpuPlan {
        steps: vec![
            GpuStep::colour(identity()),
            GpuStep::Clipping(super::super::ClipMarks {
                shadows: true,
                highlights: true,
                shadow_below: 0.0,
                highlight_from: 1.0,
                palette: [[0, 0, 255, 255], [255, 0, 0, 255], [255, 0, 255, 255]],
            }),
        ],
        ..plan.clone()
    };
    for (what, plan, source, window) in [
        ("texels", &texels, &source, window),
        ("another source", &plan, &another, window),
        ("a cut past the window", &plan, &source, [20, 8, SIDE, SIDE]),
        (
            "a window past the source",
            &plan,
            &source,
            [16, 8, 120, SIDE],
        ),
        ("clipping marks", &marked, &source, window),
    ] {
        assert_eq!(
            runner.run(plan, source, window, TileEnd::Codes),
            failed,
            "{what}"
        );
    }
    assert_eq!(
        runner.figures(),
        TileFigures::default(),
        "nothing held or compiled"
    );
    let resident = source.resident();
    assert_eq!(
        runner.run(&plan, &resident, window, TileEnd::Codes),
        Err(TileFailure::Plan(GpuFallback::SourceMissing))
    );
    let codes = run_codes(&mut runner, &plan, &source, window);
    assert_eq!(
        run_codes(&mut runner, &plan, &resident, window),
        codes,
        "the window held serves its resident source"
    );
}

/// The compile cache keeps at most its bound, the least recently found or kept evicted first.
#[test]
fn the_compile_cache_keeps_the_most_recently_run_sequences_within_its_bound() {
    let mut cache = Lru::new(TILE_PIPELINE_CACHE);
    for key in 0..TILE_PIPELINE_CACHE {
        cache.insert(key, key * 10);
    }
    assert_eq!(cache.find(|key| *key == 0), Some(&0), "found, so used now");
    cache.insert(TILE_PIPELINE_CACHE, 0);
    assert_eq!(cache.len(), TILE_PIPELINE_CACHE);
    assert!(cache.find(|key| *key == 0).is_some(), "used since");
    assert!(
        cache.find(|key| *key == 1).is_none(),
        "the least recently used"
    );
    assert!(cache.find(|key| *key == TILE_PIPELINE_CACHE).is_some());
}

/// A runner moves to the thread that owns it.
#[test]
fn a_tile_runner_moves_to_its_thread() {
    fn sent<T: Send>() {}
    sent::<TileRunner>();
}

/// The CPU's sums of one cut, `Σ_y w_y · (Σ_x w_x · v)` in ascending order in `f32`, over `values`,
/// a `width`-wide stage's linear values, each clamped to `[0, 1]` first, NaN taken to 0.
fn resampled(
    values: &[[f32; 3]],
    width: u32,
    columns: &[resample::ResampleTaps],
    rows: &[resample::ResampleTaps],
) -> Vec<[f32; 3]> {
    let mut sums = Vec::new();
    for row in rows {
        for column in columns {
            let mut sum = [0.0f32; 3];
            for (dy, row_weight) in row.weights.iter().enumerate() {
                let mut across = [0.0f32; 3];
                for (dx, weight) in column.weights.iter().enumerate() {
                    let at =
                        (row.first as usize + dy) * width as usize + column.first as usize + dx;
                    for channel in 0..3 {
                        let value = values[at][channel];
                        let held = if value > 0.0 { value.min(1.0) } else { 0.0 };
                        across[channel] += weight * held;
                    }
                }
                for channel in 0..3 {
                    sum[channel] += row_weight * across[channel];
                }
            }
            sums.push(sum);
        }
    }
    sums
}

/// The 16-bit code of a linear value: the count of the test reference's thresholds at or below it,
/// clamped first.
fn code16(thresholds: &[f32], value: f32) -> u16 {
    let value = if value > 0.0 { value.min(1.0) } else { 0.0 };
    thresholds.partition_point(|threshold| *threshold <= value) as u16
}

/// Lanczos-3 taps of `to` output pixels along a side of `from`, narrowed to `f32`.
fn lanczos_taps(from: u32, to: u32) -> Vec<resample::ResampleTaps> {
    if from == to {
        return (0..to)
            .map(|first| resample::ResampleTaps {
                first,
                weights: vec![1.0],
            })
            .collect();
    }
    let scale = f64::from(from) / f64::from(to);
    let kernel = |x: f64| {
        if x == 0.0 {
            1.0
        } else if x.abs() >= 3.0 {
            0.0
        } else {
            let pi = std::f64::consts::PI * x;
            3.0 * pi.sin() * (pi / 3.0).sin() / (pi * pi)
        }
    };
    (0..to)
        .map(|index| {
            let centre = (f64::from(index) + 0.5) * scale;
            let first = (centre - 3.0 * scale).floor().max(0.0) as u32;
            let end = ((centre + 3.0 * scale).ceil() as u32).min(from);
            let weights: Vec<f64> = (first..end)
                .map(|k| kernel((f64::from(k) + 0.5 - centre) / scale))
                .collect();
            let sum: f64 = weights.iter().sum();
            resample::ResampleTaps {
                first,
                weights: weights.iter().map(|weight| (weight / sum) as f32).collect(),
            }
        })
        .collect()
}

/// A resampled stream on the runner: identity tiles write a RAW's planes into the held output
/// stage; cuts of it kept at its size read those values back encoded exactly at 8 and 16 bits, two
/// in flight; and cuts of a reduction to odd sizes read back the CPU's `f32` sums within one code.
/// The stage and every cut are charged within the budget, a cut is refused with no stage held, and
/// letting the stage go lets go of its bytes.
#[test]
fn a_resampled_stream_reads_back_the_held_stage_resampled_and_encoded() {
    let test = "a_resampled_stream_reads_back_the_held_stage_resampled_and_encoded";
    let Some(mut runner) = runner(test) else {
        return;
    };
    let thresholds = resample::reference_wide_encoding();
    let (width, height) = (300u32, 200u32);
    let value = |channel: usize, x: u32, y: u32| {
        (channel as f32 + 1.0) * 0.0031 * (x as f32) + 0.0041 * (y as f32) - 0.05 * channel as f32
    };
    let plane = (width * height) as usize;
    let mut planes = vec![0f32; 3 * plane];
    let mut values = Vec::with_capacity(plane);
    for y in 0..height {
        for x in 0..width {
            let pixel = [0, 1, 2].map(|channel| value(channel, x, y));
            for (channel, value) in pixel.iter().enumerate() {
                planes[channel * plane + (y * width + x) as usize] = *value;
            }
            values.push(pixel);
        }
    }
    let source = GpuSource::planes(
        1,
        Arc::new(planes),
        (width, height),
        [0, 0, width, height],
        1,
    )
    .expect("a source");
    let full = [lanczos_taps(width, width), lanczos_taps(height, height)];
    let cut = |columns, rows, depth| resample::ResampleCut {
        columns,
        rows,
        depth,
        sharpen: None,
    };
    assert_eq!(
        runner.submit_resample(&cut(
            &full[0],
            &full[1][..4],
            resample::ResampleDepth::Eight
        )),
        Err(TileFailure::PIPELINE_FAILED),
        "no stage held"
    );
    runner.hold_output((width, height)).expect("the stage held");
    let stage_bytes = u64::from(width * height) * 16;
    assert_eq!(runner.figures().stage_bytes, stage_bytes);
    let side = 64;
    for y0 in (0..height).step_by(side as usize) {
        for x0 in (0..width).step_by(side as usize) {
            let size = (side.min(width - x0), side.min(height - y0));
            let plan = cut_plan(&source, (x0, y0), size, 1);
            let rect = [x0, y0, x0 + size.0, y0 + size.1];
            let ticket = runner
                .submit_to(
                    &plan,
                    &source,
                    [x0, y0, size.0, size.1],
                    TileInput::Source,
                    TileOutput::Held { rect },
                )
                .expect("a tile into the held stage");
            runner.finish_stage(ticket).expect("drawn");
        }
    }
    // Kept at its size: the values themselves, encoded once.
    let at = |x: u32, y: u32| values[(y * width + x) as usize];
    for range in runner.resample_cuts(&full[0], &full[1], 0).expect("cuts") {
        let (columns, rows) = (
            &full[0][range.columns.start as usize..range.columns.end as usize],
            &full[1][range.rows.start as usize..range.rows.end as usize],
        );
        let wide = runner
            .submit_resample(&cut(columns, rows, resample::ResampleDepth::Sixteen))
            .expect("a cut");
        let narrow = runner
            .submit_resample(&cut(columns, rows, resample::ResampleDepth::Eight))
            .expect("a second cut in flight");
        let Ok(TilePixels::Codes16(wide)) = runner.finish(wide) else {
            panic!("16-bit codes");
        };
        let Ok(TilePixels::Codes(narrow)) = runner.finish(narrow) else {
            panic!("8-bit codes");
        };
        let mut index = 0;
        for y in range.rows.clone() {
            for x in range.columns.clone() {
                let pixel = at(x, y);
                let expected = pixel.map(|value| code16(&thresholds, value));
                assert_eq!(
                    wide[index * 4..index * 4 + 4],
                    [expected[0], expected[1], expected[2], u16::MAX],
                    "({x}, {y}) at 16 bits"
                );
                let expected = pixel.map(|value| srgb::code(f64::from(value)));
                assert_eq!(
                    narrow[index * 4..index * 4 + 4],
                    [expected[0], expected[1], expected[2], 255],
                    "({x}, {y}) at 8 bits"
                );
                index += 1;
            }
        }
    }
    // Reduced to odd sizes: the CPU's sums within one code.
    let reduced = [lanczos_taps(width, 97), lanczos_taps(height, 61)];
    for range in runner
        .resample_cuts(&reduced[0], &reduced[1], 0)
        .expect("cuts")
    {
        let (columns, rows) = (
            &reduced[0][range.columns.start as usize..range.columns.end as usize],
            &reduced[1][range.rows.start as usize..range.rows.end as usize],
        );
        let ticket = runner
            .submit_resample(&cut(columns, rows, resample::ResampleDepth::Sixteen))
            .expect("a cut");
        let Ok(TilePixels::Codes16(codes)) = runner.finish(ticket) else {
            panic!("16-bit codes");
        };
        for (index, sum) in resampled(&values, width, columns, rows).iter().enumerate() {
            for channel in 0..3 {
                let (gpu, cpu) = (
                    codes[index * 4 + channel],
                    code16(&thresholds, sum[channel]),
                );
                assert!(gpu.abs_diff(cpu) <= 1, "{index}: {gpu} against {cpu}");
            }
            assert_eq!(codes[index * 4 + 3], u16::MAX);
        }
    }
    let figures = runner.figures();
    assert!(figures.peak <= GPU_TILE_BUDGET);
    assert!(figures.peak >= stage_bytes);
    runner.release_output();
    runner.release();
    assert_eq!(
        runner.figures().stage_bytes,
        resample::WIDE_BYTES,
        "the thresholds alone kept"
    );
    eprintln!("{test}: {figures:?}");
}

/// One axis's Gaussian weights of `sigma`, `⌈3σ⌉` taps a side, summing to one.
fn gaussian(sigma: f64) -> Vec<f32> {
    let radius = (3.0 * sigma).ceil() as i64;
    let raw: Vec<f64> = (-radius..=radius)
        .map(|k| (-((k * k) as f64) / (2.0 * sigma * sigma)).exp())
        .collect();
    let sum: f64 = raw.iter().sum();
    raw.iter().map(|weight| (weight / sum) as f32).collect()
}

/// `codes`, a `width` × `height` output of opaque RGBA codes up to `top`, sharpened on the CPU in
/// `f64` as the design states it: the luma's unsharp mask by `weights` across and down, clamped to
/// the edge, its change rounded half away from zero and held so no channel clips.
fn sharpened_on_cpu(
    codes: &[u32],
    (width, height): (u32, u32),
    weights: &[f32],
    amount: f64,
    top: f64,
) -> Vec<u32> {
    let (w, h) = (width as i64, height as i64);
    let r = (weights.len() / 2) as i64;
    let at = |x: i64, y: i64| ((y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) * 4) as usize;
    let luma = |i: usize| {
        0.2126 * f64::from(codes[i])
            + 0.7152 * f64::from(codes[i + 1])
            + 0.0722 * f64::from(codes[i + 2])
    };
    let mut out = codes.to_vec();
    for y in 0..h {
        for x in 0..w {
            let mut blurred = 0.0;
            for dy in -r..=r {
                for dx in -r..=r {
                    blurred += f64::from(weights[(dy + r) as usize])
                        * f64::from(weights[(dx + r) as usize])
                        * luma(at(x + dx, y + dy));
                }
            }
            let own = at(x, y);
            let high = amount * (luma(own) - blurred);
            let rgb = [codes[own], codes[own + 1], codes[own + 2]].map(f64::from);
            let low = -rgb.iter().copied().fold(f64::MAX, f64::min);
            let room = top - rgb.iter().copied().fold(0.0, f64::max);
            let change = (high.signum() * (high.abs() + 0.5).floor()).clamp(low, room);
            for channel in 0..3 {
                out[own + channel] = (rgb[channel] + change) as u32;
            }
        }
    }
    out
}

/// Output sharpening in the resample sweep's cuts: a held stage resampled to an odd size, then cut
/// in bands and across at arbitrary edges, each cut computed `r` pixels wider and its interior
/// sharpened, reads back, assembled, what the whole unsharpened output sharpened on the CPU reads,
/// within one code, at 8 and at 16 bits: no seam at any cut's edge, and the image's edges clamped.
#[test]
#[slow]
fn sharpened_cuts_read_their_neighbours_across_every_cut_edge() {
    let test = "sharpened_cuts_read_their_neighbours_across_every_cut_edge";
    let Some(mut runner) = runner(test) else {
        return;
    };
    let (width, height) = (160u32, 120u32);
    let value = |channel: usize, x: u32, y: u32| {
        // Stripes and a ramp: edges for the sharpening to find, and saturated corners.
        let stripe = if (x / 7 + y / 5).is_multiple_of(2) {
            0.6
        } else {
            0.1
        };
        (stripe + 0.002 * x as f32 * (channel as f32 + 1.0) - 0.003 * y as f32).clamp(-0.1, 1.2)
    };
    let plane = (width * height) as usize;
    let mut planes = vec![0f32; 3 * plane];
    for y in 0..height {
        for x in 0..width {
            for channel in 0..3 {
                planes[channel * plane + (y * width + x) as usize] = value(channel, x, y);
            }
        }
    }
    let source = GpuSource::planes(
        1,
        Arc::new(planes),
        (width, height),
        [0, 0, width, height],
        1,
    )
    .expect("a source");
    runner.hold_output((width, height)).expect("the stage held");
    let side = 64;
    for y0 in (0..height).step_by(side as usize) {
        for x0 in (0..width).step_by(side as usize) {
            let size = (side.min(width - x0), side.min(height - y0));
            let plan = cut_plan(&source, (x0, y0), size, 1);
            let rect = [x0, y0, x0 + size.0, y0 + size.1];
            let ticket = runner
                .submit_to(
                    &plan,
                    &source,
                    [x0, y0, size.0, size.1],
                    TileInput::Source,
                    TileOutput::Held { rect },
                )
                .expect("a tile into the held stage");
            runner.finish_stage(ticket).expect("drawn");
        }
    }
    let output = (97u32, 71u32);
    let taps = [
        lanczos_taps(width, output.0),
        lanczos_taps(height, output.1),
    ];
    let weights = gaussian(1.25);
    let radius = (weights.len() / 2) as u32;
    let amount = 1.7f32;
    for (depth, top) in [
        (resample::ResampleDepth::Eight, 255.0),
        (resample::ResampleDepth::Sixteen, 65535.0),
    ] {
        // Read a rectangle of the output back, sharpened or not, as opaque RGBA codes.
        let mut read = |columns: std::ops::Range<u32>,
                        rows: std::ops::Range<u32>,
                        sharpen: bool|
         -> Vec<u32> {
            let (outer_columns, outer_rows) = if sharpen {
                (
                    resample::extended(&columns, radius, output.0 as usize),
                    resample::extended(&rows, radius, output.1 as usize),
                )
            } else {
                (columns.clone(), rows.clone())
            };
            let cut = resample::ResampleCut {
                columns: &taps[0][outer_columns.start as usize..outer_columns.end as usize],
                rows: &taps[1][outer_rows.start as usize..outer_rows.end as usize],
                depth,
                sharpen: sharpen.then(|| resample::CutSharpen {
                    weights: &weights,
                    amount,
                    interior: [
                        columns.start - outer_columns.start,
                        rows.start - outer_rows.start,
                        columns.len() as u32,
                        rows.len() as u32,
                    ],
                }),
            };
            let ticket = runner.submit_resample(&cut).expect("a cut");
            match runner.finish(ticket) {
                Ok(TilePixels::Codes(codes)) => codes.into_iter().map(u32::from).collect(),
                Ok(TilePixels::Codes16(codes)) => codes.into_iter().map(u32::from).collect(),
                other => panic!("codes, not {other:?}"),
            }
        };
        let plain = read(0..output.0, 0..output.1, false);
        let mut assembled = vec![0u32; plain.len()];
        for rows in [0..23, 23..24, 24..71] {
            for columns in [0..40, 40..41, 41..97] {
                let codes = read(columns.clone(), rows.clone(), true);
                let across = columns.len();
                for (line, y) in rows.clone().enumerate() {
                    let at = (y as usize * output.0 as usize + columns.start as usize) * 4;
                    assembled[at..at + across * 4]
                        .copy_from_slice(&codes[line * across * 4..(line + 1) * across * 4]);
                }
            }
        }
        let expected = sharpened_on_cpu(&plain, output, &weights, f64::from(amount), top);
        let worst = assembled
            .iter()
            .zip(&expected)
            .map(|(gpu, cpu)| gpu.abs_diff(*cpu))
            .max()
            .unwrap();
        assert!(worst <= 1, "{depth:?}: a code {worst} from the CPU's");
        assert_ne!(
            assembled, plain,
            "{depth:?}: the sharpening changed nothing"
        );
    }
    runner.release_output();
    runner.release();
}
