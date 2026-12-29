// An export's colour space on the GPU, beside its CPU unit in `colour.rs`: linear sRGB to the
// output's linear RGB, in the same f32 arithmetic and order, and for a space with a plain power
// curve the value whose sRGB code is that space's. Nothing is clamped.
//
// Words: 0 to 8 the matrix by rows, 9 the power or 0 for none, each the f32 the CPU unit holds.

fn lf_colour_space_recoded(linear: f32, power: f32) -> f32 {
    if linear == 0.0 {
        return 0.0;
    }
    let encoded = pow(abs(linear), power);
    var value = encoded / 12.92;
    if encoded > 0.04045 {
        value = pow((encoded + 0.055) / 1.055, 2.4);
    }
    return sign(linear) * value;
}

fn lf_colour_space(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    let out = vec3<f32>(
        lf_f32(words) * rgb.x + lf_f32(words + 1u) * rgb.y + lf_f32(words + 2u) * rgb.z,
        lf_f32(words + 3u) * rgb.x + lf_f32(words + 4u) * rgb.y + lf_f32(words + 5u) * rgb.z,
        lf_f32(words + 6u) * rgb.x + lf_f32(words + 7u) * rgb.y + lf_f32(words + 8u) * rgb.z,
    );
    let power = lf_f32(words + 9u);
    if power == 0.0 {
        return out;
    }
    return vec3<f32>(
        lf_colour_space_recoded(out.x, power),
        lf_colour_space_recoded(out.y, power),
        lf_colour_space_recoded(out.z, power),
    );
}
