// The Colour mixer's camera calibration on the GPU, beside its CPU unit in `calibration.rs`: the
// moved primaries' matrix and then the shadow tint, in the same f32 arithmetic and order as
// `Calibration::apply_row`. Nothing is clamped.
//
// Words: 0 to 8 the matrix by rows; 9 the stops of green and 10 the stops of red and blue a full
// shadow weight gives, both 0 without a tint. Each is the f32 the CPU unit holds.

const lf_mixer_calibration_pivot: f32 = 0.1;

fn lf_mixer_calibration(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    let moved = vec3<f32>(
        lf_f32(words) * rgb.x + lf_f32(words + 1u) * rgb.y + lf_f32(words + 2u) * rgb.z,
        lf_f32(words + 3u) * rgb.x + lf_f32(words + 4u) * rgb.y + lf_f32(words + 5u) * rgb.z,
        lf_f32(words + 6u) * rgb.x + lf_f32(words + 7u) * rgb.y + lf_f32(words + 8u) * rgb.z,
    );
    let green = lf_f32(words + 9u);
    if green == 0.0 {
        return moved;
    }
    let luminance = 0.2126 * moved.x + 0.7152 * moved.y + 0.0722 * moved.z;
    let root = lf_mixer_calibration_pivot / (lf_mixer_calibration_pivot + max(luminance, 0.0));
    let weight = root * root;
    let others = exp2(lf_f32(words + 10u) * weight);
    return vec3<f32>(moved.x * others, moved.y * exp2(green * weight), moved.z * others);
}
