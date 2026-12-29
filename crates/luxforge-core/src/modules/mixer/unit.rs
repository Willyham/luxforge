//! The colour mixer's one pointwise unit, [`Mixer`]: one Oklab round trip per pixel, with the HSL
//! stage ([`Hsl`]) and then the grading stage ([`super::grade::Grade`]) applied to the Oklab pixel
//! between the two conversions, each only when it changes a pixel.
//!
//! The HSL stage is the production transcription of the equations frozen in
//! `docs/design/mixer-study.md`: the eight range centres, the monotone hue warp the hue sliders
//! drive, the raised-cosine weights the saturation and luminance sliders are distributed by, the
//! chroma ramp, the chroma factor and the Oklab `L` gamma response, composed hue then chroma then
//! luminance from amounts evaluated once on the **input** pixel. The study is the only place the
//! justifications live; this file restates the constants and nothing else.
//!
//! The Oklab conversion is **not** restated here: it is the one accepted in
//! `docs/design/basic-colour.md` and implemented in [`crate::colour::oklab`], reused unchanged so
//! every colour-adjusting module shares it rather than restating the matrices; that conversion
//! also gives an achromatic result three bit-identical channels.
//!
//! Coefficients are computed in f64 — the frozen centres, the eight gaps derived from them, the
//! hue warp's knots, slopes and per-segment cubics, and the sixteen saturation and luminance
//! amounts — and cast once into the small fixed-size f32 arrays the stage holds. The per-pixel path
//! is f32 throughout, ignores the row coordinates and touches nothing but the pixel it was given
//! and those arrays.
use super::grade::{self, Grade};
use crate::{
    colour::oklab::{self, Oklab, round_trip},
    modules::PointwiseColor,
    render::gpu::{GpuDescription, GpuProgram, GpuProgramKind},
};

/// The HSL stage's words: the hue warp's eight cubics and the two per-range coefficient arrays.
const HSL_WORDS: usize = 48;

/// The mixer unit's GPU program (`unit.wgsl`): the stage flags, the HSL stage's 48 words and the
/// grading stage's pack, 69 words.
pub(crate) static PROGRAM: GpuProgram = GpuProgram {
    entry: "lf_mixer_mixer",
    source: include_str!("unit.wgsl"),
    kind: GpuProgramKind::Colour,
    words: 1 + HSL_WORDS + grade::WORDS,
    enabled: true,
};

/// The stage flags' bits, the unit's first word: the HSL stage runs; the grading stage runs; the
/// monochrome stage runs in the HSL stage's place, on the HSL stage's luminance words.
const HSL_STAGE: u32 = 1;
const GRADE_STAGE: u32 = 2;
const MONOCHROME_STAGE: u32 = 4;

/// The eight hue ranges, in wheel order (ascending Oklab hue angle).
pub(super) const RANGE_COUNT: usize = 8;

/// Range names in wheel order, used by the parameter names and by [`PointwiseColor::describe`].
pub(super) const RANGE_NAMES: [&str; RANGE_COUNT] = [
    "red", "orange", "yellow", "green", "aqua", "blue", "purple", "magenta",
];

/// The sRGB reference colour whose Oklab hue defines each range centre. The control rails are
/// built from these same codes, so the slider a person drags is painted in the colour whose hue
/// defines the range it addresses.
pub(super) const RANGE_REFERENCE_CODES: [[u8; 3]; RANGE_COUNT] = [
    [255, 0, 0],
    [255, 128, 0],
    [255, 255, 0],
    [0, 255, 0],
    [0, 255, 255],
    [0, 0, 255],
    [128, 0, 255],
    [255, 0, 255],
];

/// The frozen range centres from `docs/design/mixer-study.md`: the Oklab hue angle in degrees,
/// `[0, 360)`, of each [`RANGE_REFERENCE_CODES`] entry. The study's
/// `centres_match_the_reference_colours` recomputes every one of them from the 8-bit codes and
/// holds it to 1e-9, and `centres_match_the_frozen_study_table` below holds this copy to the same
/// literals, so neither table can move without the other failing.
const CENTRE_HUES_DEG: [f64; RANGE_COUNT] = [
    29.233_885_192_3,
    52.984_679_594_0,
    109.769_232_076_5,
    142.495_338_887_8,
    194.768_947_932_0,
    264.052_020_638_1,
    293.937_640_814_5,
    328.363_417_923_5,
];

/// Chroma ramp edge `C0`: the Oklab chroma at and above which a colour is fully affected. Below it
/// the hue rotation, the luminance amount and a chroma *increase* fade smoothly to nothing and
/// reach exactly zero on the achromatic axis, which is what keeps a grey, a near-grey and shadow
/// noise from being rotated, relit or coloured by any slider. A chroma decrease is not ramped.
const CHROMA_RAMP_EDGE_F64: f64 = 0.02;

/// Saturation gain `k_s`: `-100` at a range's own centre gives the factor `0` (exact grey) and
/// `+100` gives `2` (double chroma), the `[0, 2]` gain range Basic's saturation already uses.
const SATURATION_GAIN_F64: f64 = 1.0;

/// Luminance response base: the Oklab `L` exponent is `2^(-m)` for the weighted amount `m` in
/// `[-1, 1]`, so `+100` is a square root and `-100` a square.
const LUMINANCE_GAMMA_BASE_F64: f64 = 2.0;

/// Hue reach `KAPPA`: at `±100` a range's hue slider carries its centre colour this fraction of the
/// way to the neighbouring centre in the direction of travel. It is also the most two neighbouring
/// centres may close the gap between them together, so every gap keeps at least `1 - KAPPA` of its
/// width and the hue warp stays strictly increasing under any combination of sliders.
pub(super) const HUE_REACH_F64: f64 = 0.85;

const CHROMA_RAMP_EDGE: f32 = CHROMA_RAMP_EDGE_F64 as f32;
const LUMINANCE_GAMMA_BASE: f32 = LUMINANCE_GAMMA_BASE_F64 as f32;

/// Wrap a difference of two angles already in `[0, 360)` — so in `(-360, 360)` — back into
/// `[0, 360)`. One addition suffices for that input, which keeps this usable in a const context.
const fn wrap_turn(degrees: f64) -> f64 {
    if degrees < 0.0 {
        degrees + 360.0
    } else {
        degrees
    }
}

/// The eight gaps, each from one centre to the next counter-clockwise, derived from
/// [`CENTRE_HUES_DEG`] rather than frozen a second time. They sum to 360 degrees.
const fn gaps_deg() -> [f64; RANGE_COUNT] {
    let mut gaps = [0.0; RANGE_COUNT];
    let mut range = 0;
    while range < RANGE_COUNT {
        gaps[range] =
            wrap_turn(CENTRE_HUES_DEG[(range + 1) % RANGE_COUNT] - CENTRE_HUES_DEG[range]);
        range += 1;
    }
    gaps
}

const GAPS_DEG: [f64; RANGE_COUNT] = gaps_deg();

/// The displacement in degrees a range's hue slider gives its own centre at `±100` when no
/// neighbour limits it: [`HUE_REACH_F64`] of the gap to the neighbouring centre **in the direction
/// of travel**, so `+100` means the same fraction of the way to the next colour everywhere.
fn full_travel_deg(range: usize, positive: bool) -> f64 {
    let gap = if positive {
        GAPS_DEG[range]
    } else {
        GAPS_DEG[(range + RANGE_COUNT - 1) % RANGE_COUNT]
    };
    HUE_REACH_F64 * gap
}

