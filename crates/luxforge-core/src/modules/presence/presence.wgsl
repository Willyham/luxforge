// The Presence module's Texture, Clarity and Dehaze on the GPU, beside the CPU units in
// `texture.rs`, `clarity.rs` and `dehaze.rs` and the filters they share in `filters.rs`, under the
// spatial convention (`render/gpu/spatial.rs`). The passes `gpu.rs` describes fill planes with the
// kernels below; each unit's apply then reads them at the pixel it draws. The operations are the
// CPU filters', in `f32`:
//
// - separable box means, the horizontal pass then the vertical, each a running sum along its run
//   of outputs, reseeded by a direct sum where each run starts (`lf_presence_sum_x`,
//   `lf_presence_sum_y`);
// - separable box minima and maxima, by direct comparison over the window (`lf_presence_extreme_x`,
//   `lf_presence_min_y` and the vertical maximum in `lf_presence_dehaze_transmission`);
// - the self-guided and guided filters' coefficients and smoothing, as finishes of the vertical
//   pass;
// - the 4x block reduction anchored at the stage origin, and the 16x one a global estimate is
//   taken from, over the boundary or, for a light link, into the whole stage's grid from each tile
//   of it (`lf_presence_reduce`), and the bilinear upsample of a guided filter's coefficients,
//   applied under the full-resolution guide (`lf_presence_upsample_guided`);
// - the compressive soft clip (`lf_presence_soft_clip`);
// - the atmospheric light, from the brightest dark-channel blocks (`lf_presence_atmosphere`).
//
// Every coefficient is a word the description writes from the CPU unit's own `f32`; the constants
// below are the shared colour equations, restated, and held to the CPU's bits by the core's tests.

const lf_presence_luma_r: f32 = 0.2126;
const lf_presence_luma_g: f32 = 0.7152;
const lf_presence_luma_b: f32 = 0.0722;
const lf_presence_near_black: f32 = 1e-6;
// tanh is 1 to every bit an f32 holds past 9.01; the argument is held inside +-16 so no
// implementation is asked for an exponent it cannot represent.
const lf_presence_tanh_bound: f32 = 16.0;

// The sum's forms: what one tap of the horizontal pass adds.
const lf_presence_form_plane: u32 = 0u;
const lf_presence_form_square: u32 = 1u;
const lf_presence_form_guided: u32 = 3u;

// The vertical pass's finishes: what it stores from the window's mean.
const lf_presence_finish_mean: u32 = 0u;
const lf_presence_finish_self: u32 = 1u;
const lf_presence_finish_guided: u32 = 2u;
const lf_presence_finish_residual: u32 = 3u;

// The horizontal extreme's forms.
const lf_presence_extreme_least: u32 = 0u;

// The reductions' forms.
const lf_presence_reduce_encoded: u32 = 0u;
const lf_presence_reduce_dehaze: u32 = 1u;
const lf_presence_reduce_blocks: u32 = 4u;

// Dehaze's apply modes.
const lf_presence_dehaze_add: u32 = 0u;
const lf_presence_dehaze_remove: u32 = 1u;
const lf_presence_dehaze_none: u32 = 2u;

// ---- The shared colour equations ---------------------------------------------------------------

fn lf_presence_encode(linear: f32) -> f32 {
    if linear <= 0.0031308 {
        return 12.92 * linear;
    }
    return 1.055 * pow(linear, 1.0f / 2.4f) - 0.055;
}

// Each channel encoded, and decoded.
fn lf_presence_encode_rgb(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(lf_presence_encode(rgb.x), lf_presence_encode(rgb.y), lf_presence_encode(rgb.z));
}

fn lf_presence_decode_rgb(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(lf_presence_decode(rgb.x), lf_presence_decode(rgb.y), lf_presence_decode(rgb.z));
}

fn lf_presence_decode(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        return encoded / 12.92;
    }
    return pow((encoded + 0.055) / 1.055, 2.4);
}

fn lf_presence_luma(rgb: vec3<f32>) -> f32 {
    return lf_presence_luma_r * rgb.x + lf_presence_luma_g * rgb.y + lf_presence_luma_b * rgb.z;
}

// Encoded luminance, the luminance units' working domain.
fn lf_presence_encoded(rgb: vec3<f32>) -> f32 {
    return lf_presence_encode(lf_presence_luma(rgb));
}

