// The Detail module's noise reduction and capture sharpening on the GPU, beside the CPU units in
// `denoise.rs` and `sharpen.rs` and the passes they share in `filters.rs`, under the spatial
// convention (`render/gpu/spatial.rs`). The passes `gpu.rs` describes fill planes with the kernels
// below; each unit's apply then reads them at the pixel it draws. The operations are the CPU
// units', in `f32` and in the CPU's order:
//
// - the unit's input in Oklab (`lf_detail_lab`);
// - separable smoothing in difference form, the horizontal pass then the vertical, every tap's
//   offset and weight a word: the B3 a-trous levels at full resolution and the sampled Gaussians at
//   a proxy's scale for noise reduction, the blur and the guide for sharpening
//   (`lf_detail_smooth_x`, `lf_detail_smooth_y`);
// - one wavelet level's band, its 3 x 3 energy and the soft shrinkage that energy gates, added to
//   the change the levels before it accumulated (`lf_detail_shrink`), its thresholds scaled by the
//   first level's smoothed lightness;
// - the sharpening residual's coring, the guide's gradient-energy gate and the tanh limiter
//   (`lf_detail_sharpen_l`);
// - defringe's range of lightness within reach, across then down (`lf_detail_extent_x`,
//   `lf_detail_extent_y`), and the fringe hues' fade it gates (`lf_detail_defringe`);
// - the red and blue planes read where the lens put them (`lf_detail_lateral_shift`,
//   `lf_detail_lateral`);
// - lens vignetting's gain (`lf_detail_falloff`);
// - the reconstruction from Oklab, the change added and a near-neutral chroma snapped to grey
//   (`lf_detail_denoise`, `lf_detail_sharpen`).
//
// Every coefficient is a word the description writes from the CPU unit's own `f32`; the constants
// below are the shared colour equations and the unit's own snap, restated, and held to the CPU's
// bits by the core's tests.

// Linear sRGB to LMS.
const lf_detail_m1_0 = vec3<f32>(0.4122214708, 0.5363325363, 0.0514459929);
const lf_detail_m1_1 = vec3<f32>(0.2119034982, 0.6806995451, 0.1073969566);
const lf_detail_m1_2 = vec3<f32>(0.0883024619, 0.2817188376, 0.6299787005);
// LMS' to Oklab.
const lf_detail_m2_0 = vec3<f32>(0.2104542553, 0.7936177850, -0.0040720468);
const lf_detail_m2_1 = vec3<f32>(1.9779984951, -2.4285922050, 0.4505937099);
const lf_detail_m2_2 = vec3<f32>(0.0259040371, 0.7827717662, -0.8086757660);
// Oklab to LMS'.
const lf_detail_m2_inv_0 = vec3<f32>(1.0, 0.3963377774, 0.2158037573);
const lf_detail_m2_inv_1 = vec3<f32>(1.0, -0.1055613458, -0.0638541728);
const lf_detail_m2_inv_2 = vec3<f32>(1.0, -0.0894841775, -1.2914855480);
// LMS to linear sRGB.
const lf_detail_m1_inv_0 = vec3<f32>(4.0767416621, -3.3077115913, 0.2309699292);
const lf_detail_m1_inv_1 = vec3<f32>(-1.2684380046, 2.6097574011, -0.3413193965);
const lf_detail_m1_inv_2 = vec3<f32>(-0.0041960863, -0.7034186147, 1.7076147010);

// A reconstructed chroma within this of zero on both axes is drawn as an exact grey.
const lf_detail_neutral_chroma_snap: f32 = 1e-6;
// tanh is 1 to every bit an f32 holds past 9.01; the argument is held inside +-16 so no
// implementation is asked for an exponent it cannot represent.
const lf_detail_tanh_bound: f32 = 16.0;
// How noise thresholds follow the lightness under them (`denoise.rs`'s `tone`).
const lf_detail_tone_pivot: f32 = 0.5;
const lf_detail_tone_power: f32 = 0.5;
const lf_detail_tone_least: f32 = 0.7;
const lf_detail_tone_most: f32 = 3.0;
// The most sharpening moves a pixel's lightness.
const lf_detail_sharpen_limit: f32 = 0.11;