/// The signed displacement of each centre, degrees, after the limiting rule: two neighbouring
/// centres driven at each other may together close the gap between them by at most
/// `HUE_REACH * gap`, what one slider at full strength does alone, and where they would close it
/// further both displacements are scaled by the same factor. Both are measured in that same gap, so
/// this is "two opposing neighbours whose magnitudes sum past 100 share one slider's travel". Only
/// an opposing pair can exceed the limit and a centre has one sign, so each centre belongs to at
/// most one such pair and the rule needs no iteration.
fn knot_displacements(hue: &[f64; RANGE_COUNT]) -> [f64; RANGE_COUNT] {
    let raw: [f64; RANGE_COUNT] = std::array::from_fn(|range| {
        let amount = hue[range] / 100.0;
        amount * full_travel_deg(range, amount >= 0.0)
    });
    let mut scale = [1.0f64; RANGE_COUNT];
    for range in 0..RANGE_COUNT {
        let next = (range + 1) % RANGE_COUNT;
        let approach = raw[range] - raw[next];
        let limit = HUE_REACH_F64 * GAPS_DEG[range];
        if approach > limit {
            let shrink = limit / approach;
            scale[range] = scale[range].min(shrink);
            scale[next] = scale[next].min(shrink);
        }
    }
    std::array::from_fn(|range| raw[range] * scale[range])
}

/// The hue warp's per-segment cubics, in displacement form `D(h) = H(h) - h`.
///
/// `H` is the periodic monotone piecewise-cubic Hermite interpolant (PCHIP) through the eight knots
/// `(c_i, c_i + delta_i)`: every secant `m_i = 1 + (delta_{i+1} - delta_i) / g_i` is at least
/// `1 - HUE_REACH` after the limiting rule, and each knot's slope is the Fritsch–Butland weighted
/// harmonic mean of the secants either side, which lies strictly inside `(0, 3 min(m_{i-1}, m_i))`
/// and so satisfies the Fritsch–Carlson condition for a strictly increasing cubic on every segment.
///
/// Segment `i`, at the fraction `t` across it, is `c0 + t (c1 + t (c2 + t c3))` degrees. A segment
/// whose two knots have zero displacement and slope exactly one has four exact zeros, so it moves
/// no hue at all.
fn hue_warp(hue: &[f64; RANGE_COUNT]) -> [[f32; 4]; RANGE_COUNT] {
    let displacement = knot_displacements(hue);
    let secant: [f64; RANGE_COUNT] = std::array::from_fn(|range| {
        let next = (range + 1) % RANGE_COUNT;
        1.0 + (displacement[next] - displacement[range]) / GAPS_DEG[range]
    });
    // `d_i - 1`: the knot slope of `D` rather than of `H`, exactly zero where both neighbouring
    // secants are exactly one.
    let slope_offset: [f64; RANGE_COUNT] = std::array::from_fn(|range| {
        let before = (range + RANGE_COUNT - 1) % RANGE_COUNT;
        let (gap_before, gap_after) = (GAPS_DEG[before], GAPS_DEG[range]);
        let weight_before = 2.0 * gap_after + gap_before;
        let weight_after = gap_after + 2.0 * gap_before;
        let slope = (weight_before + weight_after)
            / (weight_before / secant[before] + weight_after / secant[range]);
        slope - 1.0
    });
    std::array::from_fn(|range| {
        let next = (range + 1) % RANGE_COUNT;
        let gap = GAPS_DEG[range];
        let (d0, d1) = (displacement[range], displacement[next]);
        let (s0, s1) = (gap * slope_offset[range], gap * slope_offset[next]);
        [
            d0 as f32,
            s0 as f32,
            (3.0 * (d1 - d0) - 2.0 * s0 - s1) as f32,
            (2.0 * (d0 - d1) + s0 + s1) as f32,
        ]
    })
}

const fn as_f32(values: [f64; RANGE_COUNT]) -> [f32; RANGE_COUNT] {
    let mut out = [0.0f32; RANGE_COUNT];
    let mut range = 0;
    while range < RANGE_COUNT {
        out[range] = values[range] as f32;
        range += 1;
    }
    out
}

const CENTRES: [f32; RANGE_COUNT] = as_f32(CENTRE_HUES_DEG);
const GAPS: [f32; RANGE_COUNT] = as_f32(GAPS_DEG);

/// The chroma ramp `w_c(C)`: exactly `0` on the achromatic axis, smoothstep to exactly `1` at and
/// above [`CHROMA_RAMP_EDGE`]. It scales the rotation, the luminance amount and a chroma increase.
fn chroma_ramp(chroma: f32) -> f32 {
    smoothstep(chroma / CHROMA_RAMP_EDGE)
}

/// The cubic smoothstep of `x` clamped to `[0, 1]`: the chroma ramp's, and the grading stage's
/// tonal transitions.
#[inline]
pub(super) fn smoothstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// An Oklab hue angle, which [`oklab::hue_degrees`] reports in `(-180, 180]`, wrapped to
/// `[0, 360)`.
fn normalize_hue_deg(hue_deg: f32) -> f32 {
    if hue_deg < 0.0 {
        hue_deg + 360.0
    } else {
        hue_deg
    }
}

/// The segment a hue falls in: the centre most recently passed going counter-clockwise, and the
/// fraction `t` of the way across that pair's gap. The hue warp's cubic and the saturation and
/// luminance weights are both evaluated at this one `(segment, t)`.
///
/// Chosen by `argmin` over the wrapped distances rather than by an interval test, exactly as the
/// reference does, so no hue is left unassigned whatever rounding does at a segment edge: a hue a
/// hair *below* a centre lands in the previous segment at `t = 1`, where that segment's weight is
/// `0` and the whole weight goes to the centre itself.
fn segment(hue_deg: f32) -> (usize, f32) {
    let mut lower = 0usize;
    let mut lower_distance = f32::INFINITY;
    for (range, centre) in CENTRES.iter().enumerate() {
        let distance = normalize_hue_deg(hue_deg - centre);
        if distance < lower_distance {
            lower_distance = distance;
            lower = range;
        }
    }
    (lower, (lower_distance / GAPS[lower]).clamp(0.0, 1.0))
}

/// The gamma `L^exponent` on the `[0, 1]` part of `L` with any excess passed through, so `0` and
/// `1` are exact fixed points and out-of-gamut `L` is preserved rather than folded back: the HSL
/// stage's luminance response, and the grading stage's tonal and Global gammas.
#[inline]
pub(super) fn power(l: f32, exponent: f32) -> f32 {
    let core = l.clamp(0.0, 1.0);
    core.powf(exponent) + (l - core)
}

/// The Oklab `L` response for a weighted amount `m`: the gamma `2^(-m)`.
fn luminance_response(l: f32, amount: f32) -> f32 {
    power(l, LUMINANCE_GAMMA_BASE.powf(-amount))
}

/// The HSL stage: twenty-four sliders reduced to the hue warp's eight cubics and two per-range f32
/// coefficient arrays.
///
/// The stored f64 values are kept only for [`PointwiseColor::describe`] and the finiteness check;
/// nothing per-pixel reads them. The coefficient arrays are the whole of the stage's state: 48 f32
/// values, a fixed 192 bytes, computed once when a layer compiles and never again.
#[derive(Debug)]
pub(super) struct Hsl {
    hue: [f64; RANGE_COUNT],
    saturation: [f64; RANGE_COUNT],
    luminance: [f64; RANGE_COUNT],
    /// The hue warp's displacement `D(h) = H(h) - h` on each segment, as the power-basis cubic
    /// `[c0, c1, c2, c3]` in the fraction `t` across it, degrees.
    hue_warp: [[f32; 4]; RANGE_COUNT],
    /// `(saturation_i / 100) * k_s`: this range's contribution to the saturation sum.
    chroma_gain: [f32; RANGE_COUNT],
    /// `luminance_i / 100`: this range's contribution to the luminance amount `m`.
    luminance_amount: [f32; RANGE_COUNT],
}

