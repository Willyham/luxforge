// One channel's 8-bit output code: exactly the installed quantizer's, whose thresholds the surface
// declares before this as `lf_output_thresholds` (`tail.rs`). The sRGB curve here only estimates
// which threshold decides.
fn lf_output_code(value: f32) -> u32 {
    // Clamped to [0, 1], with NaN taken to 0, as the CPU's quantizer clamps it.
    var x = select(0.0, value, value >= 0.0);
    x = min(x, 1.0);
    // A code's interval starts half a code below its encoded value, so the whole part of the
    // encoded value is the code or the one below it, however far within half a code the power
    // function is off, and the threshold between the two says which. One read of the table: a
    // backend that cannot index a constant array copies all of it at each.
    var encoded = 12.92 * x;
    if x > 0.0031308 {
        encoded = 1.055 * pow(x, 1.0f / 2.4f) - 0.055;
    }
    let below = u32(clamp(encoded * 255.0, 0.0, 254.0));
    return below + select(0u, 1u, lf_output_thresholds[below] <= x);
}
