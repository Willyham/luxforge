//! Auto colour fringes through the owner (`docs/design/lateral-fringes.md`).
use luxforge_core::OwnerHandle;
use luxforge_test_macros::slow;
use luxforge_testbase::paths;
use luxforge_testkit::client::{call, mutation, open};
use serde_json::json;
use std::{fs, path::PathBuf};

/// Soft tiles whose red lies `corner` pixels outward at the corners, or a flat grey.
fn photo(label: &str, corner: Option<f64>) -> PathBuf {
    let path = paths::temp_path(&format!("auto-fringes-{label}.png"));
    let shade = |x: f64, y: f64| {
        let (u, v) = (0.9 * x + 0.43 * y, 0.9 * y - 0.43 * x);
        128.0 + 70.0 * (4.0 * (u / 7.0).sin()).tanh() * (4.0 * (v / 9.0).cos()).tanh()
    };
    image::RgbImage::from_fn(960, 640, |x, y| {
        let Some(corner) = corner else {
            return image::Rgb([120; 3]);
        };
        let (x, y) = (f64::from(x) - 479.5, f64::from(y) - 319.5);
        let inward = 1.0 - corner / 480f64.hypot(320.0);
        let green = shade(x, y) as u8;
        image::Rgb([shade(x * inward, y * inward) as u8, green, green])
    })
    .save(&path)
    .unwrap();
    path
}

#[test]
#[slow]
fn auto_colour_fringes_sets_the_shifts_alone_and_repeats_as_a_no_op() {
    let (image, flat) = (photo("owner", Some(1.5)), photo("flat", None));
    let catalog = paths::temp_catalog("auto-fringes-owner");
    let (owner, join) = OwnerHandle::start(&catalog).unwrap();
    let client = owner.register();
    let asset = open(&owner, client, &image, "test").unwrap()["asset"]["id"].clone();
    call(&owner, client, "edit.set-detail", json!({"asset_id":asset,"mutation":mutation(0,"set","test"),"sharpening":30,"blue-shift":9})).unwrap();
    let found = call(
        &owner,
        client,
        "query.auto-colour-fringes",
        json!({"asset_id":asset}),
    )
    .unwrap();
    // 1.5 pixels of a half-diagonal of 577.
    let red = found["red-shift"].as_f64().unwrap();
    assert!((red - 26.0).abs() < 2.0, "{found}");
    assert_eq!(found["blue-shift"], 0.0, "{found}");
    for (revision, outcome) in [(1, "applied"), (2, "no-op")] {
        let applied = call(
            &owner,
            client,
            "edit.auto-colour-fringes",
            json!({"asset_id":asset,"mutation":mutation(revision,&format!("auto-{revision}"),"test")}),
        )
        .unwrap();
        assert_eq!(applied["outcome"], outcome);
    }
    let state = call(&owner, client, "asset.state", json!({"asset_id":asset})).unwrap();
    let entry = call(
        &owner,
        client,
        "history.inspect",
        json!({"asset_id":asset,"entry_id":state["current_entry"]["id"]}),
    )
    .unwrap();
    let payload = &entry["snapshot"]["recipe"]["layers"][0]["payload"];
    assert_eq!(payload["sharpening"], 30.0);
    assert_eq!(payload["red-shift"], found["red-shift"]);
    assert!(payload.get("blue-shift").is_none(), "{payload}");

    let asset = open(&owner, client, &flat, "test").unwrap()["asset"]["id"].clone();
    let refused = call(
        &owner,
        client,
        "edit.auto-colour-fringes",
        json!({"asset_id":asset,"mutation":mutation(0,"flat","test")}),
    )
    .unwrap_err();
    assert!(
        format!("{refused:?}").contains("too little fine detail"),
        "{refused:?}"
    );
    owner.disconnect(client);
    owner.stop();
    join.join().unwrap();
    for file in [image, flat, catalog] {
        let _ = fs::remove_file(file);
    }
}
