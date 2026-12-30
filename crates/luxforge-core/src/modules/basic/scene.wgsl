// The Basic module's scene unit on the GPU, beside its CPU unit in `scene.rs`: each channel of
// linear sRGB shifted by its stops on the scene scale, `S(x) = log2(x) + lift(log2(x))`, and back,
// unclamped. Zero and negative values take the plain gain. The CPU unit evaluates in f64; this
// program in f32, held to it within the pointwise output limits.
//
// Words: 0 to 2 are red's, green's and blue's shift in stops, the CPU unit's narrowed to f32; 3 is
// 1 when the input is scene-referred (a RAW photo's development), where the stops are plain gains.
//
// The storage block is the CPU unit's tables, 33 values each: the knots in stops, the lift at each
// and their sum, the scene log at each, which rises from knot to knot.

const lf_basic_scene_last: u32 = 32u;

fn lf_basic_scene_knot(block: u32, i: u32) -> f32 {
    return lf_block_f32(block + i);
}

fn lf_basic_scene_lift(block: u32, i: u32) -> f32 {
    return lf_block_f32(block + 33u + i);
}

fn lf_basic_scene_sum(block: u32, i: u32) -> f32 {
    return lf_block_f32(block + 66u + i);
}

fn lf_basic_scene_log(x: f32, block: u32) -> f32 {
    let u = log2(x);
    if (u <= lf_basic_scene_knot(block, 0u)) {
        return u + lf_basic_scene_lift(block, 0u);
    }
    if (u >= lf_basic_scene_knot(block, lf_basic_scene_last)) {
        return u + lf_basic_scene_lift(block, lf_basic_scene_last);
    }
    // The last knot at or below u. The knots are two even grids, three eighths of a stop apart
    // up to -1.5 and one eighth above; a value just under a knot may round up to it.
    var i = select(u32((u + 9.0) * (8.0 / 3.0)), 20u + u32((u + 1.5) * 8.0), u >= -1.5);
    i -= select(0u, 1u, lf_basic_scene_knot(block, i) > u);
    let k0 = lf_basic_scene_knot(block, i);
    let l0 = lf_basic_scene_lift(block, i);
    let t = (u - k0) / (lf_basic_scene_knot(block, i + 1u) - k0);
    return u + l0 + t * (lf_basic_scene_lift(block, i + 1u) - l0);
}

fn lf_basic_scene_unlog(z: f32, block: u32) -> f32 {
    if (z <= lf_basic_scene_sum(block, 0u)) {
        return exp2(z - lf_basic_scene_lift(block, 0u));
    }
    if (z >= lf_basic_scene_sum(block, lf_basic_scene_last)) {
        return exp2(z - lf_basic_scene_lift(block, lf_basic_scene_last));
    }
    // Inside the 32 intervals, five fixed comparisons find the last knot at
    // or below z. Only the index changes across lanes, even at a knot.
    var i = select(0u, 16u, lf_basic_scene_sum(block, 16u) <= z);
    i += select(0u, 8u, lf_basic_scene_sum(block, i + 8u) <= z);
    i += select(0u, 4u, lf_basic_scene_sum(block, i + 4u) <= z);
    i += select(0u, 2u, lf_basic_scene_sum(block, i + 2u) <= z);
    i += select(0u, 1u, lf_basic_scene_sum(block, i + 1u) <= z);
    let k0 = lf_basic_scene_knot(block, i);
    let z0 = lf_basic_scene_sum(block, i);
    let z1 = lf_basic_scene_sum(block, i + 1u);
    let width = lf_basic_scene_knot(block, i + 1u) - k0;
    return exp2(k0 + (z - z0) / (z1 - z0) * width);
}

fn lf_basic_scene_shift(x: f32, stops: f32, block: u32) -> f32 {
    if (x > 0.0) {
        return lf_basic_scene_unlog(lf_basic_scene_log(x, block) + stops, block);
    }
    return x * exp2(stops);
}

fn lf_basic_scene(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    let stops = vec3<f32>(lf_f32(words), lf_f32(words + 1u), lf_f32(words + 2u));
    if (lf_f32(words + 3u) > 0.5) {
        return rgb * exp2(stops);
    }
    return vec3<f32>(
        lf_basic_scene_shift(rgb.x, stops.x, block),
        lf_basic_scene_shift(rgb.y, stops.y, block),
        lf_basic_scene_shift(rgb.z, stops.z, block),
    );
}
