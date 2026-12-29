// Point colour on the GPU, beside its CPU unit in `unit.rs`, in the same f32 arithmetic and order:
// each point near the pixel's Oklab colour adds its share of a turn, a chroma gain and a luminance
// amount. A pixel no point reaches passes untouched. The Oklab conversion is
// `crate::colour::oklab`'s, restated because a program declares every name it uses.
//
// Words: 0 the number of points; then 10 for each: lightness, chroma, the hue's cosine and sine,
// one over the widths in lightness, chroma and radians of hue, the turn in radians, the chroma gain
// and the luminance amount.

// Linear sRGB to LMS.
const lf_point_colour_m1_0 = vec3<f32>(0.4122214708, 0.5363325363, 0.0514459929);
const lf_point_colour_m1_1 = vec3<f32>(0.2119034982, 0.6806995451, 0.1073969566);
const lf_point_colour_m1_2 = vec3<f32>(0.0883024619, 0.2817188376, 0.6299787005);
// LMS' to Oklab.
const lf_point_colour_m2_0 = vec3<f32>(0.2104542553, 0.7936177850, -0.0040720468);
const lf_point_colour_m2_1 = vec3<f32>(1.9779984951, -2.4285922050, 0.4505937099);
const lf_point_colour_m2_2 = vec3<f32>(0.0259040371, 0.7827717662, -0.8086757660);
// Oklab to LMS'.
const lf_point_colour_m2_inv_0 = vec3<f32>(1.0, 0.3963377774, 0.2158037573);
const lf_point_colour_m2_inv_1 = vec3<f32>(1.0, -0.1055613458, -0.0638541728);
const lf_point_colour_m2_inv_2 = vec3<f32>(1.0, -0.0894841775, -1.2914855480);
// LMS to linear sRGB.
const lf_point_colour_m1_inv_0 = vec3<f32>(4.0767416621, -3.3077115913, 0.2309699292);
const lf_point_colour_m1_inv_1 = vec3<f32>(-1.2684380046, 2.6097574011, -0.3413193965);
const lf_point_colour_m1_inv_2 = vec3<f32>(-0.0041960863, -0.7034186147, 1.7076147010);

// The matrix-vector product, each row summed left to right.
fn lf_point_colour_rows(r0: vec3<f32>, r1: vec3<f32>, r2: vec3<f32>, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        r0.x * v.x + r0.y * v.y + r0.z * v.z,
        r1.x * v.x + r1.y * v.y + r1.z * v.z,
        r2.x * v.x + r2.y * v.y + r2.z * v.z,
    );
}

// The signed cube root, finite for every finite x. WGSL has no cbrt: the power function's
// estimate is refined by one Newton step, written so that no intermediate overflows.
fn lf_point_colour_cbrt(x: f32) -> f32 {
    let a = abs(x);
    if a == 0.0 {
        return x;
    }
    var y = pow(a, 1.0 / 3.0);
    if y > 0.0 {
        y = (2.0 * y + a / (y * y)) / 3.0;
    }
    return select(y, -y, x < 0.0);
}

fn lf_point_colour_to_oklab(rgb: vec3<f32>) -> vec3<f32> {
    let lms = lf_point_colour_rows(lf_point_colour_m1_0, lf_point_colour_m1_1, lf_point_colour_m1_2, rgb);
    let root = vec3<f32>(
        lf_point_colour_cbrt(lms.x),
        lf_point_colour_cbrt(lms.y),
        lf_point_colour_cbrt(lms.z),
    );
    return lf_point_colour_rows(lf_point_colour_m2_0, lf_point_colour_m2_1, lf_point_colour_m2_2, root);
}

// An achromatic colour (a = b = 0) reconstructs to L^3 in all three channels, as the CPU's does.
fn lf_point_colour_from_oklab(lab: vec3<f32>) -> vec3<f32> {
    if lab.y == 0.0 && lab.z == 0.0 {
        return vec3<f32>(lab.x * lab.x * lab.x);
    }
    let root = lf_point_colour_rows(
        lf_point_colour_m2_inv_0,
        lf_point_colour_m2_inv_1,
        lf_point_colour_m2_inv_2,
        lab,
    );
    return lf_point_colour_rows(
        lf_point_colour_m1_inv_0,
        lf_point_colour_m1_inv_1,
        lf_point_colour_m1_inv_2,
        root * root * root,
    );
}

fn lf_point_colour_smooth(x: f32) -> f32 {
    let c = clamp(x, 0.0, 1.0);
    return c * c * (3.0 - 2.0 * c);
}

fn lf_point_colour(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    let lab = lf_point_colour_to_oklab(rgb);
    let count = lf_word(words);
    if count == 0u || (lab.y == 0.0 && lab.z == 0.0) {
        return rgb;
    }
    let chroma = sqrt(lab.y * lab.y + lab.z * lab.z);
    let ramp = lf_point_colour_smooth(chroma / 0.02);
    var reached = false;
    var total = vec3<f32>(0.0);
    for (var index = 0u; index < count; index += 1u) {
        let at = words + 1u + 10u * index;
        let along = lf_f32(at + 2u);
        let across = lf_f32(at + 3u);
        let turn = atan2(along * lab.z - across * lab.y, along * lab.y + across * lab.z);
        let offset = vec3<f32>(
            (lab.x - lf_f32(at)) * lf_f32(at + 4u),
            (chroma - lf_f32(at + 1u)) * lf_f32(at + 5u),
            turn * lf_f32(at + 6u),
        );
        let distance = sqrt(offset.x * offset.x + offset.y * offset.y + offset.z * offset.z);
        if distance < 1.0 {
            reached = true;
            let weight = ramp * lf_point_colour_smooth((1.0 - distance) / 0.8);
            total += weight * vec3<f32>(lf_f32(at + 7u), lf_f32(at + 8u), lf_f32(at + 9u));
        }
    }
    if !reached {
        return rgb;
    }
    let s = sin(total.x);
    let c = cos(total.x);
    let scale = max(1.0 + total.y, 0.0);
    let core = clamp(lab.x, 0.0, 1.0);
    var lifted = 0.0;
    if core > 0.0 {
        lifted = pow(core, exp2(-total.z));
    }
    return lf_point_colour_from_oklab(vec3<f32>(
        lifted + (lab.x - core),
        scale * (lab.y * c - lab.z * s),
        scale * (lab.y * s + lab.z * c),
    ));
}