// The smoothing passes' forms: every channel through one kernel (a level of noise reduction), two
// kernels over one channel each (sharpening's blur into x and guide into y), or one kernel that is
// both the blur's and the guide's, smoothed once into both.
const lf_detail_form_every: u32 = 0u;
const lf_detail_form_pair: u32 = 1u;
const lf_detail_form_same: u32 = 2u;

// ---- The shared colour equations ---------------------------------------------------------------

// The matrix-vector product, each row summed left to right.
fn lf_detail_rows(r0: vec3<f32>, r1: vec3<f32>, r2: vec3<f32>, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        r0.x * v.x + r0.y * v.y + r0.z * v.z,
        r1.x * v.x + r1.y * v.y + r1.z * v.z,
        r2.x * v.x + r2.y * v.y + r2.z * v.z,
    );
}

// The signed cube root, finite for every finite x. WGSL has no cbrt: the power function's
// estimate is refined by one Newton step, written so that no intermediate overflows.
fn lf_detail_cbrt(x: f32) -> f32 {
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

fn lf_detail_to_oklab(rgb: vec3<f32>) -> vec3<f32> {
    let lms = lf_detail_rows(lf_detail_m1_0, lf_detail_m1_1, lf_detail_m1_2, rgb);
    let root = vec3<f32>(lf_detail_cbrt(lms.x), lf_detail_cbrt(lms.y), lf_detail_cbrt(lms.z));
    return lf_detail_rows(lf_detail_m2_0, lf_detail_m2_1, lf_detail_m2_2, root);
}

// An achromatic colour (a = b = 0) reconstructs to L^3 in all three channels, as the CPU's does.
fn lf_detail_from_oklab(lab: vec3<f32>) -> vec3<f32> {
    if lab.y == 0.0 && lab.z == 0.0 {
        return vec3<f32>(lab.x * lab.x * lab.x);
    }
    let root = lf_detail_rows(lf_detail_m2_inv_0, lf_detail_m2_inv_1, lf_detail_m2_inv_2, lab);
    return lf_detail_rows(
        lf_detail_m1_inv_0,
        lf_detail_m1_inv_1,
        lf_detail_m1_inv_2,
        root * root * root,
    );
}

// The unit's output from its input `rgb`, the input's Oklab `lab` and the change in Oklab `delta`:
// the input itself where nothing changed, an exact grey where the changed chroma is within the snap
// of neutral, and the changed colour otherwise.
fn lf_detail_reconstruct(rgb: vec3<f32>, lab: vec3<f32>, delta: vec3<f32>) -> vec3<f32> {
    if all(delta == vec3<f32>(0.0)) {
        return rgb;
    }
    let changed = lab + delta;
    if abs(changed.y) <= lf_detail_neutral_chroma_snap
        && abs(changed.z) <= lf_detail_neutral_chroma_snap {
        return vec3<f32>(changed.x * changed.x * changed.x);
    }
    return lf_detail_from_oklab(changed);
}

// ---- The unit's input in Oklab -----------------------------------------------------------------

// Lightness is held less this in every plane the units smooth, so a half-float plane holds it
// about zero, where a half's step is finer: two to four times finer than at the lightness itself
// over most of its range. Every kernel that reads a plane takes differences of it — the
// smoothing's taps against the centre, a level's band, the residual, the gradient
// and the change — and a smoothing's weights sum to one, so no value they compute depends on it.
const lf_detail_lightness_offset: f32 = 0.5;

// The Oklab of the unit's input at `at`: L less the offset, a and b, then zero.
fn lf_detail_lab(at: vec2<i32>, words: u32, block: u32) {
    let lab = lf_detail_to_oklab(lf_source(at));
    lf_store(at, vec4<f32>(lab.x - lf_detail_lightness_offset, lab.y, lab.z, 0.0));
}

// ---- Separable smoothing -----------------------------------------------------------------------

fn lf_detail_tap(slot: u32, at: vec2<i32>, axis: vec2<i32>, centre: vec4<f32>) -> vec4<f32> {
    let offset = bitcast<i32>(lf_word(slot));
    return lf_f32(slot + 1u) * (lf_plane(0u, at + axis * offset) - centre);
}

// One kernel at `slot` over plane 0 at `at` along `axis`, every channel: the centre plus each tap's
// weight times its difference from the centre, taps in stored order, so a constant plane is
// returned exactly. A slot is its tap count, then each tap's offset and weight.
fn lf_detail_kernel(slot: u32, at: vec2<i32>, axis: vec2<i32>) -> vec4<f32> {
    let centre = lf_plane(0u, at);
    var result = centre;
    let count = lf_word(slot);
    // All full-scale wavelet levels and some sampled Gaussians have four taps.
    // Spell these out so the device can issue independent loads together. Use
    // the supplied offsets and weights for both, in the general loop's order.
    if count == 4u {
        result += lf_detail_tap(slot + 1u, at, axis, centre);
        result += lf_detail_tap(slot + 3u, at, axis, centre);
        result += lf_detail_tap(slot + 5u, at, axis, centre);
        result += lf_detail_tap(slot + 7u, at, axis, centre);
        return result;
    }
    for (var tap = 0u; tap < count; tap++) {
        result += lf_detail_tap(slot + 1u + 2u * tap, at, axis, centre);
    }
    return result;
}

// The slot after the one at `slot`.
fn lf_detail_next_slot(slot: u32) -> u32 {
    return slot + 1u + 2u * lf_word(slot);
}

// One pass of a separable smoothing along `axis`. Words: 0 the form, then the kernel slots it
// reads. Every channel through the first kernel; for the pair form, the first kernel over channel x
// into x and the second over channel `second` into y; or, where those two are one kernel, that
// kernel over channel x into both, which the other axis' pair form then reads as its two channels.
fn lf_detail_smooth(at: vec2<i32>, words: u32, axis: vec2<i32>, second: u32) {
    let first = words + 1u;
    if lf_word(words) == lf_detail_form_every {
        lf_store(at, lf_detail_kernel(first, at, axis));
        return;
    }
    let blurred = lf_detail_kernel(first, at, axis).x;
    if lf_word(words) == lf_detail_form_same {
        lf_store(at, vec4<f32>(blurred, blurred, 0.0, 0.0));
        return;
    }
    let guide = lf_detail_kernel(lf_detail_next_slot(first), at, axis)[second];
    lf_store(at, vec4<f32>(blurred, guide, 0.0, 0.0));
}

// The horizontal pass of plane 0, edge-clamped. Both of the pair form's kernels read channel x.
fn lf_detail_smooth_x(at: vec2<i32>, words: u32, block: u32) {
    lf_detail_smooth(at, words, vec2<i32>(1, 0), 0u);
}

// The vertical pass of plane 0, the horizontal pass's output, edge-clamped. The pair form's second
// kernel reads channel y, where the horizontal pass put its own.
fn lf_detail_smooth_y(at: vec2<i32>, words: u32, block: u32) {
    lf_detail_smooth(at, words, vec2<i32>(0, 1), 1u);
}

// ---- Noise reduction: one wavelet level --------------------------------------------------------

// One channel kind's change of band value `d`: the share of it taken off, which the band's mean
// energy over 3 x 3 decides, nearly all under the threshold squared and little far over it.
fn lf_detail_shrinkage(d: vec2<f32>, energy: f32, threshold: f32, detail: f32) -> vec2<f32> {
    let bound = (3.0 * threshold) * (3.0 * threshold);
    if energy + bound <= 0.0 {
        return vec2<f32>(0.0);
    }
    let protection = energy / (energy + bound);
    let effective = threshold * (1.0 - detail * protection);
    let squared = effective * effective;
    if energy + squared <= 0.0 {
        return vec2<f32>(0.0);
    }
    return -d * (squared / (energy + squared));
}

// How much every threshold is scaled by where the first level's smoothed lightness is `l`.
fn lf_detail_tone(l: f32) -> f32 {
    if l <= 0.0 {
        return lf_detail_tone_most;
    }
    return clamp(
        pow(lf_detail_tone_pivot / l, lf_detail_tone_power),
        lf_detail_tone_least,
        lf_detail_tone_most,
    );
}

fn lf_detail_difference(at: vec2<i32>) -> vec3<f32> {
    return lf_plane(0u, at).xyz - lf_plane(1u, at).xyz;
}

fn lf_detail_energy(d: vec3<f32>) -> vec2<f32> {
    return vec2<f32>(d.x * d.x, d.y * d.y + d.z * d.z);
}

// One level of the a-trous decomposition: the band `coarse - next` (planes 0 and 1), its energy
// over the 3 x 3 neighbourhood (of L, and of a and b together), and the soft shrinkage of each
// channel kind with a threshold, added to the change the levels before accumulated in plane 2,
// which the first level, with none before it, does not read. The thresholds are scaled by the tone
// of the first level's smoothing, which the change carries in w to the later levels. Words: 0
// whether a level came before (1) or not (0), 1 the luminance threshold, 2 the chroma threshold,
// 3 the luminance detail, 4 the colour detail.
fn lf_detail_shrink(at: vec2<i32>, words: u32, block: u32) {
    // Fetch the centre just once. Keep the sum in scan order, with the
    // differences independent so the nine pairs of reads can overlap.
    let d = lf_detail_difference(at);
    var energy = vec2<f32>(0.0);
    energy += lf_detail_energy(lf_detail_difference(at + vec2<i32>(-1, -1)));
    energy += lf_detail_energy(lf_detail_difference(at + vec2<i32>( 0, -1)));
    energy += lf_detail_energy(lf_detail_difference(at + vec2<i32>( 1, -1)));
    energy += lf_detail_energy(lf_detail_difference(at + vec2<i32>(-1,  0)));
    energy += lf_detail_energy(d);
    energy += lf_detail_energy(lf_detail_difference(at + vec2<i32>( 1,  0)));
    energy += lf_detail_energy(lf_detail_difference(at + vec2<i32>(-1,  1)));
    energy += lf_detail_energy(lf_detail_difference(at + vec2<i32>( 0,  1)));
    energy += lf_detail_energy(lf_detail_difference(at + vec2<i32>( 1,  1)));
    let luminance = energy.x / 9.0;
    let chroma = energy.y / 9.0;
    var delta = vec3<f32>(0.0);
    var tone = 0.0;
    if lf_word(words) == 1u {
        let before = lf_plane(2u, at);
        delta = before.xyz;
        tone = before.w;
    } else {
        tone = lf_detail_tone(lf_plane(1u, at).x + lf_detail_lightness_offset);
    }
    let luminance_threshold = lf_f32(words + 1u) * tone;
    if luminance_threshold != 0.0 {
        delta.x += lf_detail_shrinkage(
            vec2<f32>(d.x, 0.0),
            luminance,
            luminance_threshold,
            lf_f32(words + 3u),
        ).x;
    }
    let chroma_threshold = lf_f32(words + 2u) * tone;
    if chroma_threshold != 0.0 {
        let change = lf_detail_shrinkage(
            d.yz,
            chroma,
            chroma_threshold,
            lf_f32(words + 4u),
        );
        delta.y += change.x;
        delta.z += change.y;
    }
    lf_store(at, vec4<f32>(delta, tone));
}

// ---- Noise reduction for a drag: every level's band held ----------------------------------------
//
// Twelve channels in three planes: level 0's band (L, a, b) and its smoothed lightness; level 1's
// band and level 2's L; level 2's a and b and level 3's. Level 3's L has no threshold.

// One of those planes, from three consecutive smoothings (planes 0 to 2). Words: 0 which.
fn lf_detail_pack(at: vec2<i32>, words: u32, block: u32) {
    let middle = lf_plane(1u, at).xyz;
    let d = lf_plane(0u, at).xyz - middle;
    let e = middle - lf_plane(2u, at).xyz;
    let which = lf_word(words);
    var packed = vec4<f32>(d, middle.x);
    if which == 1u {
        packed = vec4<f32>(d, e.x);
    } else if which == 2u {
        packed = vec4<f32>(d.yz, e.yz);
    }
    lf_store(at, packed);
}

// The bands' lightness, a and b, a level a component, from the three planes' texels.
fn lf_detail_held_l(x: vec4<f32>, y: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(x.x, y.x, y.w, 0.0);
}
fn lf_detail_held_a(x: vec4<f32>, y: vec4<f32>, z: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(x.y, y.y, z.x, z.z);
}
fn lf_detail_held_b(x: vec4<f32>, y: vec4<f32>, z: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(x.z, y.z, z.y, z.w);
}

// Every level's shrinkage of its held band (planes 0 to 2), as `lf_detail_shrink` shrinks one,
// summed from the first level to the last. Words: 0 to 3 the levels' luminance thresholds, 4 to 7
// their chroma thresholds, 8 the luminance detail, 9 the colour detail.
fn lf_detail_shrink_held(at: vec2<i32>, words: u32, block: u32) {
    var luminance = vec4<f32>(0.0);
    var chroma = vec4<f32>(0.0);
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let near = at + vec2<i32>(dx, dy);
            let x = lf_plane(0u, near);
            let y = lf_plane(1u, near);
            let z = lf_plane(2u, near);
            let l = lf_detail_held_l(x, y);
            let a = lf_detail_held_a(x, y, z);
            let b = lf_detail_held_b(x, y, z);
            luminance += l * l;
            chroma += a * a + b * b;
        }
    }
    luminance /= 9.0;
    chroma /= 9.0;
    let x = lf_plane(0u, at);
    let y = lf_plane(1u, at);
    let z = lf_plane(2u, at);
    lf_store(at, vec4<f32>(lf_detail_shrunk(
        lf_detail_held_l(x, y),
        lf_detail_held_a(x, y, z),
        lf_detail_held_b(x, y, z),
        luminance,
        chroma,
        lf_detail_tone(x.w + lf_detail_lightness_offset),
        words,
    ), 0.0));
}