// The luminance-ratio reconstruction, with the additive rule near black.
fn lf_presence_reconstruct(rgb: vec3<f32>, l_in: f32, l_out: f32) -> vec3<f32> {
    if abs(l_in) < lf_presence_near_black {
        return rgb + vec3<f32>(l_out - l_in);
    }
    return rgb * (l_out / l_in);
}

// The compressive gain: `lim * tanh(raw / lim)` with `lim` the limit held inside the headroom,
// exactly zero for a zero excursion or no headroom.
fn lf_presence_soft_clip(raw: f32, encoded: f32, limit: f32) -> f32 {
    if raw == 0.0 {
        return 0.0;
    }
    var headroom = encoded;
    if raw > 0.0 {
        headroom = 1.0 - encoded;
    }
    let lim = min(limit, max(headroom, 0.0));
    if lim <= 0.0 {
        return 0.0;
    }
    return lim * tanh(clamp(raw / lim, -lf_presence_tanh_bound, lf_presence_tanh_bound));
}

// ---- The encoded input -------------------------------------------------------------------------

// The encoded luminance of the unit's input at `at`: what Texture's smoother and residual read, taken
// from the input once a texel however many taps read it.
fn lf_presence_encode_input(at: vec2<i32>, words: u32, block: u32) {
    lf_store(at, vec4<f32>(lf_presence_encoded(lf_source(at)), 0.0, 0.0, 0.0));
}

// ---- Separable box means -----------------------------------------------------------------------

// One tap of the horizontal pass at texel `at`.
fn lf_presence_tap(form: u32, at: vec2<i32>) -> vec4<f32> {
    switch form {
        case 1u: {
            let value = lf_plane(0u, at).x;
            return vec4<f32>(value, value * value, 0.0, 0.0);
        }
        case 3u: {
            let pair = lf_plane(0u, at);
            return vec4<f32>(pair.x, pair.y, pair.x * pair.x, pair.x * pair.y);
        }
        default: {
            return lf_plane(0u, at);
        }
    }
}

// The horizontal mean over 2r + 1 columns of each tap, edge-clamped, for `run` outputs from `at`:
// a direct sum where the run starts, then the entering tap added and the leaving one subtracted.
// Words: 0 the form, 1 r, 2 the run.
fn lf_presence_sum_x(at: vec2<i32>, words: u32, block: u32) {
    let form = lf_word(words);
    let r = i32(lf_word(words + 1u));
    let run = i32(lf_word(words + 2u));
    let n = f32(2 * r + 1);
    let end = min(at.x + run, lf_plane_size(0u).x);
    var sum = vec4<f32>(0.0);
    for (var dx = -r; dx <= r; dx++) {
        sum += lf_presence_tap(form, vec2<i32>(at.x + dx, at.y));
    }
    lf_store(at, sum / n);
    for (var x = at.x + 1; x < end; x++) {
        sum += lf_presence_tap(form, vec2<i32>(x + r, at.y))
            - lf_presence_tap(form, vec2<i32>(x - 1 - r, at.y));
        lf_store(vec2<i32>(x, at.y), sum / n);
    }
}

// What the vertical pass stores from the mean of its window at `at`.
fn lf_presence_finish(finish: u32, mean: vec4<f32>, at: vec2<i32>, eps: f32) -> vec4<f32> {
    switch finish {
        case 1u: {
            // The self-guided filter's coefficients: a = var / (var + eps), b = (1 - a) mean.
            let m = mean.x;
            let variance = max(mean.y - m * m, 0.0);
            let a = variance / (variance + eps);
            return vec4<f32>(a, (1.0 - a) * m, 0.0, 0.0);
        }
        case 2u: {
            // The guided filter's: a = cov / (var + eps), b = mean(I) - a mean(G).
            let mg = mean.x;
            let mi = mean.y;
            let variance = max(mean.z - mg * mg, 0.0);
            let covariance = mean.w - mg * mi;
            let a = covariance / (variance + eps);
            return vec4<f32>(a, mi - a * mg, 0.0, 0.0);
        }
        case 3u: {
            // Texture's residual: the guide in plane 1 less the smoother, q = mean(b) + mean(a) G.
            let guide = lf_plane(1u, at).x;
            return vec4<f32>(guide - (mean.y + mean.x * guide), 0.0, 0.0, 0.0);
        }
        default: {
            return mean;
        }
    }
}

