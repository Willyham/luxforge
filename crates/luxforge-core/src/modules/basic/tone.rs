//! The Basic module's Tone unit: Contrast, Highlights, Shadows, Whites and Blacks, composed as one
//! frozen global luminance curve (`docs/design/basic-tone.md`). This file is the
//! `f32` production transcription of that document and of the independent `f64` reference at
//! `crates/luxforge-reference/src/tone.rs`; the three must be read together, and every
//! constant here is named identically to the constant of the same name there.
//!
//! Everything that does not depend on the pixel is precomputed once, in `f64`, in the constructor:
//! the Contrast logistic's slope, its endpoint normalization and negative Contrast's reflection
//! weight `kappa`, the Highlights/Shadows odds-bias exponentials `e^(+-k)`, and the Whites/Blacks
//! endpoint remap's intercept and inverse gap. The per-pixel work in `apply_row` is plain `f32`
//! arithmetic plus, unavoidably, one `exp` for Contrast's pixel-dependent logistic argument (on
//! either side of the slider) and the sRGB encode/decode of the pixel's own luminance; nothing here
//! is clamped, matching the pointwise colour contract that the host clamps once at the end of a
//! run, not each unit.
use crate::{
    colour::{
        luma,
        srgb::{decode_f32, encode_f32},
    },
    modules::PointwiseColor,
    render::gpu::{GpuDescription, GpuProgram, GpuProgramKind},
};

/// The Tone unit's GPU program (`tone.wgsl`): Contrast's branch, the eight coefficients below, the
/// four of its domain, the lifted black and the domain ratios' roots.
pub(crate) static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_basic_tone",
    source: include_str!("tone.wgsl"),
    kind: GpuProgramKind::Colour,
    words: 16,
    enabled: true,
};

/// The curve domain's pivot: encoded mid-grey. See "Contrast" in the design doc.
const PIVOT: f32 = 0.5;

/// Contrast steepness scale: `alpha = ALPHA_MAX * |contrast| / 100`; the sign selects the curve,
/// not the exponent's sign. See "Contrast" in the design doc.
const ALPHA_MAX: f64 = 6.0;

/// Below this slope, subtracting logistic values near 0.5 loses the curve in f32. The
/// algebraically identical tanhc form keeps the extended-domain response and its zero limit.
const SMALL_ALPHA: f64 = 0.1;

fn tanhc(value: f32) -> f32 {
    let magnitude = value.abs();
    if magnitude < 0.01 {
        let square = value * value;
        1.0 + square * (-1.0 / 3.0 + square * (2.0 / 15.0))
    } else if magnitude >= 10.0 {
        // tanh(10) rounds to one in f32; avoid a backend's overflowing exp at large arguments.
        1.0 / magnitude
    } else {
        value.tanh() / value
    }
}

/// The encoded value where sRGB's linear segment ends.
const ENCODED_KNEE: f32 = 0.04045;

/// Whites/Blacks endpoint range and the crossing-prevention clamp's minimum gap. See "Whites and
/// Blacks" in the design doc.
const K_W: f64 = 0.25;
const K_B: f64 = 0.25;
const EPSILON_GAP: f64 = 0.05;

/// Highlights/Shadows odds-bias steepness scale: `k = +-K_HS * amount / 100`. See "Highlights and
/// Shadows" in the design doc.
const K_HS: f64 = 1.5;