// The change every level's shrinkage makes, from its band, its band's mean energies and the
// tone that scales every threshold.
fn lf_detail_shrunk(
    l: vec4<f32>,
    a: vec4<f32>,
    b: vec4<f32>,
    luminance: vec4<f32>,
    chroma: vec4<f32>,
    tone: f32,
    words: u32,
) -> vec3<f32> {
    var delta = vec3<f32>(0.0);
    for (var level = 0u; level < 4u; level++) {
        let luminance_threshold = lf_f32(words + level) * tone;
        if luminance_threshold != 0.0 {
            delta.x += lf_detail_shrinkage(
                vec2<f32>(l[level], 0.0),
                luminance[level],
                luminance_threshold,
                lf_f32(words + 8u),
            ).x;
        }
        let chroma_threshold = lf_f32(words + 4u + level) * tone;
        if chroma_threshold != 0.0 {
            let change = lf_detail_shrinkage(
                vec2<f32>(a[level], b[level]),
                chroma[level],
                chroma_threshold,
                lf_f32(words + 9u),
            );
            delta.y += change.x;
            delta.z += change.y;
        }
    }
    return delta;
}

// ---- Capture sharpening ------------------------------------------------------------------------

// The sharpened lightness's change at `at`: plane 0 the unit's Oklab (L in x), plane 1 the blurred
// L and the guide (x and y). The residual against the blur is cored, gated by the guide's
// central-difference gradient energy, scaled and held within the limit by tanh.
// Words: 0 the gain, 1 the coring threshold squared, 2 the masking scale squared (0 admits every
// edge).
fn lf_detail_sharpen_l(at: vec2<i32>, words: u32, block: u32) {
    let gain = lf_f32(words);
    let theta_squared = lf_f32(words + 1u);
    let mask_squared = lf_f32(words + 2u);
    let l = lf_plane(0u, at).x;
    let residual = l - lf_plane(1u, at).x;
    let squared = residual * residual;
    var cored = 0.0;
    if residual != 0.0 {
        // Where the squared residual is flushed to zero with no coring threshold, the quotient is
        // its limit, the residual itself, where the CPU holds the subnormal square.
        let denominator = squared + theta_squared;
        cored = select(residual * squared / denominator, residual, denominator == 0.0);
    }
    let dx = 0.5 * (lf_plane(1u, at + vec2<i32>(1, 0)).y - lf_plane(1u, at - vec2<i32>(1, 0)).y);
    let dy = 0.5 * (lf_plane(1u, at + vec2<i32>(0, 1)).y - lf_plane(1u, at - vec2<i32>(0, 1)).y);
    let energy = dx * dx + dy * dy;
    var mask = 1.0;
    if mask_squared != 0.0 {
        mask = energy / (energy + mask_squared);
    }
    let raw = gain * cored * mask / lf_detail_sharpen_limit;
    let held = clamp(raw, -lf_detail_tanh_bound, lf_detail_tanh_bound);
    lf_store(at, vec4<f32>(lf_detail_sharpen_limit * tanh(held), 0.0, 0.0, 0.0));
}

