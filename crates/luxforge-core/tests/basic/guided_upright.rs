//! Guided upright through the owner (`docs/design/guided-upright.md`).
use luxforge_core::{MappingDescriptor, OwnerHandle};
use luxforge_test_macros::slow;
use luxforge_testbase::paths;
use luxforge_testkit::client::{call, mutation, open};
use serde_json::json;
use std::fs;

/// Lines on a turned and straightened photograph with values already set come out upright and level on the frame,
/// drawing them again changes nothing, and lines the sliders cannot reach change nothing either.
#[test]
#[slow]
fn guided_upright_squares_the_drawn_lines_on_the_frame() {
    let image = paths::temp_path("guided-upright.jpg");
    image::RgbImage::from_pixel(480, 320, image::Rgb([120; 3]))
        .save(&image)
        .unwrap();
    let catalog = paths::temp_catalog("guided-upright");
    let (owner, join) = OwnerHandle::start(&catalog).unwrap();
    let client = owner.register();
    let asset = open(&owner, client, &image, "test").unwrap()["asset"]["id"].clone();
    call(
        &owner,
        client,
        "edit.transform",
        json!({"asset_id":asset,"mutation":mutation(0,"turn","test"),"transform":"rotate-right"}),
    )
    .unwrap();
    call(&owner, client, "edit.set-perspective", json!({"asset_id":asset,"mutation":mutation(1,"set","test"),"horizontal":10,"vertical":-20,"rotate":2})).unwrap();
    // A crop straightened by hand turns what Perspective makes, and stays as it is.
    call(&owner, client, "edit.crop", json!({"asset_id":asset,"mutation":mutation(2,"crop","test"),"angle":3.0,"x":0.2,"y":0.2,"width":0.6,"height":0.6})).unwrap();
    // On the content, before the quarter turn: a level pair that converges and one upright.
    let lines = json!([
        [0.1, 0.2],
        [0.9, 0.25],
        [0.1, 0.85],
        [0.9, 0.8],
        [0.12, 0.1],
        [0.1, 0.9]
    ]);
    let draw = |revision, id: &str, lines: &serde_json::Value| {
        call(
            &owner,
            client,
            "edit.guided-upright",
            json!({"asset_id":asset,"mutation":mutation(revision,id,"test"),"lines":lines}),
        )
    };
    assert_eq!(draw(3, "draw", &lines).unwrap()["outcome"], "applied");
    let map: MappingDescriptor = serde_json::from_value(
        call(
            &owner,
            client,
            "render.transform",
            json!({"asset_id":asset}),
        )
        .unwrap(),
    )
    .unwrap();
    for ends in lines.as_array().unwrap().chunks(2) {
        let [a, b] = [&ends[0], &ends[1]].map(|at| {
            map.to_output_unbounded(
                at[0].as_f64().unwrap() * 480.0,
                at[1].as_f64().unwrap() * 320.0,
            )
            .unwrap()
        });
        let (across, down) = ((b.0 - a.0).abs(), (b.1 - a.1).abs());
        assert!(across.min(down) / across.max(down) < 0.003, "{a:?} {b:?}");
    }
    assert_eq!(draw(4, "again", &lines).unwrap()["outcome"], "no-op");
    let refused = draw(
        4,
        "far",
        &json!([[0.1, 0.1], [0.5, 0.9], [0.9, 0.1], [0.6, 0.9]]),
    );
    assert!(format!("{:?}", refused.unwrap_err()).contains("stronger correction"));
    let refused = draw(
        4,
        "odd",
        &json!([[0.1, 0.1], [0.1, 0.9], [0.9, 0.1], [0.9, 0.9], [0.5, 0.5]]),
    );
    assert!(format!("{:?}", refused.unwrap_err()).contains("two ends"));
    owner.disconnect(client);
    owner.stop();
    join.join().unwrap();
    for file in [image, catalog] {
        let _ = fs::remove_file(file);
    }
}