// The vertical mean over 2r + 1 rows of plane 0, a running sum along `run` outputs from `at`,
// finished and stored. Words: 0 the finish, 1 r, 2 the run, 3 eps.
fn lf_presence_sum_y(at: vec2<i32>, words: u32, block: u32) {
    let finish = lf_word(words);
    let r = i32(lf_word(words + 1u));
    let run = i32(lf_word(words + 2u));
    let eps = lf_f32(words + 3u);
    let n = f32(2 * r + 1);
    let end = min(at.y + run, lf_plane_size(0u).y);
    var sum = vec4<f32>(0.0);
    for (var dy = -r; dy <= r; dy++) {
        sum += lf_plane(0u, vec2<i32>(at.x, at.y + dy));
    }
    lf_store(at, lf_presence_finish(finish, sum / n, at, eps));
    for (var y = at.y + 1; y < end; y++) {
        sum += lf_plane(0u, vec2<i32>(at.x, y + r)) - lf_plane(0u, vec2<i32>(at.x, y - 1 - r));
        let here = vec2<i32>(at.x, y);
        lf_store(here, lf_presence_finish(finish, sum / n, here, eps));
    }
}

// ---- Separable box extremes --------------------------------------------------------------------

// The horizontal minimum or maximum over 2r + 1 columns of one channel of plane 0. Words: 0 the
// channel, 1 r, 2 which.
fn lf_presence_extreme_x(at: vec2<i32>, words: u32, block: u32) {
    let channel = lf_word(words);
    let r = i32(lf_word(words + 1u));
    let least = lf_word(words + 2u) == lf_presence_extreme_least;
    var value = lf_plane(0u, at)[channel];
    for (var dx = -r; dx <= r; dx++) {
        let tap = lf_plane(0u, vec2<i32>(at.x + dx, at.y))[channel];
        value = select(max(value, tap), min(value, tap), least);
    }
    lf_store(at, vec4<f32>(value, 0.0, 0.0, 0.0));
}

// The vertical minimum over 2r + 1 rows of plane 0. Words: 0 r.
fn lf_presence_min_y(at: vec2<i32>, words: u32, block: u32) {
    let r = i32(lf_word(words));
    var value = lf_plane(0u, at).x;
    for (var dy = -r; dy <= r; dy++) {
        value = min(value, lf_plane(0u, vec2<i32>(at.x, at.y + dy)).x);
    }
    lf_store(at, vec4<f32>(value, 0.0, 0.0, 0.0));
}

// The maximum over 2r + 1 rows of plane 0 at `at`, the opening's last quarter.
fn lf_presence_max_y(at: vec2<i32>, r: i32) -> f32 {
    var value = lf_plane(0u, at).x;
    for (var dy = -r; dy <= r; dy++) {
        value = max(value, lf_plane(0u, vec2<i32>(at.x, at.y + dy)).x);
    }
    return value;
}

// Dehaze's raw transmission and guide on its reduced grid: the vertical maximum over 2r + 1 rows
// of plane 0, the opening's last quarter, is the dark channel, `t = base - slope dark^exponent`,
// and the guide is the encoded luminance of the reduced colour in plane 1. Stores `(guide, t)`.
// Words: 0 r, 1 base, 2 slope, 3 the exponent.
fn lf_presence_dehaze_transmission(at: vec2<i32>, words: u32, block: u32) {
    let dark = lf_presence_max_y(at, i32(lf_word(words)));
    // The power is taken only above 0, where every implementation agrees on it.
    var veil = 0.0;
    if dark > 0.0 {
        veil = pow(dark, lf_f32(words + 3u));
    }
    let guide = lf_presence_encoded(lf_plane(1u, at).xyz);
    lf_store(at, vec4<f32>(guide, lf_f32(words + 1u) - lf_f32(words + 2u) * veil, 0.0, 0.0));
}

// ---- Reductions --------------------------------------------------------------------------------

// The boundary texels `[x0, y0) .. [x1, y1)` reduced texel `at` of a plane reduced by `s` averages:
// its block of the stage, anchored at the stage origin, cut to the boundary.
fn lf_presence_block(at: vec2<i32>, s: i32) -> vec4<i32> {
    let origin = lf_origin();
    let first = origin / vec2<i32>(s) + at;
    let low = max(first * s - origin, vec2<i32>(0));
    let high = min((first + vec2<i32>(1)) * s - origin, lf_size());
    return vec4<i32>(low, high);
}