// ---- Defringe -----------------------------------------------------------------------------------

// The least and greatest lightness (x and y) of plane 0 within the reach across, edge-clamped.
// Words: 0 the reach across, 1 the reach down.
fn lf_detail_extent_x(at: vec2<i32>, words: u32, block: u32) {
    let reach = i32(lf_word(words));
    var extent = vec2<f32>(lf_plane(0u, at).x);
    for (var offset = -reach; offset <= reach; offset++) {
        let l = lf_plane(0u, at + vec2<i32>(offset, 0)).x;
        extent = vec2<f32>(min(extent.x, l), max(extent.y, l));
    }
    lf_store(at, vec4<f32>(extent, 0.0, 0.0));
}

// The range of lightness within reach both ways, from plane 0, the pass across.
fn lf_detail_extent_y(at: vec2<i32>, words: u32, block: u32) {
    let reach = i32(lf_word(words + 1u));
    var extent = lf_plane(0u, at).xy;
    for (var offset = -reach; offset <= reach; offset++) {
        let row = lf_plane(0u, at + vec2<i32>(0, offset)).xy;
        extent = vec2<f32>(min(extent.x, row.x), max(extent.y, row.y));
    }
    lf_store(at, vec4<f32>(extent.y - extent.x, 0.0, 0.0, 0.0));
}