impl Hsl {
    /// Build the stage from the twenty-four slider values, in the wheel order of [`RANGE_NAMES`].
    pub(super) fn new(
        hue: [f64; RANGE_COUNT],
        saturation: [f64; RANGE_COUNT],
        luminance: [f64; RANGE_COUNT],
    ) -> Self {
        let chroma_gain =
            std::array::from_fn(|range| (saturation[range] / 100.0 * SATURATION_GAIN_F64) as f32);
        let luminance_amount = std::array::from_fn(|range| (luminance[range] / 100.0) as f32);
        Self {
            hue_warp: hue_warp(&hue),
            hue,
            saturation,
            luminance,
            chroma_gain,
            luminance_amount,
        }
    }

    /// The three amounts one pixel sees, evaluated once on that pixel: the rotation in degrees, the
    /// chroma factor and the luminance amount `m`.
    ///
    /// The rotation is the hue warp's cubic on the pixel's segment, scaled by the ramp. Exactly two
    /// range weights are non-zero, so the saturation and luminance sums read two entries of each
    /// coefficient array rather than summing over eight; the other six terms are `+0.0` in the
    /// frozen equations and adding `+0.0` is exact.
    #[inline]
    fn amounts(&self, ramp: f32, hue_deg: f32) -> (f32, f32, f32) {
        let (lower, t) = segment(hue_deg);
        let upper = (lower + 1) % RANGE_COUNT;
        let [c0, c1, c2, c3] = self.hue_warp[lower];
        let rotation = ramp * (c0 + t * (c1 + t * (c2 + t * c3)));
        let weight = 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
        let other = 1.0 - weight;
        let saturation = weight * self.chroma_gain[lower] + other * self.chroma_gain[upper];
        // A decrease is applied in full and only an increase is ramped: the ramp keeps a slider
        // from colouring a near-grey, not from greying it. `weight + other` is exactly one, so
        // every saturation slider at -100 makes this sum exactly -1 and the factor exactly 0.
        let factor = if saturation < 0.0 {
            1.0 + saturation
        } else {
            1.0 + ramp * saturation
        };
        let amount =
            ramp * (weight * self.luminance_amount[lower] + other * self.luminance_amount[upper]);
        // The factor cannot be negative in exact arithmetic; the clamp is the frozen guard against
        // a rounded sum landing a hair below -1.
        (rotation, factor.max(0.0), amount)
    }

    /// The stage on one Oklab pixel.
    ///
    /// The branches are exactness, not approximation. A pixel with `a = b = 0` exactly — black,
    /// for one — has a ramp of zero, so its rotation and luminance amount are exactly zero and any
    /// chroma factor leaves `(0, 0)` where it is: the frozen equations leave it as it is, and the
    /// branch does so without the hue angle. A zero rotation skips `sin_cos` where the equations
    /// multiply by `cos 0 = 1` and `sin 0 = 0`, and a zero luminance amount skips the response
    /// where they raise to the power `1`.
    #[inline(always)]
    pub(super) fn apply(&self, lab: Oklab) -> Oklab {
        if lab.a == 0.0 && lab.b == 0.0 {
            return lab;
        }
        let ramp = chroma_ramp(oklab::chroma(lab));
        let (rotation, factor, amount) =
            self.amounts(ramp, normalize_hue_deg(oklab::hue_degrees(lab)));
        // Hue, then chroma, applied to the `(a, b)` vector directly — rotate, then scale — rather
        // than by recomposing `C` and `h`: a rotation and a non-negative scalar commute, so this
        // realizes the frozen `(C, h)` equations exactly while leaving a zero rotation and a unit
        // factor as the exact identity in Oklab.
        let (a, b) = if rotation == 0.0 {
            (factor * lab.a, factor * lab.b)
        } else {
            let (sin, cos) = rotation.to_radians().sin_cos();
            (
                factor * (lab.a * cos - lab.b * sin),
                factor * (lab.a * sin + lab.b * cos),
            )
        };
        let l = if amount == 0.0 {
            lab.l
        } else {
            luminance_response(lab.l, amount)
        };
        Oklab { l, a, b }
    }

    /// The stage's whole state as [`Self::apply`] reads it: the hue warp's cubics in wheel order,
    /// then the chroma gains, then the luminance amounts. The description leaves out a slider at
    /// zero of either sign, and every coefficient a negative zero gives is processed as the
    /// positive one, so each word is the coefficient plus `+0.0`: a pure function of the sliders
    /// the description writes.
    fn words(&self) -> impl Iterator<Item = u32> + '_ {
        self.hue_warp
            .iter()
            .flatten()
            .chain(&self.chroma_gain)
            .chain(&self.luminance_amount)
            .map(|value| (value + 0.0).to_bits())
    }

    fn is_finite(&self) -> bool {
        let stored = self
            .hue
            .iter()
            .chain(&self.saturation)
            .chain(&self.luminance)
            .all(|value| value.is_finite());
        let derived = self
            .hue_warp
            .iter()
            .flatten()
            .chain(&self.chroma_gain)
            .chain(&self.luminance_amount)
            .all(|value| value.is_finite());
        stored && derived
    }

    /// Every slider away from zero, as the payload names it.
    fn describe_fields(&self, fields: &mut Vec<String>) {
        for (property, values) in [
            ("hue", &self.hue),
            ("saturation", &self.saturation),
            ("luminance", &self.luminance),
        ] {
            for (range, value) in values.iter().enumerate() {
                if *value != 0.0 {
                    fields.push(format!("{}-{property}:{value:+}", RANGE_NAMES[range]));
                }
            }
        }
    }
}

/// The Oklab chroma at and above which the black and white mix acts in full on a colour. It is
/// wider than the HSL stage's [`CHROMA_RAMP_EDGE`]: greys show a tone step the colour picture
/// hides, so a pale sky fading to white, or noise around a grey, must not cross the whole ramp
/// within a few codes.
const GREY_RAMP_EDGE: f32 = 0.08;

/// The mix's gain: a slider at `±100` is a weighted amount of `±1.5`, so its colour's `L` takes the
/// exponent `2^(-1.5)` or `2^1.5`. A blue sky then reaches the near-black a red filter gives.
pub(super) const GREY_GAIN: f64 = 1.5;

/// The share of each of the mix's sliders in a pixel's grey: the hue weights, ramped by its chroma.
pub(super) fn grey_shares(lab: Oklab) -> [f32; RANGE_COUNT] {
    let mut shares = [0.0; RANGE_COUNT];
    if lab.a != 0.0 || lab.b != 0.0 {
        let ramp = smoothstep(oklab::chroma(lab) / GREY_RAMP_EDGE);
        let (lower, t) = segment(normalize_hue_deg(oklab::hue_degrees(lab)));
        let weight = 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
        shares[lower] = ramp * weight;
        shares[(lower + 1) % RANGE_COUNT] = ramp * (1.0 - weight);
    }
    shares
}