/// Contrast, Highlights, Shadows, Whites and Blacks, composed Whites/Blacks, then
/// Highlights/Shadows, then Contrast (the frozen order) on encoded sRGB luminance, with RGB
/// reconstructed by the luminance ratio above the lifted black, in a domain: the linear luminances the curve's white
/// stands for (`docs/design/basic-local-tone.md`). Basic compiles two of these, its scene part
/// (Whites, Shadows, Highlights) in the scene white's domain and its rendered part (Blacks,
/// Contrast) in the rendered domain, where the curve's white is linear 1 and this is the frozen
/// curve exactly. All five parameters are strengths; the module never constructs this unit when
/// every one of them is neutral, except in the GPU shape.
#[derive(Debug)]
pub(super) struct Tone {
    contrast: f64,
    highlights: f64,
    shadows: f64,
    whites: f64,
    blacks: f64,
    /// Contrast: `alpha = ALPHA_MAX * |contrast| / 100`, computed once. Only read when
    /// `contrast != 0.0`; the identity branch in `contrast_stage` never reaches it otherwise.
    alpha: f32,
    small_contrast: bool,
    /// Contrast's endpoint normalization, `g(0)` and `1 / (g(1) - g(0))`, computed once in `f64`.
    contrast_g0: f32,
    contrast_inv_gap: f32,
    /// Negative Contrast's reflection weight, `kappa = 1 / sigma` with `sigma = S'(PIVOT)` the
    /// normalized logistic's pivot slope, computed once in `f64`. Only read when `contrast < 0.0`.
    contrast_kappa: f32,
    /// The odds-bias exponential `e^(-k)`, precomputed once per stage so the per-pixel path needs
    /// no `exp` call for either Shadows or Highlights.
    shadows_exp_neg_k: f32,
    highlights_exp_neg_k: f32,
    /// Whites/Blacks' endpoint-anchored linear remap, `y = (x - bp) / (wp - bp)`, precomputed as an
    /// intercept (`bp`, after the crossing-prevention clamp) and an inverse gap.
    blacks_bp: f32,
    whites_blacks_inv_gap: f32,
    /// The domain in `f64`, as stored: Whites/Blacks, Highlights and Contrast's white, and
    /// Shadows'.
    domain: [f64; 2],
    /// The domain's coefficients: the highlights white and its reciprocal, and the ratios that
    /// carry a luminance into Shadows' domain and back. Equal domains skip the carry.
    white: f32,
    inv_white: f32,
    to_shadows: f32,
    from_shadows: f32,
    /// Those two ratios to the power 1/2.4: what [`carry`] scales an encoded value by.
    to_shadows_root: f32,
    from_shadows_root: f32,
    /// The linear luminance black is lifted to: the curve's own output at black for a positive
    /// Blacks, exactly 0 otherwise. RGB is reconstructed above it, so the lift greys near-black
    /// noise rather than scaling it by a ratio that grows as the floor over the luminance.
    floor: f32,
}

/// The encoded value of `ratio` times the linear value `x` encodes, `encode(decode(x) * ratio)`,
/// where `root` is `ratio^(1/2.4)`. With both ends in the encoding's power segment that is a scale
/// about its offset, and with both in its linear segment a plain product; only a value the ratio
/// carries from one segment into the other takes the powers.
fn carry(x: f32, ratio: f32, root: f32) -> f32 {
    if x > ENCODED_KNEE {
        let carried = (x + 0.055) * root - 0.055;
        if carried > ENCODED_KNEE {
            return carried;
        }
    } else {
        let carried = x * ratio;
        if carried <= ENCODED_KNEE {
            return carried;
        }
    }
    encode_f32(decode_f32(x) * ratio)
}

/// The rendered domain: the curve's white is linear 1 for every stage.
pub(super) const RENDERED: [f64; 2] = [1.0, 1.0];

/// Highlights' and Whites' domain over a scene-referred input, in multiples of the scene white.
pub(super) const C_HIGHLIGHTS: f64 = 3.0;
/// Shadows' domain over a scene-referred input, in multiples of the scene white.
pub(super) const C_SHADOWS: f64 = 2.0;

/// The domain over a scene-referred input whose scene white, after every gain before the curve, is
/// `white`.
pub(super) fn scene_domain(white: f64) -> [f64; 2] {
    [C_HIGHLIGHTS * white, C_SHADOWS * white]
}