fn lf_detail_fringe_smooth(x: f32) -> f32 {
    let t = clamp(x, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// ---- Lateral fringes ---------------------------------------------------------------------------

// The Catmull-Rom weights of the four samples around a point `t` past the second.
fn lf_detail_cubic(t: f32) -> vec4<f32> {
    return vec4<f32>(
        t * (t * (1.0 - 0.5 * t) - 0.5),
        1.0 + t * t * (1.5 * t - 2.5),
        t * (0.5 + t * (2.0 - 1.5 * t)),
        t * t * (0.5 * t - 0.5),
    );
}

// The unit's input `offset` pixels from `at`, by a cubic over sixteen pixels held inside the
// boundary.
fn lf_detail_shifted(at: vec2<i32>, offset: vec2<f32>) -> vec3<f32> {
    let whole = floor(offset);
    let wx = lf_detail_cubic(offset.x - whole.x);
    let wy = lf_detail_cubic(offset.y - whole.y);
    let first = at + vec2<i32>(whole) - vec2<i32>(1);
    let last = lf_size() - vec2<i32>(1);
    var sum = vec3<f32>(0.0);
    for (var j = 0; j < 4; j++) {
        var row = vec3<f32>(0.0);
        for (var i = 0; i < 4; i++) {
            row += wx[i] * lf_source(clamp(first + vec2<i32>(i, j), vec2<i32>(0), last));
        }
        sum += wy[j] * row;
    }
    return sum;
}

// How much red and blue change when they are read where the lens put them. Words: 0 and 1 the
// optical centre in stage pixels, 2 one over the squared half-diagonal, then red's and blue's
// displacement over the radius, each a constant and a term in the squared radius.
fn lf_detail_lateral_shift(at: vec2<i32>, words: u32, block: u32) {
    let centre = vec2<f32>(lf_f32(words), lf_f32(words + 1u));
    let outward = vec2<f32>(at + lf_origin()) + vec2<f32>(0.5) - centre;
    let squared = (outward.x * outward.x + outward.y * outward.y) * lf_f32(words + 2u);
    let red = lf_f32(words + 3u) + lf_f32(words + 4u) * squared;
    let blue = lf_f32(words + 5u) + lf_f32(words + 6u) * squared;
    let here = lf_source(at);
    var change = vec2<f32>(0.0);
    if red != 0.0 {
        change.x = lf_detail_shifted(at, outward * red).x - here.x;
    }
    if blue != 0.0 {
        change.y = lf_detail_shifted(at, outward * blue).z - here.z;
    }
    lf_store(at, vec4<f32>(change, 0.0, 0.0));
}

// ---- The applies -------------------------------------------------------------------------------

// Noise reduction: the change every level accumulated, in plane `planes`, added to the input's
// Oklab. Words: 0 whether any level has a threshold; with none the input returns before the change
// is read, as a change of zero would leave it: a tick need not run the passes that write it, so the
// plane may hold anything.
fn lf_detail_denoise(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    if lf_word(words) == 0u {
        return rgb;
    }
    let delta = lf_plane(planes, at).xyz;
    if all(delta == vec3<f32>(0.0)) {
        return rgb;
    }
    return lf_detail_reconstruct(rgb, lf_detail_to_oklab(rgb), delta);
}

// Capture sharpening: the change of lightness alone, in plane `planes`, added to the input's L.
// Words: 0 the gain, and a gain of 0 returns the input before the change is read, as noise
// reduction's does.
fn lf_detail_sharpen(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    if lf_f32(words) == 0.0 {
        return rgb;
    }
    let change = lf_plane(planes, at).x;
    if change == 0.0 {
        return rgb;
    }
    return lf_detail_reconstruct(rgb, lf_detail_to_oklab(rgb), vec3<f32>(change, 0.0, 0.0));
}

// Defringe: the input's chroma faded by its hue's share and by the range of lightness beside it, in
// plane `planes`. Words: five for purple, then five for green (0 the strength, 1 and 2 the direction
// of the hue range's middle, 3 and 4 the range's outer cosine and scale), 10 and 11 the edge's start
// and scale.
fn lf_detail_defringe(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    let lab = lf_detail_to_oklab(rgb);
    let chroma = sqrt(lab.y * lab.y + lab.z * lab.z);
    if chroma == 0.0 {
        return rgb;
    }
    var hues = 0.0;
    for (var i = 0u; i < 2u; i++) {
        let colour = words + 5u * i;
        let cosine = (lab.y * lf_f32(colour + 1u) + lab.z * lf_f32(colour + 2u)) / chroma;
        hues += lf_f32(colour)
            * lf_detail_fringe_smooth((cosine - lf_f32(colour + 3u)) * lf_f32(colour + 4u));
    }
    let range = lf_plane(planes, at).x;
    let share = min(hues, 1.0)
        * lf_detail_fringe_smooth((range - lf_f32(words + 10u)) * lf_f32(words + 11u));
    return lf_detail_reconstruct(rgb, lab, vec3<f32>(0.0, -share * lab.y, -share * lab.z));
}

// Lateral fringe removal: the change of red and blue in plane `planes`.
fn lf_detail_lateral(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    let change = lf_plane(planes, at).xy;
    return vec3<f32>(rgb.x + change.x, rgb.y, rgb.z + change.y);
}

// Lens vignetting: a gain that grows with the distance from the centre. Words: 0 and 1 the centre
// in stage pixels, 2 one over the squared half-diagonal, 3 the corner's gain as a natural
// logarithm, 4 the power of the squared distance.
fn lf_detail_falloff(rgb: vec3<f32>, at: vec2<i32>, words: u32, block: u32, planes: u32) -> vec3<f32> {
    let centre = vec2<f32>(lf_f32(words), lf_f32(words + 1u));
    let outward = vec2<f32>(at + lf_origin()) + vec2<f32>(0.5) - centre;
    let squared = (outward.x * outward.x + outward.y * outward.y) * lf_f32(words + 2u);
    if squared == 0.0 {
        return rgb;
    }
    return rgb * exp(lf_f32(words + 3u) * pow(squared, lf_f32(words + 4u)));
}