/// The range a pixel's hue belongs to most, and its share: at least half, the neighbour having the
/// rest. The weights are the sliders' own, without their chroma ramps.
pub(super) fn strongest_range(lab: Oklab) -> (usize, f32) {
    let (lower, t) = segment(normalize_hue_deg(oklab::hue_degrees(lab)));
    let weight = 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
    if weight >= 0.5 {
        (lower, weight)
    } else {
        ((lower + 1) % RANGE_COUNT, 1.0 - weight)
    }
}

/// The monochrome stage: every pixel becomes a grey of its own Oklab lightness, which the mix's
/// eight sliders move by the pixel's hue. The hue weights are the HSL stage's.
#[derive(Debug)]
pub(super) struct Monochrome {
    mix: [f64; RANGE_COUNT],
    /// `mix_i / 100 *` [`GREY_GAIN`]: this range's contribution to the luminance amount.
    amount: [f32; RANGE_COUNT],
}

impl Monochrome {
    /// Build the stage from the mix's eight values, in the wheel order of [`RANGE_NAMES`].
    pub(super) fn new(mix: [f64; RANGE_COUNT]) -> Self {
        Self {
            mix,
            amount: mix.map(|value| (value / 100.0 * GREY_GAIN) as f32),
        }
    }

    /// The stage on one Oklab pixel: `a` and `b` are exactly zero, which the conversion back gives
    /// three bit-identical channels.
    #[inline(always)]
    pub(super) fn apply(&self, lab: Oklab) -> Oklab {
        let grey = |l| Oklab { l, a: 0.0, b: 0.0 };
        if lab.a == 0.0 && lab.b == 0.0 {
            return grey(lab.l);
        }
        let ramp = smoothstep(oklab::chroma(lab) / GREY_RAMP_EDGE);
        let (lower, t) = segment(normalize_hue_deg(oklab::hue_degrees(lab)));
        let upper = (lower + 1) % RANGE_COUNT;
        let weight = 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
        let amount = ramp * (weight * self.amount[lower] + (1.0 - weight) * self.amount[upper]);
        if amount == 0.0 {
            return grey(lab.l);
        }
        grey(luminance_response(lab.l, amount))
    }

    /// The amounts in the HSL stage's 48 words, where its luminance amounts are.
    fn words(&self) -> impl Iterator<Item = u32> + '_ {
        std::iter::repeat_n(0, HSL_WORDS - RANGE_COUNT)
            .chain(self.amount.iter().map(|value| (value + 0.0).to_bits()))
    }

    fn is_finite(&self) -> bool {
        self.amount.iter().all(|value| value.is_finite())
    }

    fn describe_fields(&self, fields: &mut Vec<String>) {
        fields.push("black-and-white".into());
        for (range, value) in self.mix.iter().enumerate() {
            if *value != 0.0 {
                fields.push(format!("{}-grey:{value:+}", RANGE_NAMES[range]));
            }
        }
    }
}

/// The unit's first stage: the HSL sliders, or black and white in their place. A unit
/// holds one, shared for the render, so boxing the larger would buy nothing.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub(super) enum Colour {
    Hsl(Hsl),
    Monochrome(Monochrome),
}

impl Colour {
    fn stage(&self) -> u32 {
        match self {
            Self::Hsl(_) => HSL_STAGE,
            Self::Monochrome(_) => MONOCHROME_STAGE,
        }
    }

    fn words(&self) -> Vec<u32> {
        match self {
            Self::Hsl(hsl) => hsl.words().collect(),
            Self::Monochrome(monochrome) => monochrome.words().collect(),
        }
    }

    fn is_finite(&self) -> bool {
        match self {
            Self::Hsl(hsl) => hsl.is_finite(),
            Self::Monochrome(monochrome) => monochrome.is_finite(),
        }
    }
}

/// The colour mixer's one unit: an Oklab round trip around the HSL or monochrome stage, then the grading stage,
/// each present only when it changes a pixel. A unit with neither, which only the GPU shape
/// compiles, leaves every pixel untouched.
#[derive(Debug)]
pub(super) struct Mixer {
    colour: Option<Colour>,
    grade: Option<Grade>,
}

impl Mixer {
    pub(super) fn new(colour: Option<Colour>, grade: Option<Grade>) -> Self {
        Self { colour, grade }
    }

    /// The flags of the stages present.
    fn stages(&self) -> u32 {
        let mut stages = self.colour.as_ref().map_or(0, Colour::stage);
        if self.grade.is_some() {
            stages |= GRADE_STAGE;
        }
        stages
    }
}

impl PointwiseColor for Mixer {
    /// The stage flags, then each present stage's words: the coefficients are the whole of what a
    /// pixel reads, so a dormant grading hue, Blending or Balance changes no identity.
    fn identity(&self) -> crate::OperationIdentity {
        let mut identity = crate::OperationIdentity::new("mixer", [u64::from(self.stages())]);
        if let Some(colour) = &self.colour {
            identity = identity.with_words(colour.words().into_iter().map(u64::from));
        }
        if let Some(grade) = &self.grade {
            identity = identity.with_words(grade.words().map(u64::from));
        }
        identity
    }

    /// One Oklab round trip per pixel, with the row coordinates ignored: the mixer is pointwise in
    /// the strict sense. An HSL-only unit computes exactly what the HSL stage alone always has.
    ///
    /// Each stage's `apply` is `#[inline(always)]` so that it, and the HSL stage's `amounts`,
    /// compile into these row loops. Left to the inliner, they become per-pixel calls, and HSL
    /// alone runs about 7% slower than a separate unit (`measure_the_mixer_colour_cost_at_24_mp`).
    fn apply_row(&self, _y: u32, _x0: u32, rgb: &mut [[f32; 3]]) {
        match (&self.colour, &self.grade) {
            (None, None) => {}
            (Some(Colour::Hsl(hsl)), None) => round_trip(rgb, |lab| hsl.apply(lab)),
            (None, Some(grade)) => round_trip(rgb, |lab| grade.apply(lab)),
            (Some(Colour::Hsl(hsl)), Some(grade)) => {
                round_trip(rgb, |lab| grade.apply(hsl.apply(lab)))
            }
            (Some(Colour::Monochrome(monochrome)), None) => {
                round_trip(rgb, |lab| monochrome.apply(lab))
            }
            (Some(Colour::Monochrome(monochrome)), Some(grade)) => {
                round_trip(rgb, |lab| grade.apply(monochrome.apply(lab)))
            }
        }
    }

    fn is_finite(&self) -> bool {
        self.colour.as_ref().is_none_or(Colour::is_finite)
            && self.grade.as_ref().is_none_or(Grade::is_finite)
    }

    /// The unit and the fields of its present stages away from their defaults, an HSL stage with
    /// every slider at zero (which no compile builds) as `hsl:neutral`. Diagnostic only: the host
    /// compares compiled units by [`PointwiseColor::identity`].
    fn describe(&self) -> String {
        let mut fields = Vec::new();
        match &self.colour {
            Some(Colour::Hsl(hsl)) => {
                hsl.describe_fields(&mut fields);
                if fields.is_empty() {
                    fields.push("hsl:neutral".into());
                }
            }
            Some(Colour::Monochrome(monochrome)) => monochrome.describe_fields(&mut fields),
            None => {}
        }
        if let Some(grade) = &self.grade {
            grade.describe_fields(&mut fields);
        }
        if fields.is_empty() {
            return "mixer(neutral)".into();
        }
        format!("mixer({})", fields.join(", "))
    }

