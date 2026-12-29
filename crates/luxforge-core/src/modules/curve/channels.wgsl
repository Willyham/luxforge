// The Tone curve module's channel curves on the GPU, beside their CPU unit in `channels.rs`: each
// encoded channel through its own curve, in the same f32 arithmetic and order as
// `ChannelCurves::apply_row`. Nothing is clamped.
//
// Words, four a channel in the order red, green, blue: 0 the knot count n (2 to 16), an integer, or
// 0 for a channel that passes untouched; 1 the curve's first value; 2 its last value; 3 where the
// curve starts in the block, an integer.
// Block, for each curve: the n knots x_i; then the n - 1 inverse widths 1 / h_i; then each
// segment's coefficients [c0, c1, c2, c3] in t. Every value is the f32 the CPU unit holds.

fn lf_curve_channels_encode(linear: f32) -> f32 {
    if linear <= 0.0031308 {
        return 12.92 * linear;
    }
    return 1.055 * pow(linear, 1.0f / 2.4f) - 0.055;
}

fn lf_curve_channels_decode(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        return encoded / 12.92;
    }
    return pow((encoded + 0.055) / 1.055, 2.4);
}

// C(x) by the design's five rules: the unit-slope tails, the flat holds, and otherwise the later
// segment whose left knot is at or below x, with t clamped so a collapsed segment keeps C within
// its knot values.
fn lf_curve_channels_value(x: f32, words: u32, block: u32) -> f32 {
    let n = lf_word(words);
    if x < 0.0 {
        return lf_f32(words + 1u) + x;
    }
    if x > 1.0 {
        return lf_f32(words + 2u) + (x - 1.0);
    }
    if x <= lf_block_f32(block) {
        return lf_f32(words + 1u);
    }
    if x >= lf_block_f32(block + n - 1u) {
        return lf_f32(words + 2u);
    }
    // The knots are non-decreasing, so the knots at or below x are a prefix of them.
    var below = 0u;
    for (var k = 0u; k < n; k++) {
        if lf_block_f32(block + k) <= x {
            below += 1u;
        }
    }
    let i = min(below - 1u, n - 2u);
    let t = clamp((x - lf_block_f32(block + i)) * lf_block_f32(block + n + i), 0.0, 1.0);
    let c = block + 2u * n - 1u + 4u * i;
    return lf_block_f32(c)
        + t * (lf_block_f32(c + 1u) + t * (lf_block_f32(c + 2u) + t * lf_block_f32(c + 3u)));
}

fn lf_curve_channels_apply(value: f32, words: u32, block: u32) -> f32 {
    if lf_word(words) == 0u {
        return value;
    }
    return lf_curve_channels_decode(
        lf_curve_channels_value(
            lf_curve_channels_encode(value),
            words,
            block + lf_word(words + 3u),
        ),
    );
}

fn lf_curve_channels(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    return vec3<f32>(
        lf_curve_channels_apply(rgb.x, words, block),
        lf_curve_channels_apply(rgb.y, words + 4u, block),
        lf_curve_channels_apply(rgb.z, words + 8u, block),
    );
}