impl Tone {
    /// The unit over `domain`, the linear luminances `[highlights, shadows]` the curve's white
    /// stands for: [`RENDERED`] on a rendered input and for the rendered part.
    pub(super) fn new(
        contrast: f64,
        highlights: f64,
        shadows: f64,
        whites: f64,
        blacks: f64,
        domain: [f64; 2],
    ) -> Self {
        // Contrast: a logistic S-curve normalized to fix (0, 0) and (1, 1), built from the
        // slider's magnitude. Negative Contrast reflects its deviation from the identity, scaled by
        // kappa = 1 / sigma, sigma = S'(PIVOT) = alpha * g(PIVOT) * (1 - g(PIVOT)) / (g1 - g0) with
        // g(PIVOT) = 1/2 (see `contrast_stage`).
        let alpha = ALPHA_MAX * (contrast.abs() / 100.0);
        let g = |u: f64| 1.0 / (1.0 + (-alpha * (u - 0.5)).exp());
        let g0 = g(0.0);
        let g1 = g(1.0);
        // contrast == 0.0 makes alpha == 0.0 and so g1 - g0 == 0.0; the identity branch in
        // `contrast_stage` never reads `contrast_inv_gap` or `contrast_kappa` in that case, so 0.0
        // here is a safe, finite placeholder rather than an unused NaN/inf from dividing by zero.
        let small_contrast = contrast != 0.0 && alpha < SMALL_ALPHA;
        let (contrast_inv_gap, contrast_kappa) = if contrast == 0.0 {
            (0.0, 0.0)
        } else if small_contrast {
            let quarter = alpha / 4.0;
            let kappa = if quarter == 0.0 {
                1.0
            } else {
                quarter.tanh() / quarter
            };
            (0.0, kappa)
        } else {
            let sigma = (alpha / 4.0) / (g1 - g0);
            (1.0 / (g1 - g0), 1.0 / sigma)
        };

        // Highlights/Shadows: the odds-bias curve's exponential, one per stage.
        let k_s = K_HS * (shadows / 100.0);
        let k_h = -K_HS * (highlights / 100.0);
        let shadows_exp_neg_k = (-k_s).exp();
        let highlights_exp_neg_k = (-k_h).exp();

        // Whites/Blacks: the endpoint-anchored linear remap, with the crossing-prevention clamp
        // (provably never active over the agreed +-100 range, but evaluated unconditionally so a
        // future range change cannot silently divide by zero or invert the mapping).
        let wp = 1.0 - (whites / 100.0) * K_W;
        let bp = -(blacks / 100.0) * K_B;
        let wp = if wp - bp < EPSILON_GAP {
            bp + EPSILON_GAP
        } else {
            wp
        };

        let mut tone = Self {
            contrast,
            highlights,
            shadows,
            whites,
            blacks,
            alpha: alpha as f32,
            small_contrast,
            contrast_g0: g0 as f32,
            contrast_inv_gap: contrast_inv_gap as f32,
            contrast_kappa: contrast_kappa as f32,
            shadows_exp_neg_k: shadows_exp_neg_k as f32,
            highlights_exp_neg_k: highlights_exp_neg_k as f32,
            blacks_bp: bp as f32,
            whites_blacks_inv_gap: (1.0 / (wp - bp)) as f32,
            domain,
            white: domain[0] as f32,
            inv_white: (1.0 / domain[0]) as f32,
            to_shadows: (domain[0] / domain[1]) as f32,
            from_shadows: (domain[1] / domain[0]) as f32,
            to_shadows_root: (domain[0] / domain[1]).powf(1.0 / 2.4) as f32,
            from_shadows_root: (domain[1] / domain[0]).powf(1.0 / 2.4) as f32,
            floor: 0.0,
        };
        if blacks > 0.0 {
            tone.floor = tone.tone_luminance(0.0);
        }
        tone
    }

    /// Stage 1: Whites/Blacks, `y = (x - bp) / (wp - bp)`, both precomputed. A constant-slope
    /// remap, so its derivative never depends on `x`.
    fn whites_blacks(&self, x: f32) -> f32 {
        (x - self.blacks_bp) * self.whites_blacks_inv_gap
    }

    /// The odds-bias curve `B_k(x) = x / (x + (1 - x) * e^-k)` on `[0, 1]`, passed straight through
    /// outside it: no pole, no amplification of an already-stretched extended-domain input (see
    /// "Highlights and Shadows" in the design doc). `exp_neg_k` is the precomputed `e^(-k)`.
    fn odds_bias(x: f32, exp_neg_k: f32) -> f32 {
        if x <= 0.0 || x >= 1.0 {
            x
        } else {
            x / (x + (1.0 - x) * exp_neg_k)
        }
    }

    /// The Shadows/Highlights blend weight: `1` at `x = 0`, `0` at `x = 1`, the input clamped to
    /// `[0, 1]` first. This clamp is defensive and applies only to the weight's own input, never to
    /// the pixel value the blend below actually carries forward.
    fn blend_weight(x: f32) -> f32 {
        let clamped = x.clamp(0.0, 1.0);
        let complement = 1.0 - clamped;
        complement * complement
    }

    /// Stage 2a: Shadows, `w(x) * B_ks(x) + (1 - w(x)) * x`. Exact at both ends for every `shadows`
    /// value: `w(0) = 1, B(0) = 0` gives `y(0) = 0`; `w(1) = 0` gives `y(1) = 1`.
    fn shadows_stage(&self, x: f32) -> f32 {
        let w = Self::blend_weight(x);
        w * Self::odds_bias(x, self.shadows_exp_neg_k) + (1.0 - w) * x
    }

    /// Stage 2b: Highlights, `shadows_stage`'s construction mirrored about the pivot's midpoint
    /// (`x <-> 1 - x`), so it lifts/crushes the upper end with the same shape and the same
    /// exact-endpoint property.
    fn highlights_stage(&self, x: f32) -> f32 {
        let mirrored = 1.0 - x;
        let w = Self::blend_weight(mirrored);
        let inner = w * Self::odds_bias(mirrored, self.highlights_exp_neg_k) + (1.0 - w) * mirrored;
        1.0 - inner
    }