    /// The stage flags, the HSL stage's 48 words and the grading stage's pack, an absent stage's
    /// words zero: a pure function of the present stages' fields, which the description writes.
    fn gpu(&self) -> Option<GpuDescription> {
        let mut words = Vec::with_capacity(PROGRAM.words);
        words.push(self.stages());
        match &self.colour {
            Some(colour) => words.extend(colour.words()),
            None => words.extend([0; HSL_WORDS]),
        }
        match &self.grade {
            Some(grade) => words.extend(grade.words()),
            None => words.extend([0; grade::WORDS]),
        }
        Some(GpuDescription::new(&PROGRAM, words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luxforge_reference::srgb;
    use serde_json::Value;
    use std::{fs, path::PathBuf};

    /// The frozen study's own centre table, restated here so this file's copy cannot drift from
    /// the document without a test naming it.
    const STUDY_CENTRES: [f64; RANGE_COUNT] = [
        29.233_885_192_3,
        52.984_679_594_0,
        109.769_232_076_5,
        142.495_338_887_8,
        194.768_947_932_0,
        264.052_020_638_1,
        293.937_640_814_5,
        328.363_417_923_5,
    ];

    /// The frozen study's gap table, to six decimals as the document prints it.
    const STUDY_GAPS: [f64; RANGE_COUNT] = [
        23.750_794, 56.784_552, 32.726_107, 52.273_609, 69.283_073, 29.885_620, 34.425_777,
        60.870_467,
    ];

    fn code_to_linear(code: u8) -> f64 {
        srgb::decode(code)
    }

    fn apply(rgb: [f32; 3], unit: &Mixer) -> [f32; 3] {
        let mut row = [rgb];
        unit.apply_row(0, 0, &mut row);
        row[0]
    }

    /// The unit with an HSL stage at these sliders, neutral ones included, and no grading.
    fn hsl_unit(
        hue: [f64; RANGE_COUNT],
        saturation: [f64; RANGE_COUNT],
        luminance: [f64; RANGE_COUNT],
    ) -> Mixer {
        Mixer::new(
            Some(Colour::Hsl(Hsl::new(hue, saturation, luminance))),
            None,
        )
    }

    fn stage(unit: &Mixer) -> &Hsl {
        match &unit.colour {
            Some(Colour::Hsl(hsl)) => hsl,
            _ => panic!("an HSL stage"),
        }
    }

    /// The HSL stage at every slider zero: the Oklab round trip and nothing else.
    fn neutral() -> Mixer {
        hsl_unit([0.0; RANGE_COUNT], [0.0; RANGE_COUNT], [0.0; RANGE_COUNT])
    }

    #[test]
    fn centres_match_the_frozen_study_table() {
        assert_eq!(CENTRE_HUES_DEG, STUDY_CENTRES);
        for (range, gap) in GAPS_DEG.iter().enumerate() {
            assert!(
                (gap - STUDY_GAPS[range]).abs() < 5e-7,
                "{}: derived gap {gap} against the study's {}",
                RANGE_NAMES[range],
                STUDY_GAPS[range]
            );
        }
        let total: f64 = GAPS_DEG.iter().sum();
        assert!((total - 360.0).abs() < 1e-9, "the eight gaps span one turn");
    }

    fn hue_only(hue: [f64; RANGE_COUNT]) -> Mixer {
        hsl_unit(hue, [0.0; RANGE_COUNT], [0.0; RANGE_COUNT])
    }

    fn srgb_codes(codes: [u8; 3]) -> [f32; 3] {
        codes.map(|code| code_to_linear(code) as f32)
    }

    fn hue_of(rgb: [f32; 3]) -> f64 {
        f64::from(normalize_hue_deg(oklab::hue_degrees(oklab::to_oklab(rgb))))
    }

    /// `+100` displaces a centre by the reach of the gap to the neighbour in the direction of
    /// travel, and `-100` by the reach of the gap behind: read off the knot values the unit holds,
    /// then measured on the reference colour itself through the whole unit.
    #[test]
    fn a_full_hue_slider_moves_its_centre_the_reach_of_the_gap_in_the_direction_of_travel() {
        for range in 0..RANGE_COUNT {
            let colour = srgb_codes(RANGE_REFERENCE_CODES[range]);
            let start = hue_of(colour);
            for (value, gap) in [
                (100.0, GAPS_DEG[range]),
                (-100.0, -GAPS_DEG[(range + RANGE_COUNT - 1) % RANGE_COUNT]),
            ] {
                let mut hue = [0.0; RANGE_COUNT];
                hue[range] = value;
                let unit = hue_only(hue);
                let expected = HUE_REACH_F64 * gap;
                assert!(
                    (f64::from(stage(&unit).hue_warp[range][0]) - expected).abs() < 1e-5,
                    "{} at {value}: knot displacement {} against {expected}",
                    RANGE_NAMES[range],
                    stage(&unit).hue_warp[range][0]
                );
                let travelled =
                    (hue_of(apply(colour, &unit)) - start + 540.0).rem_euclid(360.0) - 180.0;
                assert!(
                    (travelled - expected).abs() < 2e-3,
                    "{} at {value}: the reference colour travelled {travelled} degrees, expected \
                     {expected}",
                    RANGE_NAMES[range]
                );
            }
        }
    }

    /// Two neighbours driven at each other share one slider's travel: at `+100`/`-100` each moves
    /// half the reach, at `+60`/`-60` the pair is scaled by `100 / 120`, and at `+50`/`-50` the
    /// limit is exactly met and nothing is scaled.
    #[test]
    fn opposing_neighbours_share_one_sliders_travel() {
        for range in 0..RANGE_COUNT {
            let next = (range + 1) % RANGE_COUNT;
            let reach = HUE_REACH_F64 * GAPS_DEG[range];
            for (magnitude, expected_each) in [
                (100.0, 0.5 * reach),
                (60.0, 0.5 * reach),
                (50.0, 0.5 * reach),
                (30.0, 0.3 * reach),
            ] {
                let mut hue = [0.0; RANGE_COUNT];
                hue[range] = magnitude;
                hue[next] = -magnitude;
                let unit = hue_only(hue);
                assert!(
                    (f64::from(stage(&unit).hue_warp[range][0]) - expected_each).abs() < 1e-5
                        && (f64::from(stage(&unit).hue_warp[next][0]) + expected_each).abs() < 1e-5,
                    "{} +{magnitude} against {} -{magnitude}: displacements {} and {}, expected \
                     ±{expected_each}",
                    RANGE_NAMES[range],
                    RANGE_NAMES[next],
                    stage(&unit).hue_warp[range][0],
                    stage(&unit).hue_warp[next][0]
                );
            }
        }
    }

    /// The warp `H(h) = h + D(h)` the unit evaluates, in f32 exactly as the pixel path does, is
    /// strictly increasing around the whole circle for every one of the 3^8 combinations of the
    /// eight hue sliders at `-100`, `0` and `+100`, sampled 450 times per segment.
    #[test]
    fn the_hue_warp_is_strictly_increasing_for_every_three_level_combination() {
        const SAMPLES: u32 = 450;
        let mut worst = f64::INFINITY;
        for combination in 0..3usize.pow(RANGE_COUNT as u32) {
            let mut code = combination;
            let hue: [f64; RANGE_COUNT] = std::array::from_fn(|_| {
                let level = code % 3;
                code /= 3;
                [-100.0, 0.0, 100.0][level]
            });
            let unit = hue_only(hue);
            let mut previous = f64::NEG_INFINITY;
            for (range, [c0, c1, c2, c3]) in stage(&unit).hue_warp.iter().enumerate() {
                for step in 0..SAMPLES {
                    let t = step as f32 / SAMPLES as f32;
                    let displacement = c0 + t * (c1 + t * (c2 + t * c3));
                    let input = CENTRE_HUES_DEG[range] + f64::from(t) * GAPS_DEG[range];
                    let output = input + f64::from(displacement);
                    assert!(
                        output > previous,
                        "{hue:?}: the warp folds at {input} degrees ({output} after {previous})"
                    );
                    if previous.is_finite() {
                        worst = worst.min(output - previous);
                    }
                    previous = output;
                }
            }
            let wrapped = CENTRE_HUES_DEG[0] + 360.0 + f64::from(stage(&unit).hue_warp[0][0]);
            assert!(
                wrapped > previous,
                "{hue:?}: the warp folds across the seam"
            );
        }
        assert!(worst > 0.0);
    }

    /// A single hue slider moves the knot it owns and changes the slopes of that knot and its two
    /// neighbours, so its warp is confined to the four segments between the centres two ranges
    /// either side. Every other segment's cubic is four exact zeros, so it rotates nothing.
    #[test]
    fn a_hue_slider_leaves_every_segment_beyond_its_neighbours_exactly_unmoved() {
        for range in 0..RANGE_COUNT {
            for value in [-100.0, -35.0, 20.0, 100.0] {
                let mut hue = [0.0; RANGE_COUNT];
                hue[range] = value;
                let unit = hue_only(hue);
                for (segment, coefficients) in stage(&unit).hue_warp.iter().enumerate() {
                    let offset = (segment + RANGE_COUNT - range) % RANGE_COUNT;
                    let inside = matches!(offset, 0 | 1 | 6 | 7);
                    assert_eq!(
                        coefficients.iter().all(|c| *c == 0.0),
                        !inside,
                        "{} at {value}: segment {segment} holds {coefficients:?}",
                        RANGE_NAMES[range]
                    );
                }
            }
        }
    }

    /// Every one of the 256 grey codes is returned bit for bit by every hue and luminance slider
    /// and every saturation increase at both extremes: those three are ramped, the ramp on a grey's
    /// noise chroma rounds every amount to its identity in f32, and the only arithmetic left is the
    /// round trip the neutral unit does. A saturation decrease is not ramped, so it may shrink a
    /// grey's noise chroma further; the grey then still renders as the same code in all three
    /// channels.
    #[test]
    fn greys_are_unchanged_under_every_slider() {
        let neutral = neutral();
        for code in 0u8..=255 {
            let linear = code_to_linear(code) as f32;
            let grey = [linear, linear, linear];
            let expected = apply(grey, &neutral);
            for range in 0..RANGE_COUNT {
                for value in [-100.0, 100.0] {
                    for property in 0..3 {
                        let mut sliders = [[0.0; RANGE_COUNT]; 3];
                        sliders[property][range] = value;
                        let unit = hsl_unit(sliders[0], sliders[1], sliders[2]);
                        let produced = apply(grey, &unit);
                        if property == 1 && value < 0.0 {
                            assert_eq!(
                                crate::colour::srgb::quantize_pixel(produced),
                                [code; 3],
                                "grey {code} changed code under {} saturation {value}",
                                RANGE_NAMES[range]
                            );
                        } else {
                            assert_eq!(
                                produced, expected,
                                "grey {code} moved under {} {property} at {value}",
                                RANGE_NAMES[range]
                            );
                        }
                    }
                }
            }
        }
    }

    /// Hue and saturation reach a colour two centres away through their shared segment weights
    /// and luminance does too; each is exactly `+0.0` beyond them, so saturation and luminance
    /// change nothing two centres away. The hue warp's support is one segment wider (see
    /// `a_hue_slider_leaves_every_segment_beyond_its_neighbours_exactly_unmoved`), so a hue slider
    /// is checked three centres away. Equality, not a tolerance.
    #[test]
    fn a_colour_outside_a_sliders_support_is_bit_identical_under_it() {
        let neutral = neutral();
        for range in 0..RANGE_COUNT {
            for property in 0..3 {
                let offsets = if property == 0 {
                    [3usize, RANGE_COUNT - 3]
                } else {
                    [2usize, RANGE_COUNT - 2]
                };
                for offset in offsets {
                    let rgb = srgb_codes(RANGE_REFERENCE_CODES[(range + offset) % RANGE_COUNT]);
                    let expected = apply(rgb, &neutral);
                    for value in [-100.0, 50.0, 100.0] {
                        let mut sliders = [[0.0; RANGE_COUNT]; 3];
                        sliders[property][range] = value;
                        let unit = hsl_unit(sliders[0], sliders[1], sliders[2]);
                        assert_eq!(
                            apply(rgb, &unit),
                            expected,
                            "{} at {value} (property {property}) moved the colour {offset} \
                             centres away",
                            RANGE_NAMES[range]
                        );
                    }
                }
            }
        }
    }

    /// A pseudo-random stream of pixels: saturated, pastel, near-grey, very dark and out of the
    /// `[0, 1]` range.
    fn awkward_pixels(count: usize) -> Vec<[f32; 3]> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 40) as f32 / (1u64 << 24) as f32
        };
        (0..count)
            .map(|index| match index % 4 {
                0 => [next(), next(), next()],
                1 => {
                    let grey = next();
                    let noise = 0.01 * grey;
                    [
                        grey + noise * (next() - 0.5),
                        grey + noise * (next() - 0.5),
                        grey + noise * (next() - 0.5),
                    ]
                }
                2 => [0.004 * next(), 0.004 * next(), 0.004 * next()],
                _ => [1.6 * next() - 0.2, 1.6 * next() - 0.2, 1.6 * next() - 0.2],
            })
            .collect()
    }