// The boundary texels `[x0, y0) .. [x1, y1)` block `at` of the whole stage's grid averages: the
// stage's pixels `at * s` up to the next block or the stage's far edge `stage`, wherever the
// boundary's window of the stage lies. A light link's tile holds every block it is run over whole,
// its origin a multiple of `s`.
fn lf_presence_stage_block(at: vec2<i32>, s: i32, stage: vec2<i32>) -> vec4<i32> {
    let origin = lf_origin();
    let low = max(at * s - origin, vec2<i32>(0));
    let high = min(min((at + vec2<i32>(1)) * s, stage) - origin, lf_size());
    return vec4<i32>(low, high);
}

// Where in the cell of side `cell` whose first pixel is `at` of its block the mean's one pixel lies:
// along each axis by the cell's place along the other, every offset once in `cell` cells for a
// power of two. The cell's first pixel at a side of 1, and in a block's first cell.
fn lf_presence_turned(at: vec2<i32>, cell: i32) -> vec2<i32> {
    let across = at.yx / cell;
    return (across * (cell / 2) + across / 2) % vec2<i32>(cell);
}

// The mean over one block of the unit's input, stored by form: the encoded luminance's mean
// (Clarity); the colour's mean beside its dark channel normalized by the atmospheric light in plane
// 0, `min_c clamp(encode(mean_c) / encode(A_c), 0, 1)` (Dehaze); or, for a light link, the colour's mean beside its
// channel minimum, which the atmospheric light is chosen by, of block `at` of the whole stage's
// grid. Words: 0 the form, 1 s, and for the stage's grid 2 and 3 the stage's width and height and
// 4 the side of the cells the mean takes one pixel each of, 1 for every pixel: past 1 the pixel's
// place in its cell turns from cell to cell, so at 4 a block's 16 pixels lie one to each of its
// columns and one to each of its rows, and a pattern of the pixels' own scale is not taken always
// at the same phase.
fn lf_presence_reduce(at: vec2<i32>, words: u32, block: u32) {
    let form = lf_word(words);
    let s = i32(lf_word(words + 1u));
    var cut = lf_presence_block(at, s);
    var cell = 1;
    if form == lf_presence_reduce_blocks {
        let stage = vec2<i32>(i32(lf_word(words + 2u)), i32(lf_word(words + 3u)));
        cut = lf_presence_stage_block(at, s, stage);
        cell = i32(lf_word(words + 4u));
    }
    var sum = vec3<f32>(0.0);
    var count = 0.0;
    for (var y = cut.y; y < cut.w; y += cell) {
        for (var x = cut.x; x < cut.z; x += cell) {
            let turned = lf_presence_turned(vec2<i32>(x, y) - cut.xy, cell);
            let pixel = vec2<i32>(x, y) + turned;
            if pixel.x >= cut.z || pixel.y >= cut.w {
                continue;
            }
            let rgb = lf_source(pixel);
            if form == lf_presence_reduce_encoded {
                sum.x += lf_presence_encoded(rgb);
            } else {
                sum += rgb;
            }
            count += 1.0;
        }
    }
    let mean = sum / count;
    if form == lf_presence_reduce_encoded {
        lf_store(at, vec4<f32>(mean.x, 0.0, 0.0, 0.0));
    } else if form == lf_presence_reduce_dehaze {
        let light = lf_presence_encode_rgb(lf_plane(0u, vec2<i32>(0)).xyz);
        let normalized =
            clamp(lf_presence_encode_rgb(mean) / light, vec3<f32>(0.0), vec3<f32>(1.0));
        lf_store(at, vec4<f32>(mean, min(normalized.x, min(normalized.y, normalized.z))));
    } else {
        lf_store(at, vec4<f32>(mean, min(mean.x, min(mean.y, mean.z))));
    }
}

// ---- The atmospheric light ---------------------------------------------------------------------

// An f32's order as an unsigned key: larger keys for larger values, -0 below +0, as the CPU's
// total order sorts them.
fn lf_presence_key(value: f32) -> u32 {
    let bits = bitcast<u32>(value);
    if (bits & 0x80000000u) != 0u {
        return ~bits;
    }
    return bits | 0x80000000u;
}

// The sum of `lf_shared[0..256]` over the workgroup, which every lane reads.
fn lf_presence_total(lane: u32, value: f32) -> f32 {
    lf_shared[lane] = value;
    workgroupBarrier();
    for (var stride = 128u; stride > 0u; stride = stride >> 1u) {
        if lane < stride {
            lf_shared[lane] += lf_shared[lane + stride];
        }
        workgroupBarrier();
    }
    let total = lf_shared[0];
    workgroupBarrier();
    return total;
}

