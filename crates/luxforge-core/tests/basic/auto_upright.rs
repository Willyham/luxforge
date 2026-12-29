//! Auto upright through the owner (`docs/design/auto-upright.md`).
use luxforge_core::OwnerHandle;
use luxforge_test_macros::slow;
use luxforge_testbase::paths;
use luxforge_testkit::client::{call, mutation, open};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

/// Bars that a Vertical of `keystone` stands up, or a flat grey.
fn photo(label: &str, keystone: Option<f64>) -> PathBuf {
    let path = paths::temp_path(&format!("auto-upright-{label}.jpg"));
    let image = image::RgbImage::from_fn(480, 320, |x, y| {
        let code = keystone.map_or(120, |keystone| {
            let (x, y) = (f64::from(x) - 239.5, f64::from(y) - 159.5);
            let across = x / (1.0 + keystone / 400.0 * y / 240.0);
            if (across / 45.0).rem_euclid(1.0) < 0.4 {
                50
            } else {
                200
            }
        });
        image::Rgb([code; 3])
    });
    image::codecs::jpeg::JpegEncoder::new_with_quality(fs::File::create(&path).unwrap(), 100)
        .encode_image(&image)
        .unwrap();
    path
}

fn perspective(owner: &OwnerHandle, client: luxforge_core::ClientId, asset: &Value) -> Value {
    let state = call(owner, client, "asset.state", json!({"asset_id":asset})).unwrap();
    let entry = call(
        owner,
        client,
        "history.inspect",
        json!({"asset_id":asset,"entry_id":state["current_entry"]["id"]}),
    )
    .unwrap();
    entry["snapshot"]["recipe"]["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|layer| layer["effect_id"] == "luxforge.perspective")
        .map_or(Value::Null, |layer| layer["payload"].clone())
}

#[test]
#[slow]
fn auto_upright_leaves_horizontal_allows_for_the_crop_and_repeats_as_a_no_op() {
    let image = photo("owner", Some(40.0));
    let flat = photo("flat", None);
    let catalog = paths::temp_catalog("auto-upright-owner");
    let (owner, join) = OwnerHandle::start(&catalog).unwrap();
    let client = owner.register();
    let asset = open(&owner, client, &image, "test").unwrap()["asset"]["id"].clone();
    call(&owner, client, "edit.set-perspective", json!({"asset_id":asset,"mutation":mutation(0,"set","test"),"horizontal":10,"vertical":-20})).unwrap();
    let found = call(
        &owner,
        client,
        "query.auto-upright",
        json!({"asset_id":asset}),
    )
    .unwrap();
    let vertical = found["vertical"].as_i64().unwrap();
    // The unit tests hold the search to its accuracy; these unsmoothed bars flatten its peak.
    assert!((vertical - 40).abs() <= 6, "{found}");
    let applied = call(
        &owner,
        client,
        "edit.auto-upright",
        json!({"asset_id":asset,"mutation":mutation(1,"auto","test")}),
    )
    .unwrap();
    assert_eq!(applied["outcome"], "applied");
    assert_eq!(
        perspective(&owner, client, &asset),
        json!({"horizontal":10,"vertical":vertical})
    );
    let repeat = call(
        &owner,
        client,
        "edit.auto-upright",
        json!({"asset_id":asset,"mutation":mutation(2,"again","test")}),
    )
    .unwrap();
    assert_eq!(repeat["outcome"], "no-op");
    call(&owner, client, "edit.crop", json!({"asset_id":asset,"mutation":mutation(2,"crop","test"),"angle":3.0,"x":0.2,"y":0.2,"width":0.6,"height":0.6})).unwrap();
    call(
        &owner,
        client,
        "edit.full-upright",
        json!({"asset_id":asset,"mutation":mutation(3,"full","test")}),
    )
    .unwrap();
    // The bars have no level to go by, so Full puts Horizontal back to nothing.
    assert_eq!(
        perspective(&owner, client, &asset),
        json!({"vertical":vertical,"rotate":-3.0})
    );

    let asset = open(&owner, client, &flat, "test").unwrap()["asset"]["id"].clone();
    let refused = call(
        &owner,
        client,
        "edit.auto-upright",
        json!({"asset_id":asset,"mutation":mutation(0,"flat","test")}),
    )
    .unwrap_err();
    assert!(
        format!("{refused:?}").contains("no upright lines"),
        "{refused:?}"
    );
    owner.disconnect(client);
    owner.stop();
    join.join().unwrap();
    for file in [image, flat, catalog] {
        let _ = fs::remove_file(file);
    }
}