    /// Every saturation slider at `-100` gives every pixel a chroma factor of exactly zero —
    /// near-greys and the darkest pixels included, because a decrease is not ramped — and the
    /// achromatic result reconstructs to three bit-identical channels.
    #[test]
    fn every_saturation_slider_at_minus_100_makes_every_pixel_exactly_grey() {
        let unit = hsl_unit(
            [0.0; RANGE_COUNT],
            [-100.0; RANGE_COUNT],
            [0.0; RANGE_COUNT],
        );
        for step in 0..36_000 {
            let hue = step as f32 / 100.0;
            for ramp in [0.0, 1e-6, 0.3, 1.0] {
                assert_eq!(
                    stage(&unit).amounts(ramp, hue).1,
                    0.0,
                    "hue {hue}, ramp {ramp}"
                );
            }
        }
        for (index, pixel) in awkward_pixels(200_000).into_iter().enumerate() {
            let [r, g, b] = apply(pixel, &unit);
            assert!(
                r == g && g == b,
                "pixel {index} {pixel:?} came out as {:?}",
                [r, g, b]
            );
        }
        // The same with every luminance slider set too: the grey then carries the response.
        let lit = hsl_unit(
            [0.0; RANGE_COUNT],
            [-100.0; RANGE_COUNT],
            [60.0; RANGE_COUNT],
        );
        for pixel in awkward_pixels(20_000) {
            let [r, g, b] = apply(pixel, &lit);
            assert!(r == g && g == b, "{pixel:?} came out as {:?}", [r, g, b]);
        }
    }

