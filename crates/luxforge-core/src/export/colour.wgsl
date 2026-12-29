// An export's colour space on the GPU, beside its CPU unit in `colour.rs`: linear sRGB to the
// output's linear RGB, in the same f32 arithmetic and order. Nothing is clamped.
//
// Words: 0 to 8 the matrix by rows, each the f32 the CPU unit holds.

fn lf_colour_space(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    return vec3<f32>(
        lf_f32(words) * rgb.x + lf_f32(words + 1u) * rgb.y + lf_f32(words + 2u) * rgb.z,
        lf_f32(words + 3u) * rgb.x + lf_f32(words + 4u) * rgb.y + lf_f32(words + 5u) * rgb.z,
        lf_f32(words + 6u) * rgb.x + lf_f32(words + 7u) * rgb.y + lf_f32(words + 8u) * rgb.z,
    );
}
