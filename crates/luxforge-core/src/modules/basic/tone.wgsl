// The Basic module's Tone unit on the GPU, beside its CPU unit in `tone.rs`: the frozen global
// luminance curve, Whites/Blacks, then Shadows, then Highlights, then Contrast, on the pixel's
// encoded Rec. 709 luminance in the unit's domain, with RGB reconstructed by the luminance ratio
// above the lifted black. The same f32 arithmetic in the same order as `Tone::apply_row`; nothing
// is clamped but the blend weight's own input.
//
// Words:
//   0  Contrast's branch: 0 identity, 1 positive S-curve, 2 its reflection;
//      3 and 4 use the stable small-alpha form of the corresponding curve
//   1  alpha
//   2  g(0)
//   3  1 / (g(1) - g(0))
//   4  kappa, negative Contrast's reflection weight
//   5  Shadows' e^-k
//   6  Highlights' e^-k
//   7  the black point after the crossing-prevention clamp
//   8  1 / (white point - black point)
//   9  the domain's white, the linear luminance the curve's white stands for
//  10  1 / the domain's white
//  11  the ratio carrying a luminance into Shadows' domain, 1 where the domains are equal
//  12  the ratio carrying it back
//  13  the linear luminance black is lifted to, 0 where Blacks does not lift it
//  14  word 11 to the power 1/2.4, and
//  15  word 12 to the power 1/2.4: what the carry scales an encoded value by
// Each is the f32 the CPU unit holds, computed once in f64 and narrowed exactly as its own.

const lf_basic_tone_near_black: f32 = 1e-6;

// The logistic's exponent is held within +-80 so `exp` is never asked for a value it cannot
// represent: past that bound the logistic is 0 or 1 to every bit an f32 holds, as the CPU's
// `exp`, which overflows to infinity there, gives it.
const lf_basic_tone_exponent_bound: f32 = 80.0;

fn lf_basic_tone_encode(linear: f32) -> f32 {
    if linear <= 0.0031308 {
        return 12.92 * linear;
    }
    return 1.055 * pow(linear, 1.0f / 2.4f) - 0.055;
}

fn lf_basic_tone_decode(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        return encoded / 12.92;
    }
    return pow((encoded + 0.055) / 1.055, 2.4);
}

// encode(decode(x) * ratio), `root` the ratio to the power 1/2.4: a scale about the encoding's
// offset with both ends in its power segment, a plain product with both in its linear one, and the
// powers only for a value carried from one into the other.
fn lf_basic_tone_carry(x: f32, ratio: f32, root: f32) -> f32 {
    if x > 0.04045 {
        let carried = (x + 0.055) * root - 0.055;
        if carried > 0.04045 {
            return carried;
        }
    } else {
        let carried = x * ratio;
        if carried <= 0.04045 {
            return carried;
        }
    }
    return lf_basic_tone_encode(lf_basic_tone_decode(x) * ratio);
}

// B_k(x) = x / (x + (1 - x) e^-k) on (0, 1), passed straight through outside it.
fn lf_basic_tone_odds_bias(x: f32, exp_neg_k: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 {
        return x;
    }
    return x / (x + (1.0 - x) * exp_neg_k);
}

fn lf_basic_tone_blend_weight(x: f32) -> f32 {
    let complement = 1.0 - clamp(x, 0.0, 1.0);
    return complement * complement;
}

// tanh(z)/z with its even, finite zero limit. The Taylor remainder below 0.01 is below f32
// rounding; tanh(10) rounds to one, so its large arguments never reach the backend's exp.
fn lf_basic_tone_tanhc(value: f32) -> f32 {
    let magnitude = abs(value);
    if magnitude < 0.01 {
        let square = value * value;
        return 1.0 + square * (-1.0 / 3.0 + square * (2.0 / 15.0));
    }
    if magnitude >= 10.0 {
        return 1.0 / magnitude;
    }
    return tanh(value) / value;
}

fn lf_basic_tone_curve(input: f32, words: u32) -> f32 {
    // Whites and Blacks.
    var x = (input - lf_f32(words + 7u)) * lf_f32(words + 8u);
    // Shadows, in its own domain where that differs.
    let to_shadows = lf_f32(words + 11u);
    if to_shadows != 1.0 {
        x = lf_basic_tone_carry(x, to_shadows, lf_f32(words + 14u));
    }
    let shadows = lf_basic_tone_blend_weight(x);
    x = shadows * lf_basic_tone_odds_bias(x, lf_f32(words + 5u)) + (1.0 - shadows) * x;
    if to_shadows != 1.0 {
        x = lf_basic_tone_carry(x, lf_f32(words + 12u), lf_f32(words + 15u));
    }
    // Highlights, mirrored about the midpoint.
    let mirrored = 1.0 - x;
    let highlights = lf_basic_tone_blend_weight(mirrored);
    let inner = highlights * lf_basic_tone_odds_bias(mirrored, lf_f32(words + 6u))
        + (1.0 - highlights) * mirrored;
    x = 1.0 - inner;
    // Contrast.
    let branch = lf_word(words);
    if branch == 0u {
        return x;
    }
    if branch >= 3u {
        if x == 0.0 || x == 1.0 {
            return x;
        }
        let distance = x - 0.5;
        let s = 0.5 + distance * lf_basic_tone_tanhc((lf_f32(words + 1u) * 0.5) * distance)
            / lf_f32(words + 4u);
        if branch == 3u {
            return s;
        }
        return x - lf_f32(words + 4u) * (s - x);
    }
    let exponent = clamp(
        -lf_f32(words + 1u) * (x - 0.5),
        -lf_basic_tone_exponent_bound,
        lf_basic_tone_exponent_bound,
    );
    let g = 1.0 / (1.0 + exp(exponent));
    let s = (g - lf_f32(words + 2u)) * lf_f32(words + 3u);
    if branch == 1u {
        return s;
    }
    return x - lf_f32(words + 4u) * (s - x);
}

fn lf_basic_tone(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    let l_in = 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z;
    let l_out = lf_f32(words + 9u)
        * lf_basic_tone_decode(lf_basic_tone_curve(lf_basic_tone_encode(l_in * lf_f32(words + 10u)), words));
    if abs(l_in) < lf_basic_tone_near_black {
        return rgb + vec3<f32>(l_out - l_in);
    }
    // Over a zero floor this is the plain ratio.
    let l_floor = lf_f32(words + 13u);
    return vec3<f32>(l_floor) + rgb * ((l_out - l_floor) / l_in);
}