    /// A decrease is applied in full whatever the chroma, and only an increase is scaled by the
    /// ramp: at a range's own centre, `-50` gives the factor `0.5` at any ramp and `+50` gives
    /// `1 + 0.5 * ramp`.
    #[test]
    fn a_saturation_decrease_is_not_ramped_and_an_increase_is() {
        for range in 0..RANGE_COUNT {
            let centre = CENTRES[range];
            for (value, ramp, expected) in [
                (-50.0, 0.0, 0.5),
                (-50.0, 0.25, 0.5),
                (-50.0, 1.0, 0.5),
                (50.0, 0.0, 1.0),
                (50.0, 0.25, 1.125),
                (50.0, 1.0, 1.5),
            ] {
                let mut saturation = [0.0; RANGE_COUNT];
                saturation[range] = value;
                let unit = hsl_unit([0.0; RANGE_COUNT], saturation, [0.0; RANGE_COUNT]);
                let factor = stage(&unit).amounts(ramp, centre).1;
                assert!(
                    (factor - expected).abs() < 1e-6,
                    "{} at {value}, ramp {ramp}: factor {factor}, expected {expected}",
                    RANGE_NAMES[range]
                );
            }
        }
    }

    /// `describe` names the unit and exactly its non-neutral fields, and two different payloads
    /// never describe themselves the same way.
    #[test]
    fn describe_names_the_non_neutral_fields() {
        assert_eq!(Mixer::new(None, None).describe(), "mixer(neutral)");
        assert_eq!(neutral().describe(), "mixer(hsl:neutral)");
        let mut hue = [0.0; RANGE_COUNT];
        hue[0] = 20.0;
        let mut luminance = [0.0; RANGE_COUNT];
        luminance[4] = -15.0;
        let unit = hsl_unit(hue, [0.0; RANGE_COUNT], luminance);
        assert_eq!(unit.describe(), "mixer(red-hue:+20, aqua-luminance:-15)");
        assert!(unit.is_finite());
    }

    // -------------------------------------------------------------------------------------------
    // The frozen fixtures
    // -------------------------------------------------------------------------------------------

    fn fixture_file() -> Value {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mixer/mixer-cases.json");
        serde_json::from_str(&fs::read_to_string(&path).expect("the mixer fixtures"))
            .expect("valid fixture JSON")
    }

    fn slider_array(set: &Value, property: &str) -> [f64; RANGE_COUNT] {
        let values = set[property].as_array().expect("a slider array");
        std::array::from_fn(|range| values[range].as_f64().expect("a number"))
    }

    /// Production against every one of the 576 frozen cases, in linear light, within the study's
    /// frozen tolerance `1e-5 + 1e-5 * |reference|`. The 8-bit inputs are decoded in f64 exactly as
    /// the reference decodes them and cast to f32, so what this measures is the unit's own f32
    /// error and nothing else; the quantization boundary is checked through the real render path in
    /// `tests/modules/mixer.rs`.
    #[test]
    fn production_matches_every_frozen_fixture_case_within_the_frozen_tolerance() {
        let file = fixture_file();
        assert_eq!(
            file["range_order"]
                .as_array()
                .expect("the range order")
                .iter()
                .map(|name| name.as_str().expect("a name"))
                .collect::<Vec<_>>(),
            RANGE_NAMES,
            "the fixture's range order is the unit's wheel order"
        );
        let sets = file["parameter_sets"].as_array().expect("the sets");
        let cases = file["cases"].as_array().expect("the cases");
        assert_eq!(cases.len(), 576, "every frozen case is checked");

        let mut worst = 0.0f64;
        let mut worst_case = String::new();
        for case in cases {
            let name = case["name"].as_str().expect("a case name");
            let set = sets
                .iter()
                .find(|set| set["name"] == case["parameters"])
                .unwrap_or_else(|| panic!("{name}: the named parameter set"));
            let unit = hsl_unit(
                slider_array(set, "hue"),
                slider_array(set, "saturation"),
                slider_array(set, "luminance"),
            );
            assert!(unit.is_finite(), "{name}");
            let input = &case["input"];
            let rgb: [f32; 3] = match input["kind"].as_str().expect("an input kind") {
                "srgb8" => {
                    let codes = input["rgb"].as_array().expect("three codes");
                    std::array::from_fn(|channel| {
                        code_to_linear(codes[channel].as_u64().expect("a code") as u8) as f32
                    })
                }
                "linear" => {
                    let values = input["rgb"].as_array().expect("three values");
                    std::array::from_fn(|channel| values[channel].as_f64().expect("a value") as f32)
                }
                other => panic!("{name}: unknown input kind {other}"),
            };
            let produced = apply(rgb, &unit);
            let expected = case["expected_linear"].as_array().expect("three values");
            for channel in 0..3 {
                let reference = expected[channel].as_f64().expect("a value");
                let deviation = (f64::from(produced[channel]) - reference).abs();
                let tolerance = 1e-5 + 1e-5 * reference.abs();
                assert!(
                    deviation <= tolerance,
                    "{name} channel {channel}: production {} against reference {reference}, \
                     deviation {deviation} over the tolerance {tolerance}",
                    produced[channel]
                );
                if deviation > worst {
                    worst = deviation;
                    worst_case = format!("{name} channel {channel}");
                }
            }
        }
        // Printed with --nocapture so the handoff can quote a measured figure rather than a bound.
        println!("maximum observed deviation {worst} at {worst_case}");
        assert!(worst < 1e-5 + 1e-5, "the worst case stays inside the bound");
    }

