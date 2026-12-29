use super::{
    cube::{Cube, PROFILE_KIND},
    unit::Profile,
    *,
};
use crate::{ErrorKind, modules::PointwiseColor};
use luxforge_reference::creative as reference;

/// A table whose colours are a plain function of their place, so no two corners are alike.
fn text(size: usize, extra: &str) -> String {
    let mut text = format!("TITLE \"Test\"\n# a comment\nLUT_3D_SIZE {size}\n{extra}\n");
    let last = (size - 1) as f64;
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let [r, g, b] = [r, g, b].map(|value| value as f64 / last);
                text.push_str(&format!(
                    "{:.6} {:.6} {:.6}\n",
                    0.05 + 0.9 * r * r,
                    0.8 * g + 0.2 * b * r,
                    1.0 - (1.0 - b) * (1.0 - 0.3 * g)
                ));
            }
        }
    }
    text
}

fn artifact(text: &str) -> Arc<PreparedArtifact> {
    let bytes = Cube::parse(text).unwrap().bytes();
    Arc::new(PreparedArtifact::of_bytes(
        PROFILE_KIND,
        None,
        None,
        bytes.into(),
    ))
}

#[test]
fn the_unit_matches_the_reference() {
    for (size, extra) in [
        (2, ""),
        (5, "DOMAIN_MIN 0.1 0 -0.2\nDOMAIN_MAX 0.9 1 1.5"),
        (17, "LUT_3D_INPUT_RANGE 0.0 1.0"),
    ] {
        let artifact = artifact(&text(size, extra));
        let cube = Cube::of(&artifact).unwrap();
        let colours: Vec<[f64; 3]> = cube
            .table
            .as_chunks::<3>()
            .0
            .iter()
            .map(|rgb| rgb.map(|word| f64::from(f32::from_bits(word))))
            .collect();
        let table = reference::Table {
            size,
            low: cube.low.map(f64::from),
            high: cube.high.map(f64::from),
            colours: &colours,
        };
        for amount in [0.0, 35.0, 100.0, 200.0] {
            let unit = Profile::new("test", cube.clone(), amount);
            for pixel in [
                [0.0; 3],
                [1.0; 3],
                [0.18; 3],
                [0.5, 0.05, 0.04],
                [0.04, 0.1, 0.5],
                [0.3, 0.6, 0.001],
                [-0.1, 0.4, 1.7],
            ] {
                let mut row = [pixel];
                unit.apply_row(0, 0, &mut row);
                let expected = reference::apply(pixel.map(f64::from), &table, amount);
                for c in 0..3 {
                    assert!(
                        (f64::from(row[0][c]) - expected[c]).abs() <= 4e-6,
                        "{size} {amount} {pixel:?}: {:?} against {expected:?}",
                        row[0]
                    );
                }
            }
        }
    }
}

#[test]
fn a_file_that_is_not_one_whole_cube_is_refused() {
    let whole = text(3, "");
    assert!(Cube::parse(&whole).is_ok());
    let short = whole.trim_end().rsplit_once('\n').unwrap().0.to_owned();
    for (text, reason) in [
        (short, "26 colours"),
        (format!("{whole}0 0 0\n"), "more than"),
        (whole.replace("LUT_3D_SIZE 3", ""), "before LUT_3D_SIZE"),
        (whole.replace("3D_SIZE 3", "3D_SIZE 999"), "2 to 65"),
        (whole.replace("3D_SIZE 3", "1D_SIZE 27"), "one-dimensional"),
        (text(3, "DOMAIN_MIN 1 1 1"), "domain is empty"),
        (format!("{whole}0.1 nan 0.2\n"), "is not 3 numbers"),
        ("<xml/>".to_owned(), "no LUT_3D_SIZE"),
    ] {
        let error = Cube::parse(&text).unwrap_err();
        assert_eq!(error.kind, ErrorKind::UnsupportedInput);
        assert!(error.detail.contains(reason), "{error:?} lacks {reason}");
    }
}

#[test]
fn an_artifact_that_is_no_table_is_refused() {
    let of = |kind: &str, bytes: Vec<u8>| {
        Cube::of(&PreparedArtifact::of_bytes(kind, None, None, bytes.into()))
    };
    let whole = Cube::parse(&text(2, "")).unwrap().bytes();
    assert!(of(PROFILE_KIND, whole.clone()).is_ok());
    assert!(of("mask-alpha", whole.clone()).is_err());
    assert!(of(PROFILE_KIND, whole[..whole.len() - 4].to_vec()).is_err());
    assert!(of(PROFILE_KIND, Vec::new()).is_err());
}