    /// Stage 3: Contrast. Positive Contrast is the normalized logistic `S`; negative Contrast is
    /// `x - kappa * (S(x) - x)`, the same curve's deviation from the identity reflected and scaled
    /// so its pivot slope is the reciprocal of the positive curve's. `contrast == 0.0` is an
    /// explicit identity branch, matching the reference (the formula is a `0/0` form at
    /// `alpha = 0`, and the branch also guarantees bit-exact identity rather than a
    /// numerically-close approximation).
    fn contrast_stage(&self, x: f32) -> f32 {
        if self.contrast == 0.0 {
            return x;
        }
        let s = if self.small_contrast {
            if x == 0.0 || x == 1.0 {
                return x;
            }
            let distance = x - PIVOT;
            PIVOT + distance * tanhc((self.alpha * 0.5) * distance) / self.contrast_kappa
        } else {
            let g = 1.0 / (1.0 + (-self.alpha * (x - PIVOT)).exp());
            (g - self.contrast_g0) * self.contrast_inv_gap
        };
        if self.contrast > 0.0 {
            s
        } else {
            x - self.contrast_kappa * (s - x)
        }
    }

    /// The complete curve in the encoded working domain: Whites/Blacks, then Shadows, then
    /// Highlights, then Contrast — the frozen composition order (Shadows before Highlights, both
    /// before Contrast).
    fn tone_curve(&self, x: f32) -> f32 {
        let x = self.whites_blacks(x);
        let x = if self.to_shadows == 1.0 {
            self.shadows_stage(x)
        } else {
            let over = carry(x, self.to_shadows, self.to_shadows_root);
            carry(
                self.shadows_stage(over),
                self.from_shadows,
                self.from_shadows_root,
            )
        };
        let x = self.highlights_stage(x);
        self.contrast_stage(x)
    }

    /// The curve on a linear luminance, in the unit's domain.
    fn tone_luminance(&self, l: f32) -> f32 {
        self.white * decode_f32(self.tone_curve(encode_f32(l * self.inv_white)))
    }
}

