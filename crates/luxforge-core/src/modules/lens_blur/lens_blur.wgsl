// Lens blur (docs/design/lens-blur.md): block means of the colour beside their nearness, the gather
// over each block's disc, and the blend of the levels by how much blur reaches a pixel.
//
// A level's words: 0 the block's side, 1 how many blocks away it reads, 2 the largest radius in
// blocks, 3 the largest in pixels, 4 the focus, 5 half the depth in focus, 6 and 7 the stage's size,
// 8 and 9 the map's. The storage block is the map, two cells a word.

const lf_lens_blur_nearer: f32 = 20.0;

fn lf_lens_blur_cell(block: u32, width: u32, x: u32, y: u32) -> f32 {
    let at = y * width + x;
    return f32((lf_block_word(block + at / 2u) >> (16u * (at % 2u))) & 0xffffu) / 65535.0;
}

// The nearness at `at`, the photo's sides being 1, bilinearly.
fn lf_lens_blur_depth(at: vec2<f32>, words: u32, block: u32) -> f32 {
    let size = vec2<u32>(lf_word(words + 8u), lf_word(words + 9u));
    let last = vec2<f32>(size - vec2<u32>(1u));
    let place = clamp(at * vec2<f32>(size) - 0.5, vec2<f32>(0.0), last);
    let low = vec2<u32>(floor(place));
    let high = min(low + vec2<u32>(1u), size - vec2<u32>(1u));
    let f = place - floor(place);
    let top = lf_lens_blur_cell(block, size.x, low.x, low.y) * (1.0 - f.x)
        + lf_lens_blur_cell(block, size.x, high.x, low.y) * f.x;
    let bottom = lf_lens_blur_cell(block, size.x, low.x, high.y) * (1.0 - f.x)
        + lf_lens_blur_cell(block, size.x, high.x, high.y) * f.x;
    return top * (1.0 - f.y) + bottom * f.y;
}

// The radius of the blur at a nearness, in the level's blocks.
fn lf_lens_blur_radius(depth: f32, words: u32) -> f32 {
    let away = max(abs(depth - lf_f32(words + 4u)) - lf_f32(words + 5u), 0.0);
    let pixels = lf_f32(words + 3u) * min(2.0 * away, 1.0);
    return min(pixels / f32(lf_word(words)), lf_f32(words + 2u));
}

fn lf_lens_blur_means(at: vec2<i32>, words: u32, block: u32) {
    let s = i32(lf_word(words));
    let origin = lf_origin();
    let cell = at + origin / vec2<i32>(s);
    let first = max(cell * s - origin, vec2<i32>(0));
    let end = min((cell + vec2<i32>(1)) * s - origin, lf_size());
    var sum = vec3<f32>(0.0);
    for (var y = first.y; y < end.y; y++) {
        for (var x = first.x; x < end.x; x++) {
            sum += lf_source(vec2<i32>(x, y));
        }
    }
    let count = max(end - first, vec2<i32>(1));
    let stage = vec2<f32>(f32(lf_word(words + 6u)), f32(lf_word(words + 7u)));
    let centre = (vec2<f32>(cell) + 0.5) * f32(s) / stage;
    lf_store(
        at,
        vec4<f32>(sum / f32(count.x * count.y), lf_lens_blur_depth(centre, words, block)),
    );
}

fn lf_lens_blur_gather(at: vec2<i32>, words: u32, block: u32) {
    let reach = i32(lf_word(words + 1u));
    let cap = lf_f32(words + 2u);
    let size = lf_plane_size(0u);
    let depth = lf_plane(0u, at).w;
    let radius = lf_lens_blur_radius(depth, words);
    var sum = vec3<f32>(0.0);
    var total = 0.0;
    var reached = radius;
    for (var dy = -reach; dy <= reach; dy++) {
        for (var dx = -reach; dx <= reach; dx++) {
            let there = at + vec2<i32>(dx, dy);
            let away = sqrt(f32(dx * dx + dy * dy));
            if away >= cap + 0.5 || any(there < vec2<i32>(0)) || any(there >= size) {
                continue;
            }
            let source = lf_plane(0u, there);
            let wide = lf_lens_blur_radius(source.w, words);
            let nearer = clamp((source.w - depth) * lf_lens_blur_nearer, 0.0, 1.0);
            let disc = nearer * wide + (1.0 - nearer) * min(wide, radius);
            let area = max(wide, 0.5);
            let weight = clamp(disc + 0.5 - away, 0.0, 1.0) / (area * area);
            sum += weight * source.xyz;
            total += weight;
            reached = max(reached, nearer * clamp(wide + 0.5 - away, 0.0, 1.0) * min(wide, 3.0));
        }
    }
    lf_store(at, vec4<f32>(sum / total, reached * f32(lf_word(words))));
}

// The levels blended over the pixel, fine first. Words: 0 how many, then each one's block side, the
// blur in pixels it begins to show at and one over how much more shows it alone.
fn lf_lens_blur_apply(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    var result = rgb;
    let origin = lf_origin();
    for (var level = 0u; level < lf_word(words); level++) {
        let own = words + 1u + 3u * level;
        let s = i32(lf_word(own));
        let place = (vec2<f32>(origin + at) + 0.5) / f32(s) - 0.5;
        let low = floor(place);
        let f = place - low;
        let base = vec2<i32>(low) - origin / vec2<i32>(s);
        let slot = planes + level;
        let top = lf_plane(slot, base) * (1.0 - f.x)
            + lf_plane(slot, base + vec2<i32>(1, 0)) * f.x;
        let bottom = lf_plane(slot, base + vec2<i32>(0, 1)) * (1.0 - f.x)
            + lf_plane(slot, base + vec2<i32>(1, 1)) * f.x;
        let blur = top * (1.0 - f.y) + bottom * f.y;
        let t = clamp((blur.w - lf_f32(own + 1u)) * lf_f32(own + 2u), 0.0, 1.0);
        result += t * t * (3.0 - 2.0 * t) * (blur.xyz - result);
    }
    return result;
}
