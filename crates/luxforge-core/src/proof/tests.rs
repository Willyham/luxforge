use super::*;
use moxcms::curve_from_gamma;

/// A print-like RGB profile: sRGB's primaries drawn in towards grey, so saturated colours fall
/// outside it, on a dim warm paper.
pub(crate) fn print_profile() -> Vec<u8> {
    let mut profile = ColorProfile::new_srgb();
    profile.cicp = None;
    profile.profile_class = ProfileClass::OutputDevice;
    let [r, g, b] = [
        &mut profile.red_colorant,
        &mut profile.green_colorant,
        &mut profile.blue_colorant,
    ];
    let mean = |a: f64, b: f64, c: f64| (a + b + c) / 3.0;
    let grey = [
        mean(r.x, g.x, b.x),
        mean(r.y, g.y, b.y),
        mean(r.z, g.z, b.z),
    ];
    for colorant in [r, g, b] {
        colorant.x = 0.5 * (colorant.x + grey[0]);
        colorant.y = 0.5 * (colorant.y + grey[1]);
        colorant.z = 0.5 * (colorant.z + grey[2]);
    }
    let curve = curve_from_gamma(1.8);
    profile.red_trc = Some(curve.clone());
    profile.green_trc = Some(curve.clone());
    profile.blue_trc = Some(curve);
    let white = profile.white_point;
    profile.media_white_point = Some(moxcms::Xyzd {
        x: white.x * 0.8,
        y: white.y * 0.8,
        z: white.z * 0.6,
    });
    profile.encode().unwrap()
}

fn shown(proof: &Proof, encoded: [f64; 3]) -> [f64; 3] {
    let mut row = [encoded.map(|value| srgb::decode(value) as f32)];
    for unit in proof.operation().units() {
        unit.apply_row(0, 0, &mut row);
    }
    row[0].map(|value| srgb::encode(f64::from(value)))
}

/// Greys and what the print holds come back as they were, a colour it cannot hold is brought in,
/// and the paper's table shows its white.
#[test]
fn a_proof_keeps_what_the_print_holds_and_draws_in_what_it_cannot() {
    let tables = ProofTables::read(&print_profile(), "file").unwrap();
    for held in [[0.0; 3], [0.5; 3], [1.0; 3], [0.55, 0.5, 0.45]] {
        let print = shown(&tables.plain, held);
        for (a, b) in print.iter().zip(held) {
            assert!((a - b).abs() < 0.01, "{held:?} {print:?}");
        }
    }
    let red = shown(&tables.plain, [1.0, 0.0, 0.0]);
    assert!(red[0] < 0.95 && red[1] > 0.3, "{red:?}");
    let paper = shown(&tables.paper, [1.0; 3]);
    assert!(paper[0] > paper[2] + 0.05 && paper[0] < 0.97, "{paper:?}");
    assert_ne!(tables.plain, tables.paper);
}

/// A file that is no profile, and a profile of nothing that prints, are refused by name.
#[test]
fn a_file_that_cannot_be_proofed_is_refused() {
    for bytes in [&b"not a profile"[..], &[0_u8; 4096]] {
        let error = ProofTables::read(bytes, "file").unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::UnsupportedInput);
    }
    let mut grey = ColorProfile::new_gray_with_gamma(2.2);
    grey.profile_class = ProfileClass::OutputDevice;
    assert!(ProofTables::read(&grey.encode().unwrap(), "file").is_err());
}