impl PointwiseColor for Tone {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "basic.tone",
            [
                self.contrast,
                self.highlights,
                self.shadows,
                self.whites,
                self.blacks,
                self.domain[0],
                self.domain[1],
            ]
            .map(f64::to_bits),
        )
        .with_words(
            [
                self.alpha,
                self.contrast_g0,
                self.contrast_inv_gap,
                self.contrast_kappa,
                self.shadows_exp_neg_k,
                self.highlights_exp_neg_k,
                self.blacks_bp,
                self.whites_blacks_inv_gap,
                self.white,
                self.inv_white,
                self.to_shadows,
                self.from_shadows,
                self.floor,
                self.to_shadows_root,
                self.from_shadows_root,
            ]
            .map(|v| u64::from(v.to_bits())),
        )
    }

    fn apply_row(&self, _y: u32, _x0: u32, rgb: &mut [[f32; 3]]) {
        for pixel in rgb {
            let l_in = luma::rec709(*pixel);
            let l_out = self.tone_luminance(l_in);
            *pixel = luma::reconstruct_over_floor(*pixel, l_in, l_out, self.floor);
        }
    }

    /// A non-finite stored value, or a coefficient that overflowed computing it, is refused at
    /// compilation before any frame is touched.
    fn is_finite(&self) -> bool {
        self.contrast.is_finite()
            && self.highlights.is_finite()
            && self.shadows.is_finite()
            && self.whites.is_finite()
            && self.blacks.is_finite()
            && self.alpha.is_finite()
            && self.contrast_g0.is_finite()
            && self.contrast_inv_gap.is_finite()
            && self.contrast_kappa.is_finite()
            && self.shadows_exp_neg_k.is_finite()
            && self.highlights_exp_neg_k.is_finite()
            && self.blacks_bp.is_finite()
            && self.whites_blacks_inv_gap.is_finite()
            && self.floor.is_finite()
            && self.domain.iter().all(|d| d.is_finite() && *d > 0.0)
            && [
                self.white,
                self.inv_white,
                self.to_shadows,
                self.from_shadows,
                self.to_shadows_root,
                self.from_shadows_root,
            ]
            .iter()
            .all(|c| c.is_finite() && *c > 0.0)
    }

    /// The five stored values and, outside the rendered domain, the domain. Every coefficient above
    /// is a pure function of these.
    fn describe(&self) -> String {
        let domain = if self.domain == RENDERED {
            String::new()
        } else {
            format!(", domain={}/{}", self.domain[0], self.domain[1])
        };
        format!(
            "tone(contrast={:+}, highlights={:+}, shadows={:+}, whites={:+}, blacks={:+}{domain})",
            self.contrast, self.highlights, self.shadows, self.whites, self.blacks
        )
    }

    /// Contrast's branch, decided by the stored value's sign as `contrast_stage` decides it, then
    /// the fifteen `f32` coefficients the CPU unit holds: all pure functions of the values the
    /// description writes.
    fn gpu(&self) -> Option<GpuDescription> {
        let branch: u32 = if self.contrast == 0.0 {
            0
        } else if self.small_contrast {
            if self.contrast > 0.0 { 3 } else { 4 }
        } else if self.contrast > 0.0 {
            1
        } else {
            2
        };
        let mut words = vec![branch];
        words.extend(
            [
                self.alpha,
                self.contrast_g0,
                self.contrast_inv_gap,
                self.contrast_kappa,
                self.shadows_exp_neg_k,
                self.highlights_exp_neg_k,
                self.blacks_bp,
                self.whites_blacks_inv_gap,
                self.white,
                self.inv_white,
                self.to_shadows,
                self.from_shadows,
                self.floor,
                self.to_shadows_root,
                self.from_shadows_root,
            ]
            .map(f32::to_bits),
        );
        Some(GpuDescription::new(&PROGRAM, words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    fn fixture_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/basic/tone-cases.json")
    }

    #[test]
    fn the_carry_between_domains_is_the_encodings_own() {
        for ratio in [C_HIGHLIGHTS / C_SHADOWS, C_SHADOWS / C_HIGHLIGHTS] {
            let root = ratio.powf(1.0 / 2.4) as f32;
            for step in -2_000..=20_000 {
                let x = step as f32 * 1e-4;
                let linear = match f64::from(x) {
                    x if x <= 0.04045 => x / 12.92,
                    x => ((x + 0.055) / 1.055).powf(2.4),
                } * ratio;
                let exact = match linear {
                    l if l <= 0.003_130_8 => l * 12.92,
                    l => 1.055 * l.powf(1.0 / 2.4) - 0.055,
                };
                let carried = f64::from(carry(x, ratio as f32, root));
                assert!(
                    (carried - exact).abs() < 5e-7,
                    "{x} by {ratio}: {carried}, {exact}"
                );
            }
        }
    }

    #[derive(Deserialize)]
    struct FixtureParams {
        contrast: f64,
        highlights: f64,
        shadows: f64,
        whites: f64,
        blacks: f64,
    }

    #[derive(Deserialize)]
    struct ToneCase {
        label: String,
        input_linear_rgb: [f64; 3],
        params: FixtureParams,
        expected_linear_rgb: [f64; 3],
    }

    /// The frozen tolerance from `docs/design/basic-tone.md` "Frozen tolerance":
    /// `1e-5 + 1e-5 * |reference|`, in linear float.
    fn tolerance(reference: f64) -> f64 {
        1e-5 + 1e-5 * reference.abs()
    }

    /// The production `f32` unit against every case of the frozen oracle fixture
    /// `fixtures/basic/tone-cases.json`, applied to the decoded linear inputs the fixture already
    /// carries.
    ///
    /// Maximum observed error across all 92 committed cases and all three channels:
    /// `~4.99e-7` (well inside the frozen `1e-5 + 1e-5 * |reference|` tolerance), measured by this
    /// test's own `max_error` tracking and printed with `cargo test -p luxforge-core --lib --
    /// --nocapture modules::basic::tone::tests::production_matches_the_frozen_oracle_fixture_within_tolerance`.
    /// The 26 negative-Contrast cases stay within `~4.3e-7`.
    #[test]
    fn production_matches_the_frozen_oracle_fixture_within_tolerance() {
        let raw = fs::read_to_string(fixture_path()).expect("the tone-cases fixture");
        let cases: Vec<ToneCase> = serde_json::from_str(&raw).expect("valid JSON");
        assert!(cases.len() >= 92, "the committed fixture has 92 cases");
        let mut max_error = 0.0_f64;
        for case in &cases {
            let unit = Tone::new(
                case.params.contrast,
                case.params.highlights,
                case.params.shadows,
                case.params.whites,
                case.params.blacks,
                RENDERED,
            );
            let mut row = [[
                case.input_linear_rgb[0] as f32,
                case.input_linear_rgb[1] as f32,
                case.input_linear_rgb[2] as f32,
            ]];
            unit.apply_row(0, 0, &mut row);
            for (channel, expected) in case.expected_linear_rgb.iter().enumerate() {
                let actual = f64::from(row[0][channel]);
                let expected = *expected;
                let error = (actual - expected).abs();
                max_error = max_error.max(error);
                assert!(
                    error <= tolerance(expected),
                    "{}: channel {channel} actual {actual} expected {expected} error {error}",
                    case.label
                );
            }
        }
        println!("maximum observed error against the frozen fixture: {max_error}");
    }

    #[derive(Deserialize)]
    struct DomainCase {
        label: String,
        input_linear_rgb: [f64; 3],
        params: FixtureParams,
        domain: [f64; 2],
        expected_linear_rgb: [f64; 3],
    }

    /// The production unit in the scene white's domain against every case of the frozen oracle
    /// fixture `fixtures/basic/tone-domain-cases.json` (`docs/design/basic-local-tone.md`): the
    /// scene part over dim, clipping and bright developments, and the rendered part.
    #[test]
    fn production_matches_the_frozen_domain_fixture_within_tolerance() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/basic/tone-domain-cases.json");
        let raw = fs::read_to_string(path).expect("the tone domain fixture");
        let cases: Vec<DomainCase> = serde_json::from_str(&raw).expect("valid JSON");
        assert!(
            cases.len() >= 200,
            "the committed fixture has {} cases",
            cases.len()
        );
        for case in &cases {
            let p = &case.params;
            let unit = Tone::new(
                p.contrast,
                p.highlights,
                p.shadows,
                p.whites,
                p.blacks,
                case.domain,
            );
            let mut row = [case.input_linear_rgb.map(|c| c as f32)];
            unit.apply_row(0, 0, &mut row);
            for (channel, expected) in case.expected_linear_rgb.iter().enumerate() {
                let actual = f64::from(row[0][channel]);
                let error = (actual - expected).abs();
                assert!(
                    error <= tolerance(*expected),
                    "{}: channel {channel} actual {actual} expected {expected} error {error}",
                    case.label
                );
            }
        }
    }

    /// Equal domains are one scaled curve with no carry into Shadows' domain; unequal ones carry.
    #[test]
    fn the_domain_words_follow_the_domain() {
        let rendered = Tone::new(0.0, -50.0, 30.0, 0.0, 0.0, RENDERED);
        assert_eq!(
            [
                rendered.white,
                rendered.inv_white,
                rendered.to_shadows,
                rendered.from_shadows
            ],
            [1.0; 4]
        );
        let scene = Tone::new(0.0, -50.0, 30.0, 0.0, 0.0, scene_domain(0.5));
        assert_eq!(scene.domain, [1.5, 1.0]);
        assert_eq!(scene.to_shadows, 1.5);
        assert!(
            scene.describe().ends_with("domain=1.5/1)"),
            "{}",
            scene.describe()
        );
        assert!(!Tone::new(0.0, -50.0, 0.0, 0.0, 0.0, [0.0, 1.0]).is_finite());
    }

    #[test]
    fn finiteness_follows_the_stored_values_and_their_coefficients() {
        assert!(Tone::new(50.0, -50.0, 25.0, -25.0, 10.0, RENDERED).is_finite());
        assert!(Tone::new(100.0, 100.0, 100.0, 100.0, 100.0, RENDERED).is_finite());
        assert!(Tone::new(-100.0, -100.0, -100.0, -100.0, -100.0, RENDERED).is_finite());
        assert!(!Tone::new(f64::NAN, 0.0, 0.0, 0.0, 0.0, RENDERED).is_finite());
        assert!(!Tone::new(0.0, f64::INFINITY, 0.0, 0.0, 0.0, RENDERED).is_finite());
        assert!(!Tone::new(0.0, 0.0, f64::NEG_INFINITY, 0.0, 0.0, RENDERED).is_finite());
    }

    #[test]
    fn the_description_lists_all_five_values() {
        let unit = Tone::new(20.0, -10.0, 5.0, 0.0, -100.0, RENDERED);
        assert_eq!(
            unit.describe(),
            "tone(contrast=+20, highlights=-10, shadows=+5, whites=+0, blacks=-100)"
        );
        assert_ne!(
            Tone::new(1.0, 0.0, 0.0, 0.0, 0.0, RENDERED).describe(),
            Tone::new(1.001, 0.0, 0.0, 0.0, 0.0, RENDERED).describe(),
            "a value below the display precision still describes itself apart"
        );
        assert_ne!(
            Tone::new(1.0, 0.0, 0.0, 0.0, 0.0, RENDERED).describe(),
            Tone::new(2.0, 0.0, 0.0, 0.0, 0.0, RENDERED).describe(),
            "two different stored values never describe themselves the same way"
        );
    }

    /// The module never constructs this unit when every field is neutral (compile drops it
    /// entirely so the identity byte path is kept), but the unit itself is still mathematically the
    /// identity if it were: every stage's identity branch or fixed point applies. `1e-5` absorbs the
    /// extended sRGB encode/decode round trip's float noise, not an approximation of the algorithm.
    #[test]
    fn all_neutral_parameters_are_the_identity_up_to_float_noise() {
        let unit = Tone::new(0.0, 0.0, 0.0, 0.0, 0.0, RENDERED);
        let input = [[0.0_f32, 0.25, 1.0], [0.5, 0.02, 0.9], [2.0, -0.1, 0.003]];
        let mut row = input;
        unit.apply_row(0, 0, &mut row);
        for (actual, expected) in row.iter().zip(input.iter()) {
            for (a, e) in actual.iter().zip(expected.iter()) {
                assert!((a - e).abs() < 1e-5, "actual {a} expected {e}");
            }
        }
    }

    /// Fractional API values and preset Amount can approach zero more closely than a slider's
    /// displayed step. Contrast must stay continuous there on both sides, at the frozen tolerance.
    #[test]
    fn tiny_contrast_matches_the_independent_reference_on_both_sides() {
        use luxforge_reference::tone::{ToneParams, tone_pixel};

        for magnitude in [
            1e-4,
            1e-6,
            1e-20,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            0.18,
            0.3,
            1.6,
            5.0 / 3.0,
            1.7,
        ] {
            for contrast in [-magnitude, magnitude] {
                let unit = Tone::new(contrast, 0.0, 0.0, 0.0, 0.0, RENDERED);
                assert!(unit.is_finite());
                let parameters = ToneParams {
                    contrast,
                    ..ToneParams::NEUTRAL
                };
                for grey in [0.05_f32, 0.18, 0.5, 0.86, 1.169] {
                    let input = [grey; 3];
                    let expected = tone_pixel(input.map(f64::from), parameters);
                    let mut row = [input];
                    unit.apply_row(0, 0, &mut row);
                    for (actual, expected) in row[0].into_iter().zip(expected) {
                        assert!(
                            (f64::from(actual) - expected).abs() <= tolerance(expected),
                            "contrast={contrast} grey={grey}: actual {actual}, reference {expected}"
                        );
                    }
                }
            }
        }
    }

    /// Independent high-precision evaluation of the original logistic, including extended
    /// values whose alpha*x is appreciable even when Contrast is tiny. A blind identity limit
    /// cannot pass these cases. No output clamp hides a discrepancy.
    #[test]
    fn small_contrast_matches_high_precision_extended_cases() {
        let raw = fs::read_to_string(fixture_path().with_file_name("contrast-small-cases.json"))
            .expect("the independent high-precision contrast fixture");
        let fixture: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON");
        for case in fixture["cases"].as_array().expect("cases") {
            let contrast = case["contrast"].as_f64().expect("contrast");
            let input = case["input_encoded"].as_f64().expect("input");
            let expected = case["expected_encoded"].as_f64().expect("expected");
            assert_eq!(f64::from(input as f32), input, "f32-representable input");
            let unit = Tone::new(contrast, 0.0, 0.0, 0.0, 0.0, RENDERED);
            assert!(unit.is_finite(), "contrast={contrast}");
            let actual = f64::from(unit.contrast_stage(input as f32));
            assert!(
                actual.is_finite() && (actual - expected).abs() <= tolerance(expected),
                "contrast={contrast} input={input}: actual {actual}, high precision {expected}"
            );
            for endpoint in [0.0_f32, 1.0] {
                let actual = unit.contrast_stage(endpoint);
                if unit.small_contrast {
                    assert_eq!(actual, endpoint);
                } else {
                    // The unchanged ordinary f32 logistic fixes endpoints within its frozen
                    // tolerance; only the stable branch promises exact endpoint placement.
                    assert!(
                        (f64::from(actual) - f64::from(endpoint)).abs()
                            <= tolerance(f64::from(endpoint)),
                        "contrast={contrast} endpoint={endpoint}: actual {actual}"
                    );
                }
            }
        }
    }

    /// A pointwise, per-pixel curve applied to an achromatic pixel (equal channels) must return
    /// another achromatic pixel: the same scalar ratio or the same additive delta is applied to all
    /// three equal channels.
    #[test]
    fn grey_pixels_stay_grey_for_a_combined_parameter_set() {
        let unit = Tone::new(40.0, -30.0, 20.0, 10.0, -15.0, RENDERED);
        let mut row: Vec<[f32; 3]> = (0..=64)
            .map(|i| {
                let l = i as f32 / 64.0;
                [l, l, l]
            })
            .collect();
        unit.apply_row(0, 0, &mut row);
        for pixel in &row {
            assert!(
                (pixel[0] - pixel[1]).abs() < 1e-5 && (pixel[1] - pixel[2]).abs() < 1e-5,
                "{pixel:?}"
            );
        }
    }

    /// A lifted black greys a near-black pixel instead of saturating it, over the range Auto tone
    /// sets and at the slider's end; a grey still takes the curve's own value; and with nothing
    /// lifted the reconstruction is the plain luminance ratio bit for bit.
    #[test]
    fn a_lifted_black_reconstructs_rgb_above_its_floor() {
        use crate::colour::srgb::quantizer;

        let deepest_blue = linear([0, 0, 1]);
        // Auto tone sets Blacks up to the slider's +60.
        let auto = super::super::response::strength("blacks", 60.0);
        for blacks in [1.0, 25.0, auto, 100.0] {
            let unit = Tone::new(0.0, 0.0, 0.0, 0.0, blacks, RENDERED);
            assert_eq!(unit.floor, unit.tone_luminance(0.0));
            let mut row = [deepest_blue];
            unit.apply_row(0, 0, &mut row);
            let [r, g, b] = row[0].map(|value| quantizer().rounded(f64::from(value)));
            println!("blacks {blacks:+}: (0, 0, 1) becomes ({r}, {g}, {b})");
            assert!(
                r == g && b >= g && b - g <= 1,
                "blacks {blacks:+}: ({r}, {g}, {b})"
            );
            for code in 0..=255 {
                let grey = linear([code; 3]);
                let mut row = [grey];
                unit.apply_row(0, 0, &mut row);
                let curve = unit.tone_luminance(luma::rec709(grey));
                for value in row[0] {
                    assert!(
                        (value - curve).abs() <= 1e-6,
                        "blacks {blacks:+}, grey {code}: {value} against {curve}"
                    );
                }
            }
        }
        for blacks in [0.0, -0.0, -1.0, -60.0, -100.0] {
            let unit = Tone::new(35.0, 0.0, 0.0, 0.0, blacks, RENDERED);
            assert_eq!(unit.floor.to_bits(), 0.0_f32.to_bits());
            for rgb in [[0, 0, 1], [3, 1, 0], [120, 60, 200], [255, 255, 255]] {
                let rgb = linear(rgb);
                let l_in = luma::rec709(rgb);
                let mut row = [rgb];
                unit.apply_row(0, 0, &mut row);
                let ratio = luma::reconstruct(rgb, l_in, unit.tone_luminance(l_in));
                assert_eq!(row[0].map(f32::to_bits), ratio.map(f32::to_bits));
            }
        }
    }

    fn linear(codes: [u8; 3]) -> [f32; 3] {
        codes.map(|code| crate::colour::srgb::decode_u8(code) as f32)
    }

    /// The GPU program's words are Contrast's branch and the coefficients the CPU unit holds, and
    /// two separately built units that describe themselves identically carry identical uniforms,
    /// at each slider's extremes, at zero of either sign and in combination.
    #[test]
    fn gpu_uniforms_follow_the_description() {
        let mut values = Vec::new();
        for field in 0..5 {
            for value in [
                -100.0,
                -37.5,
                -0.1,
                -1e-6,
                -0.0,
                0.0,
                1e-6,
                0.1,
                1.0 / 3.0,
                64.0,
                100.0,
            ] {
                let mut set = [0.0; 5];
                set[field] = value;
                values.push(set);
            }
        }
        values.push([25.0, -30.0, 30.0, -15.0, 15.0]);
        values.push([-100.0, 100.0, -100.0, 100.0, -100.0]);
        let build = || -> Vec<Tone> {
            values
                .iter()
                .map(|[c, h, s, w, b]| Tone::new(*c, *h, *s, *w, *b, RENDERED))
                .collect()
        };
        let (first, second) = (build(), build());
        let units: Vec<&dyn PointwiseColor> = first
            .iter()
            .chain(&second)
            .map(|unit| unit as &dyn PointwiseColor)
            .collect();
        crate::render::gpu::testing::assert_uniforms_follow_descriptions(&units);
        for unit in &first {
            let description = unit.gpu().expect("Tone has a program");
            let branch = if unit.contrast == 0.0 {
                0
            } else if unit.small_contrast {
                if unit.contrast > 0.0 { 3 } else { 4 }
            } else if unit.contrast > 0.0 {
                1
            } else {
                2
            };
            assert_eq!(description.words[0], branch);
            assert_eq!(f32::from_bits(description.words[1]), unit.alpha);
            assert_eq!(f32::from_bits(description.words[7]), unit.blacks_bp);
            assert_eq!(
                f32::from_bits(description.words[8]),
                unit.whites_blacks_inv_gap
            );
            assert_eq!(f32::from_bits(description.words[13]), unit.floor);
            assert_eq!(description.program.entry, "lf_basic_tone");
        }
    }
}