// Find the wanted-th largest key in four byte passes, most significant
// first. The rank within the chosen bucket is also how many tied blocks
// we need once the key is complete. No rounded counts or key comparisons.
fn lf_presence_rank(lane: u32, n: u32, width: u32, wanted: u32) -> vec2<u32> {
    var prefix = 0u;
    var mask = 0u;
    var rank = wanted;
    for (var step = 0u; step < 4u; step++) {
        let shift = 24u - step * 8u;
        atomicStore(&lf_bins[lane], 0u);
        workgroupBarrier();
        // Adjacent lanes read adjacent texels. Only the threshold matters
        // here. The final sum still reads each lane's original run.
        for (var index = lane; index < n; index += 256u) {
            let at = vec2<i32>(i32(index % width), i32(index / width));
            let key = lf_presence_key(lf_plane(0u, at).w);
            if (key & mask) == prefix {
                atomicAdd(&lf_bins[(key >> shift) & 255u], 1u);
            }
        }
        workgroupBarrier();
        if lane == 0u {
            var digit = 255u;
            loop {
                let count = atomicLoad(&lf_bins[digit]);
                if rank <= count || digit == 0u { break; }
                rank -= count;
                digit--;
            }
            // Both integers are exactly representable. The reduction holds
            // at most 262,144 blocks and a digit is one byte.
            lf_shared[0] = f32(digit);
            lf_shared[1] = f32(rank);
        }
        workgroupBarrier();
        prefix |= u32(lf_shared[0]) << shift;
        rank = u32(lf_shared[1]);
        mask |= 255u << shift;
        workgroupBarrier();
    }
    return vec2<u32>(prefix, rank);
}

// The atmospheric light from plane 0, the whole stage's 16x block means with each block's channel
// minimum beside its colour: the mean colour of the brightest `max(min_count, ceil(n / divisor))`
// blocks by that minimum, ties taken in row-major order, each channel floored. Every lane takes a
// contiguous run of blocks; the threshold is the wanted-th largest key under the CPU's total
// order. Stores `(A, 1)` at texel (0, 0). Words: 0 the divisor (the reciprocal of the
// selected fraction), 1 the minimum count, 2 the floor.
fn lf_presence_atmosphere(at: vec2<i32>, words: u32, block: u32) {
    let lane = u32(at.x);
    let size = lf_plane_size(0u);
    let width = u32(size.x);
    let n = width * u32(size.y);
    let divisor = lf_word(words);
    let wanted = clamp(max(lf_word(words + 1u), (n + divisor - 1u) / divisor), 1u, n);
    let chunk = (n + 255u) / 256u;
    let threshold = lf_presence_rank(lane, n, width, wanted);
    let low = threshold.x;
    let needed = f32(threshold.y);
    // The ties at the threshold, taken from the lowest index: this lane's count of them, then how
    // many the lanes before it hold.
    var ties = 0.0;
    let end = min((lane + 1u) * chunk, n);
    for (var index = lane * chunk; index < end; index++) {
        let at = vec2<i32>(i32(index % width), i32(index / width));
        if lf_presence_key(lf_plane(0u, at).w) == low {
            ties += 1.0;
        }
    }
    lf_shared[lane] = ties;
    workgroupBarrier();
    var before = 0.0;
    for (var other = 0u; other < lane; other++) {
        before += lf_shared[other];
    }
    workgroupBarrier();
    var take = clamp(needed - before, 0.0, ties);
    var sum = vec3<f32>(0.0);
    for (var index = lane * chunk; index < end; index++) {
        let at = vec2<i32>(i32(index % width), i32(index / width));
        let texel = lf_plane(0u, at);
        let key = lf_presence_key(texel.w);
        if key > low {
            sum += texel.xyz;
        } else if key == low && take > 0.0 {
            sum += texel.xyz;
            take -= 1.0;
        }
    }
    let red = lf_presence_total(lane, sum.x);
    let green = lf_presence_total(lane, sum.y);
    let blue = lf_presence_total(lane, sum.z);
    let light = max(vec3<f32>(red, green, blue) / f32(wanted), vec3<f32>(lf_f32(words + 2u)));
    if lane == 0u {
        lf_store(vec2<i32>(0), vec4<f32>(light, 1.0));
    }
}

// ---- The applies -------------------------------------------------------------------------------

