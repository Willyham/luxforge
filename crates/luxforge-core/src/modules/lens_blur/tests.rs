use super::{depth::DEPTH_KIND, unit::LensBlur, *};
use crate::{
    modules::{Parallelism, Planes, PlanesMut, Region, SpatialUnit, Stage},
    render::spatial::{SpatialPlan, TileScratch, Tiling, fill_planes, plane_pixel, run_tile},
};
use luxforge_reference::{SplitMix64, lens_blur as reference};
use luxforge_test_macros::slow;

const STAGE: Stage = Stage {
    width: 181,
    height: 122,
};

/// A near subject over a far ground that rises, and noise for a photo.
fn scene() -> (Vec<[f32; 3]>, Vec<u16>, (u32, u32)) {
    let mut random = SplitMix64(7);
    let pixels = (0..STAGE.width * STAGE.height)
        .map(|_| std::array::from_fn(|_| random.next_range(0.0, 1.0) as f32))
        .collect();
    let size = (31, 21);
    let depth = (0..size.0 * size.1)
        .map(|i| {
            let (x, y) = (i % size.0, i / size.0);
            if (10..18).contains(&x) && y > 5 {
                52000
            } else {
                (y * 1300) as u16
            }
        })
        .collect();
    (pixels, depth, size)
}

fn artifact(cells: &[u16], size: (u32, u32)) -> PreparedArtifact {
    let bytes: Vec<u8> = cells.iter().flat_map(|c| c.to_le_bytes()).collect();
    PreparedArtifact::of_bytes(DEPTH_KIND, Some(size.0), Some(size.1), bytes.into())
}

fn unit(values: [f64; 3], stage: Stage) -> LensBlur {
    let (_, cells, size) = scene();
    let map = DepthMap::of(&artifact(&cells, size)).unwrap();
    LensBlur::new("map", map, values, stage, false).unwrap()
}

fn whole(unit: &LensBlur, pixels: &[[f32; 3]]) -> Vec<[f32; 3]> {
    let all = Region::whole(STAGE);
    let input: Vec<f32> = (0..3)
        .flat_map(|c| pixels.iter().map(move |p| p[c]))
        .collect();
    let mut output = vec![0.0; input.len()];
    let mut scratch = vec![0.0; (unit.scratch_bytes(STAGE) / 4) as usize];
    unit.apply(
        &Planes::new(STAGE, all, &input).unwrap(),
        &mut PlanesMut::new(STAGE, all, &mut output).unwrap(),
        None,
        &mut scratch,
        Parallelism::Pool,
    )
    .unwrap();
    let n = pixels.len();
    (0..n)
        .map(|i| [output[i], output[n + i], output[2 * n + i]])
        .collect()
}

/// The unit against the independent reference: one level and two, focused near and far.
#[slow]
#[test]
fn the_unit_matches_the_reference() {
    let (pixels, cells, size) = scene();
    let photo: Vec<[f64; 3]> = pixels.iter().map(|p| p.map(f64::from)).collect();
    for values in [[60.0, 80.0, 10.0], [100.0, 10.0, 0.0]] {
        // The second on a larger share of the diagonal, so its radius needs two levels.
        for radius in [None, Some(40.0)] {
            let mut unit = unit(values, STAGE);
            if let Some(radius) = radius {
                unit.set_radius(radius);
            }
            let out = whole(&unit, &pixels);
            let settings = reference::Settings {
                radius: f64::from(unit.radius),
                focus: values[1] / 100.0,
                range: values[2] / 100.0,
            };
            let expected = reference::render(
                &photo,
                (STAGE.width as usize, STAGE.height as usize),
                &cells,
                (size.0 as usize, size.1 as usize),
                settings,
            );
            let worst = out
                .iter()
                .zip(&expected)
                .flat_map(|(a, b)| (0..3).map(move |c| (f64::from(a[c]) - b[c]).abs()))
                .fold(0.0, f64::max);
            assert!(worst < 2e-5, "{values:?} {radius:?}: {worst}");
            assert_ne!(out, pixels);
        }
    }
}

#[test]
fn a_tile_is_the_same_bits_as_the_whole_frame() {
    let (pixels, ..) = scene();
    let mut held = unit([100.0, 80.0, 10.0], STAGE);
    held.set_radius(18.0);
    let expected = whole(&held, &pixels);
    let operation = SpatialOperation::new(vec![Arc::new(held)]).unwrap();
    let plan = SpatialPlan::new(&operation, STAGE, Tiling::Fixed(50)).unwrap();
    let mut scratch = TileScratch::for_plan(&plan);
    for tile in plan.tiles() {
        let (region, values) = run_tile(
            &plan,
            &operation,
            &[None],
            tile,
            Parallelism::Serial,
            &mut scratch,
            &crate::Cancel::never(),
            |region, planes| {
                fill_planes(region, planes, Parallelism::Serial, |x, y| {
                    Ok(pixels[(y * STAGE.width + x) as usize])
                })
            },
        )
        .unwrap();
        for y in tile.y0..tile.y1() {
            for x in tile.x0..tile.x1() {
                let at = (y * STAGE.width + x) as usize;
                assert_eq!(plane_pixel(region, values, x, y), expected[at], "{x}, {y}");
            }
        }
    }
}

/// What is in focus keeps its exact pixels away from anything nearer.
#[test]
fn what_is_in_focus_is_untouched() {
    let (pixels, ..) = scene();
    let out = whole(&unit([100.0, 79.3, 10.0], STAGE), &pixels);
    let at = |x: u32, y: u32| (y * STAGE.width + x) as usize;
    assert_eq!(out[at(82, 90)], pixels[at(82, 90)]);
    assert_ne!(out[at(20, 10)], pixels[at(20, 10)]);
}

#[test]
fn the_reach_of_the_largest_photo_fits_the_halo() {
    let stage = Stage {
        width: 40_000,
        height: 12_800,
    };
    for amount in 1..=100 {
        let unit = unit([f64::from(amount), 50.0, 0.0], stage);
        assert!(
            unit.halo(stage) <= crate::modules::MAX_SPATIAL_HALO,
            "{amount}"
        );
    }
}

#[test]
fn a_payload_is_read_exactly() {
    let module = LensBlurModule::new();
    let id = artifact(&[1, 2], (2, 1)).id;
    let good = json!({"depth": id.as_str(), "amount": 40.0, "focus": 50.0, "range": 10.0});
    let check = |payload: &Value| module.validate_payload(LENS_BLUR_EFFECT, EFFECT_FORMAT, payload);
    check(&good).unwrap();
    check(&json!({})).unwrap();
    for (field, value) in [
        ("amount", json!(101.0)),
        ("depth", json!("")),
        ("extra", json!(1)),
    ] {
        let mut bad = good.clone();
        bad[field] = value;
        check(&bad).unwrap_err();
    }
}