    /// The GPU program's words are the unit's whole state in order — the stage flags, the HSL
    /// stage's 48 words, the grading stage's pack, an absent stage's words zero — two separately
    /// built units that describe themselves identically carry identical uniforms, and the program's
    /// centres, gaps and Oklab matrices are the `f32` values the CPU unit reads, bit for bit.
    #[test]
    fn gpu_uniforms_follow_the_description() {
        let mut sets: Vec<[[f64; RANGE_COUNT]; 3]> = vec![[[0.0; RANGE_COUNT]; 3]];
        for range in 0..RANGE_COUNT {
            for property in 0..3 {
                for value in [-100.0, -0.0, 37.0, 100.0] {
                    let mut set = [[0.0; RANGE_COUNT]; 3];
                    set[property][range] = value;
                    sets.push(set);
                }
            }
        }
        sets.push([
            [100.0; RANGE_COUNT],
            [-100.0; RANGE_COUNT],
            [100.0; RANGE_COUNT],
        ]);
        let mut grading = grade::Grading::default();
        grading.wheels[1] = grade::WheelValues {
            hue: 30.0,
            saturation: 40.0,
            luminance: -5.0,
        };
        let build = || -> Vec<Mixer> {
            let mut units: Vec<Mixer> = sets
                .iter()
                .map(|[hue, saturation, luminance]| hsl_unit(*hue, *saturation, *luminance))
                .collect();
            units.push(Mixer::new(None, None));
            for mix in [[0.0; RANGE_COUNT], [-60.0; RANGE_COUNT]] {
                units.push(Mixer::new(
                    Some(Colour::Monochrome(Monochrome::new(mix))),
                    Some(Grade::new(grading)),
                ));
            }
            units.push(Mixer::new(None, Some(Grade::new(grading))));
            let [hue, saturation, luminance] = sets[1];
            units.push(Mixer::new(
                Some(Colour::Hsl(Hsl::new(hue, saturation, luminance))),
                Some(Grade::new(grading)),
            ));
            units
        };
        let (first, second) = (build(), build());
        let units: Vec<&dyn PointwiseColor> = first
            .iter()
            .chain(&second)
            .map(|unit| unit as &dyn PointwiseColor)
            .collect();
        crate::render::gpu::testing::assert_uniforms_follow_descriptions(&units);
        for mixer in &first {
            let words = mixer.gpu().expect("the mixer has a program").words;
            assert_eq!(words[0], mixer.stages());
            let (hsl, grading) = words[1..].split_at(HSL_WORDS);
            match &mixer.colour {
                Some(Colour::Monochrome(stage)) => {
                    assert!(hsl[..40].iter().all(|word| *word == 0));
                    assert_eq!(f32::from_bits(hsl[40 + 5]), stage.amount[5]);
                }
                Some(Colour::Hsl(stage)) => {
                    assert_eq!(f32::from_bits(hsl[4 * 3 + 2]), stage.hue_warp[3][2]);
                    assert_eq!(f32::from_bits(hsl[32 + 5]), stage.chroma_gain[5]);
                    assert_eq!(f32::from_bits(hsl[40 + 7]), stage.luminance_amount[7]);
                }
                None => assert!(hsl.iter().all(|word| *word == 0)),
            }
            match &mixer.grade {
                Some(stage) => assert!(grading.iter().copied().eq(stage.words())),
                None => assert!(grading.iter().all(|word| *word == 0)),
            }
        }
        let constant = |name: &str| crate::render::gpu::testing::wgsl_constant(&PROGRAM, name);
        let bits = |values: &[f32]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&constant("lf_mixer_mixer_centres")), bits(&CENTRES));
        assert_eq!(bits(&constant("lf_mixer_mixer_gaps")), bits(&GAPS));
        assert_eq!(
            bits(&constant("lf_mixer_mixer_chroma_ramp_edge")),
            bits(&[CHROMA_RAMP_EDGE])
        );
        assert_eq!(
            bits(&constant("lf_mixer_mixer_grey_ramp_edge")),
            bits(&[GREY_RAMP_EDGE])
        );
        for (name, matrix) in crate::colour::oklab::MATRICES {
            for (row, values) in matrix.iter().enumerate() {
                assert_eq!(
                    bits(&constant(&format!("lf_mixer_mixer_{name}_{row}"))),
                    bits(values),
                    "{name} row {row}"
                );
            }
        }
    }

    /// The mixer layer's CPU colour cost: the units one layer compiles to, applied row by row as
    /// the host applies them, for HSL alone, grading alone and both. Two figures: a 24 MP
    /// (6000 × 4000) frame on the shared Rayon pool, and one thread's least time per pixel over
    /// many passes of a 64 Ki-pixel slice, the figure least exposed to a loaded host's scheduling.
    /// Each case's output over the whole input pattern is hashed, so two builds can be compared
    /// byte for byte. A measurement, not a gate; its figures are scoped to the host that ran it.
    #[test]
    #[ignore = "measurement, run explicitly in release"]
    fn measure_the_mixer_colour_cost_at_24_mp() {
        use crate::modules::{MixerModule, Processing, ToolModule};
        use rayon::prelude::*;
        use serde_json::json;
        const WIDTH: usize = 6000;
        const HEIGHT: usize = 4000;
        const SAMPLES: usize = 9;
        const SLICE: usize = 1 << 16;
        const PASSES: usize = 400;
        let hsl = json!({
            "red-hue": 30, "orange-saturation": -40, "green-saturation": 40,
            "aqua-hue": -25, "blue-luminance": -30, "magenta-saturation": 25
        });
        let grading = json!({
            "grade-shadows-hue": 190, "grade-shadows-saturation": 60,
            "grade-midtones-hue": 35, "grade-midtones-saturation": 25,
            "grade-midtones-luminance": 15, "grade-highlights-hue": 55,
            "grade-highlights-saturation": 60, "grade-highlights-luminance": -45,
            "grade-global-hue": 300, "grade-global-saturation": 10,
            "grade-global-luminance": 20, "grade-blending": 35, "grade-balance": -20
        });
        let folded = json!({
            "grade-shadows-hue": 190, "grade-shadows-saturation": 60,
            "grade-midtones-luminance": 15, "grade-highlights-hue": 55,
            "grade-highlights-saturation": 60, "grade-global-luminance": 20
        });
        let both = |grade: &Value| {
            let mut payload = hsl.as_object().unwrap().clone();
            payload.extend(grade.as_object().unwrap().clone());
            Value::Object(payload)
        };
        let pixels: Vec<[f32; 3]> = awkward_pixels(WIDTH * 64);
        let module = MixerModule::new();
        let stage = crate::Stage {
            width: WIDTH as u32,
            height: HEIGHT as u32,
        };
        for (name, payload) in [
            ("HSL alone", hsl.clone()),
            ("grading alone (every wheel, Blending 35)", grading.clone()),
            (
                "grading alone (folded luminance, default Blending)",
                folded.clone(),
            ),
            ("HSL and grading (every wheel, Blending 35)", both(&grading)),
            (
                "HSL and grading (folded luminance, default Blending)",
                both(&folded),
            ),
        ] {
            let Processing::Color(operation) = module
                .compile(
                    super::super::MIXER_EFFECT,
                    super::super::MIXER_EFFECT_FORMAT,
                    &payload,
                    crate::CompileStage::exact(stage),
                )
                .unwrap()
            else {
                panic!("a colour operation");
            };
            let apply = |rows: &mut [[f32; 3]]| {
                for (y, row) in rows.chunks_mut(WIDTH).enumerate() {
                    for unit in operation.units() {
                        unit.apply_row(y as u32, 0, row);
                    }
                }
            };
            let mut frame = vec![[0.0f32; 3]; WIDTH * HEIGHT];
            let mut times = Vec::with_capacity(SAMPLES);
            for _ in 0..SAMPLES {
                for chunk in frame.chunks_mut(pixels.len()) {
                    chunk.copy_from_slice(&pixels[..chunk.len()]);
                }
                let start = std::time::Instant::now();
                frame
                    .par_chunks_mut(WIDTH)
                    .enumerate()
                    .for_each(|(y, row)| {
                        for unit in operation.units() {
                            unit.apply_row(y as u32, 0, row);
                        }
                    });
                times.push(start.elapsed().as_secs_f64() * 1e3);
                std::hint::black_box(&frame);
            }
            times.sort_by(f64::total_cmp);
            let slice = &mut frame[..SLICE];
            let mut single = f64::INFINITY;
            for _ in 0..PASSES {
                slice.copy_from_slice(&pixels[..SLICE]);
                let start = std::time::Instant::now();
                apply(slice);
                single = single.min(start.elapsed().as_secs_f64() * 1e9 / SLICE as f64);
                std::hint::black_box(&slice);
            }
            let mut pattern = pixels.clone();
            apply(&mut pattern);
            let checksum = pattern
                .iter()
                .flatten()
                .fold(0xcbf2_9ce4_8422_2325u64, |hash, value| {
                    (hash ^ u64::from(value.to_bits())).wrapping_mul(0x0100_0000_01b3)
                });
            let units: Vec<String> = operation.units().iter().map(|u| u.describe()).collect();
            println!(
                "{name}: {} unit(s); 24 MP median {:.1} ms, min {:.1} ms, max {:.1} ms over \
                 {SAMPLES} samples on {} Rayon threads; one thread least {single:.1} ns/pixel \
                 over {PASSES} passes; output {checksum:016x}; units {units:?}",
                operation.units().len(),
                times[SAMPLES / 2],
                times[0],
                times[SAMPLES - 1],
                rayon::current_num_threads()
            );
        }
    }
}
