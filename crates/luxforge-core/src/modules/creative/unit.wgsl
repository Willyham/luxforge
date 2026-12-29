// The creative profile on the GPU, beside its CPU unit in `unit.rs`, in the same f32 arithmetic
// and order: clamp, encode as sRGB, look up the table by tetrahedral interpolation, mix by the
// amount and decode.
//
// Words: 0 the points along each side; 1 the amount; 2 to 4 the encoded value of the first point,
// per channel; 5 to 7 the steps per encoded unit. Block: the table, red fastest, three values each.

fn lf_creative_profile_encode(linear: f32) -> f32 {
    if linear <= 0.0031308 {
        return 12.92 * linear;
    }
    return 1.055 * pow(linear, 1.0f / 2.4f) - 0.055;
}

fn lf_creative_profile_decode(encoded: f32) -> f32 {
    if encoded <= 0.04045 {
        return encoded / 12.92;
    }
    return pow((encoded + 0.055) / 1.055, 2.4);
}

fn lf_creative_profile_point(block: u32, index: u32) -> vec3<f32> {
    let at = block + 3u * index;
    return vec3<f32>(lf_block_f32(at), lf_block_f32(at + 1u), lf_block_f32(at + 2u));
}

fn lf_creative_profile(rgb: vec3<f32>, pos: vec2<f32>, words: u32, block: u32) -> vec3<f32> {
    let amount = lf_f32(words + 1u);
    if amount == 0.0 {
        return rgb;
    }
    let size = lf_word(words);
    let last = f32(size - 1u);
    let clamped = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let encoded = vec3<f32>(
        lf_creative_profile_encode(clamped.x),
        lf_creative_profile_encode(clamped.y),
        lf_creative_profile_encode(clamped.z),
    );
    let low = vec3<f32>(lf_f32(words + 2u), lf_f32(words + 3u), lf_f32(words + 4u));
    let scale = vec3<f32>(lf_f32(words + 5u), lf_f32(words + 6u), lf_f32(words + 7u));
    let at = clamp((encoded - low) * scale, vec3<f32>(0.0), vec3<f32>(last));
    let cell = min(floor(at), vec3<f32>(last - 1.0));
    let part = at - cell;
    var index = u32(cell.x) + size * (u32(cell.y) + size * u32(cell.z));

    // The three steps, largest fraction first.
    var a = vec2<f32>(part.x, 1.0);
    var b = vec2<f32>(part.y, f32(size));
    var c = vec2<f32>(part.z, f32(size * size));
    if a.x < b.x {
        let t = a;
        a = b;
        b = t;
    }
    if b.x < c.x {
        let t = b;
        b = c;
        c = t;
    }
    if a.x < b.x {
        let t = a;
        a = b;
        b = t;
    }
    let p0 = lf_creative_profile_point(block, index);
    index += u32(a.y);
    let p1 = lf_creative_profile_point(block, index);
    index += u32(b.y);
    let p2 = lf_creative_profile_point(block, index);
    index += u32(c.y);
    let p3 = lf_creative_profile_point(block, index);
    let table = p0 + a.x * (p1 - p0) + b.x * (p2 - p1) + c.x * (p3 - p2);

    let mixed = max(encoded + amount * (table - encoded), vec3<f32>(0.0));
    let kept = max(1.0 - amount, 0.0);
    return vec3<f32>(
        lf_creative_profile_decode(mixed.x),
        lf_creative_profile_decode(mixed.y),
        lf_creative_profile_decode(mixed.z),
    ) + kept * (rgb - clamped);
}