// A guided filter's value at boundary texel `at` under the guide `guide` there, from its smoothed
// coefficients `(mean a, mean b)` held in plane `slot` on a grid reduced by `s`: `q = a guide + b`,
// the pair upsampled bilinearly from the stage pixel's centre on the reduced grid,
// `(x + 0.5) / s - 0.5`, between the reduced texels around it, edge-clamped. The coefficients are
// upsampled, not the filter's value, so an edge finer than the grid is the guide's own.
fn lf_presence_upsample_guided(slot: u32, at: vec2<i32>, s: f32, guide: f32) -> f32 {
    let origin = lf_origin();
    let u = (vec2<f32>(origin + at) + 0.5) / s - 0.5;
    let low = floor(u);
    let f = u - low;
    let base = vec2<i32>(low) - origin / vec2<i32>(i32(s));
    let top = lf_plane(slot, base).xy * (1.0 - f.x)
        + lf_plane(slot, base + vec2<i32>(1, 0)).xy * f.x;
    let bottom = lf_plane(slot, base + vec2<i32>(0, 1)).xy * (1.0 - f.x)
        + lf_plane(slot, base + vec2<i32>(1, 1)).xy * f.x;
    let coefficients = top * (1.0 - f.y) + bottom * f.y;
    return coefficients.x * guide + coefficients.y;
}

// Dehaze: the transmission's refinement, its coefficients on the reduced grid in plane `planes`,
// upsampled and applied under the pixel's own encoded luminance and held in the raw map's own
// range, inverts the veil for a positive amount and deepens it for a negative one, on encoded
// values, with the airlight the atmospheric light in plane `planes + 1` encoded and drawn toward its
// grey, and leaves its input alone for an amount of 0, before it reads either plane. Words: 0 the
// mode (add, remove or none), 1 and 2 the transmission's least and most, 3 the reduction, 4 how far
// the airlight is drawn.
fn lf_presence_dehaze(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    let mode = lf_word(words);
    if mode == lf_presence_dehaze_none {
        return rgb;
    }
    let refined =
        lf_presence_upsample_guided(planes, at, lf_f32(words + 3u), lf_presence_encoded(rgb));
    let t = clamp(refined, lf_f32(words + 1u), lf_f32(words + 2u));
    let encoded = lf_presence_encode_rgb(lf_plane(planes + 1u, vec2<i32>(0)).xyz);
    let grey = (encoded.x + encoded.y + encoded.z) / 3.0;
    let light = encoded + lf_f32(words + 4u) * (vec3<f32>(grey) - encoded);
    var gain = t;
    if mode == lf_presence_dehaze_remove {
        gain = 1.0 / t;
    }
    return lf_presence_decode_rgb((lf_presence_encode_rgb(rgb) - light) * gain + light);
}

// Texture: the residual of the encoded luminance against its self-guided smoother, held in plane
// `planes`, scaled, soft-clipped and reapplied. Words: 0 the gain, 1 the limit. A
// gain of 0, an amount-0 unit's, returns the input before the residual is read, as the soft clip of a
// finite one at that gain would: a tick need not run the passes that write it, so the plane may
// hold anything.
fn lf_presence_texture(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    let gain = lf_f32(words);
    if gain == 0.0 {
        return rgb;
    }
    let encoded = lf_presence_encoded(rgb);
    let residual = lf_plane(planes, at).x;
    let delta = lf_presence_soft_clip(gain * residual, encoded, lf_f32(words + 1u));
    if delta == 0.0 {
        return rgb;
    }
    return lf_presence_reconstruct(rgb, lf_presence_luma(rgb), lf_presence_decode(encoded + delta));
}

// Clarity: the residual against the base, whose smoother's coefficients are on the reduced grid in
// plane `planes`, scaled, soft-clipped and reapplied. Words: 0 the gain, 1 the limit, 2 the reduction.
// A gain of 0 returns the input before the base is read, as Texture's does.
fn lf_presence_clarity(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    let gain = lf_f32(words);
    if gain == 0.0 {
        return rgb;
    }
    let encoded = lf_presence_encoded(rgb);
    let residual =
        encoded - lf_presence_upsample_guided(planes, at, lf_f32(words + 2u), encoded);
    let delta = lf_presence_soft_clip(gain * residual, encoded, lf_f32(words + 1u));
    if delta == 0.0 {
        return rgb;
    }
    return lf_presence_reconstruct(rgb, lf_presence_luma(rgb), lf_presence_decode(encoded + delta));
}
