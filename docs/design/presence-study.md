# Presence: the frozen Texture, Clarity and Dehaze algorithms

Status: frozen and implemented by the `luxforge.presence` module, which is checked against it. This document, the independent [`f64` reference](../../crates/luxforge-reference/src/presence.rs) and the checked-in [oracle fixtures](../../fixtures/presence/README.md) are the complete specification the `luxforge.presence` CPU reference operation is checked against; its module-owned WGSL is qualified within the declared GPU output tolerance. It answers the ["Presence: the spatial primitive"](presence-mixer-vignette.md#presence-the-spatial-primitive) section of the Presence, colour mixer and vignette design, inside the host contract frozen there: the operation receives linear-sRGB `f32` tiles, values outside `[0, 1]` and negative values are preserved between units, no unit clamps its own output, and the host clamps and quantizes once at the output boundary.

No formula below claims Lightroom or darktable numeric equivalence. The [Lightroom detail research](../research/lightroom/detail-and-local-contrast.md) and [darktable detail research](../research/darktable/detail-and-local-contrast.md) are context and candidate mechanisms only, as their own documents say.

The CPU reference's JPEG frame hand-offs use the shared RGB16 encoded-sRGB boundary when a spatial output feeds colour or another spatial operation, and when a colour segment feeds a spatial operation. Terminal and resample boundaries remain 8-bit. The [Detail precision contract](detail.md#the-16-bit-hand-off-on-the-byte-path) owns the exact tables and width selection; the equations and independent linear-light oracle here do not depend on it. The quantization ramp below ends directly at the terminal, so it keeps an 8-bit boundary. Native mixed-stack qualification and current GPU costs are recorded in [performance](../specs/performance.md); outstanding limits remain in the [Detail design](detail.md).

## Working domains

**Luminance** is the tone study's: Rec. 709 coefficients on **linear** sRGB, not gamut-clamped.

```text
L = 0.2126*R + 0.7152*G + 0.0722*B
```

**Texture and Clarity** operate on one scalar, luminance passed through the sRGB OETF [analytically continued to every finite real value](basic-tone.md#working-tone-domain):

```text
encode(l) = 12.92 * l                       if l <= 0.0031308
          = 1.055 * l^(1/2.4) - 0.055        otherwise
decode(e) = e / 12.92                       if e <= 0.04045
          = ((e + 0.055) / 1.055)^2.4        otherwise
```

Both units work in this encoded domain for the same reason the tone curve does: a fixed-width excursion there has comparable visual meaning across the range, so one gain constant is meaningful from shadows to highlights, and the existing 8-bit output encoding is reused rather than a new perceptual model introduced. The reference transcribes these two functions from the standard sRGB constants rather than importing the tone study's copy, so a later change to that file cannot silently move this study's numbers.

**RGB is reconstructed by the luminance ratio** with the tone study's additive near-black rule:

```text
rgb_out = rgb_in + (L_out - L_in)     if |L_in| < EPSILON_L   (EPSILON_L = 1e-6)
        = rgb_in * (L_out / L_in)     otherwise
```

Every cross ratio between channels is preserved exactly by construction, so hue and linear saturation are unchanged and an achromatic pixel stays achromatic bit for bit. Both are asserted directly (`texture_and_clarity_preserve_channel_ratios`, worst cross-ratio residual `< 1e-15`, and `texture_and_clarity_keep_achromatic_pixels_achromatic`, exact equality of the three channels).

**Dehaze operates on encoded RGB**, per channel through the same two functions, not on luminance, because a veil is chromatic. A veil is a sum in linear light, but the control is judged by eye: taken off in linear light, the same veil fraction leaves highlights almost alone and drives shadows to black. Encoded, it lowers the black point of what it reads as haze evenly, which is what Lightroom's exports of the same photographs measure as.

## What the host contract forces

Four host rules shape every choice below, and the algorithms are selected to fit them rather than the other way round.

1. **Finite support only.** Production processes 512 × 512 output tiles, reading each tile plus the operation's summed halo from the input frame with edge clamping, and the summed halo is bounded at 512 pixels. Every filter here is therefore a box mean, a box minimum or maximum, or a box-based guided filter. No Gaussian appears anywhere: a Gaussian's support is infinite, so its halo would be a truncation choice rather than a bound.
2. **Tile invariance is structural, not hoped for.** Every filter is evaluated by direct summation over its window in a fixed order (horizontal mean first, then vertical mean of that), never by a running sum, so a result does not depend on where evaluation started. Every reduced grid is anchored at the frame origin. `the_declared_halos_make_tiled_evaluation_bit_identical` evaluates six image/parameter combinations at tile sizes 16, 37 and 64 and requires **exact** equality with the whole-frame evaluation, and the reference's planes panic on any read outside the rectangle they hold, so an insufficient halo fails the test instead of quietly changing a number. A production implementation that uses running sums instead will differ within the frozen tolerance below, which is the "up to float summation order" allowance; one that reads a smaller neighbourhood will not.
3. **Large radii are computed on a reduced base.** Clarity and Dehaze reduce by an integer factor of 4 per axis before filtering. Reduction cuts the work by 16, not the neighbourhood: the halo is still roughly twice the full-resolution radius.
4. **One global estimate, bounded.** Dehaze's atmospheric light is computed from the host's 1/16-per-side reduction of the whole stage and is 3 `f64` (24 bytes), far inside the host's 4 KiB limit. Texture and Clarity declare no global estimate.

### Reduction and upsample, defined exactly

**Downsample** by integer factor `s`: the reduced frame is `ceil(width/s) x ceil(height/s)`, and reduced pixel `(i, j)` is the mean of the full pixels in `[i*s, min((i+1)*s, width)) x [j*s, min((j+1)*s, height))`. A partial block at the right or bottom edge is averaged over **its actual pixels**, never over clamped copies. The block grid is anchored at the frame origin, so a tile's reduced pixels are the frame's reduced pixels.

**Upsample** bilinearly, and only ever a guided filter's smoothed coefficients (below): a full pixel `x` samples reduced coordinate `u = (x + 0.5)/s - 0.5` and blends reduced indices `floor(u)` and `floor(u) + 1`, each clamped to the reduced frame. A full pixel therefore reaches at most one reduced index beyond its own block.

**Halo of a reduced-grid stage.** Let `reach` be how many reduced pixels beyond its own index a reduced result depends on (`2r` for one guided filter, `r` for one box or min filter, and the sum along a chain). Adding the upsample's one index and allowing the full pixel to sit at the far end of its own block:

```text
halo_full = (reach + 2) * s - 1
```

**Filters, on either grid.** The box mean over a `(2r+1)^2` window has halo `r`; the box minimum the same. The box-based guided filter (He, Sun and Tang) of input `I` under guide `G`:

```text
var = max(0, mean(G*G) - mean(G)^2)       cov = mean(G*I) - mean(G)*mean(I)
a   = cov / (var + eps)                   b   = mean(I) - a * mean(G)
q   = mean(a) * G + mean(b)
```

is two sequential box passes, so its halo is `2r`. `var` is floored at zero because `mean(G*G) - mean(G)^2` can be a tiny negative number in floating point on a constant window; the floor never changes a mathematically positive variance. Texture and Clarity use the self-guided case (`G = I`), where `cov = var`, so `a = var/(var+eps)` and `b = (1-a)*mean(I)` need no second set of box passes.

**A filter on the reduced grid is applied at full resolution** (He and Sun's fast guided filter): `guided_coefficients` and `guided_self_coefficients` are the `mean(a)` and `mean(b)` above, computed on the reduced grid; the two planes are upsampled and applied under the full-resolution guide:

```text
q(x) = upsample(mean(a), s)(x) * G_full(x) + upsample(mean(b), s)(x)
```

The coefficients vary over the filter's window, so upsampling them loses little, and an edge in `q` is `G_full`'s own. Upsampling `q` itself would blur every edge over the four pixels of a reduced one, which leaves a thin rim along it.

## Scales, radii and halos

Every radius is quoted in pixels at a reference long side of 6000 (24 MP) and scales with the stage's long side:

```text
scaled_radius(r_6000, S) = max(1, round(r_6000 * min(S, 10000) / 6000))
```

**The scale is capped at a long side of 10000.** The host accepts stages up to 16384 px per side; letting the radii keep growing there would push the summed halo to 732 px, past the host's 512 bound, and the whole operation would be refused with `resource-limit` on a wide panorama. Capping keeps Presence available at every stage size the host accepts, at the stated cost that above 60 MP the effect is slightly finer relative to the frame than at 24 MP. This is a deliberate trade recorded here, not an oversight.

| Quantity | At long side 6000 | Rule |
| --- | --- | --- |
| Texture radius | 11 px | `scaled_radius(11, S)` |
| Clarity base radius | 96 px (1.6% of the long side) | `scaled_radius(96, S)`, then `r_red = max(1, round(that / 4))` on the reduced grid |
| Dehaze dark-channel radius | 12 px (0.2%) | `scaled_radius(12, S)`, then `max(1, round(that / 4))` reduced |
| Dehaze guided radius | 24 px (0.4%) | `scaled_radius(24, S)`, then `max(1, round(that / 4))` reduced |

**Clarity's base is 1.6% of the long side.** 2% would make the summed halo pass the bound at 60 MP. 1.6% leaves margin (490 px of 512), and the difference between a 96 px and a 120 px base at 24 MP is not a visible distinction in a broad local-contrast base.

**Halos**, as explicit functions of the long side `S`:

```text
halo_texture(S) = 2 * r_texture(S)
halo_clarity(S) = (2 * r_red(S) + 2) * 4 - 1
halo_dehaze(S)  = (2 * r_dark(S) + 2 * r_guide(S) + 2) * 4 - 1    (reduced radii)
halo_presence   = halo_dehaze + halo_texture + halo_clarity       (the units are sequential)
```

| Long side | Texture | Clarity | Dehaze | Summed | Host bound |
| --- | --- | --- | --- | --- | --- |
| 480 | 2 | 23 | 23 | **48** | 512 |
| 6000 (24 MP) | 22 | 199 | 79 | **300** | 512 |
| 10000 (60 MP) | 36 | 327 | 127 | **490** | 512 |
| 16384 (the widest stage the host accepts) | 36 | 327 | 127 | **490** | 512 |

`halo_formulas_match_the_study_note_and_fit_the_host_bound` asserts every row and the bound.

**Point-sample cost.** A point sample that evaluates the compiled prefix over the point's neighbourhood reads `(2 * halo_presence + 1)^2` input pixels, so 361 thousand at 24 MP and 962 thousand at 60 MP, plus one 1/16-scale reduction of the stage for the global estimate. The editor does not sample that way: a read through a Presence layer is answered by the tile service, one GPU tile around the pixel on the desktop, or on the reference renderer the spatial layer's whole frame materialized once per call ([design](presence-mixer-vignette.md#presence-the-spatial-primitive)).

## The compressive gain

Texture and Clarity both turn a raw encoded excursion into the excursion actually applied:

```text
headroom = 1 - e          if raw > 0            headroom = e          if raw < 0
lim      = min(limit, max(0, headroom))
delta    = lim * tanh(raw / lim)                (exactly 0 when lim = 0 or raw = 0)
```

Four properties this buys, each of them used below:

- **Bounded excursion.** `|delta| < lim <= limit`, so overshoot at a step edge cannot exceed the unit's limit, whatever the input contrast.
- **No new clipping.** `lim <= headroom`, so an encoded luminance inside `[0, 1]` stays strictly inside `[0, 1]`. Neither unit can create a clipped highlight or a crushed black that was not already there. `texture_and_clarity_keep_encoded_luminance_inside_the_unit_range` checks this densely on four images at three extreme parameter combinations.
- **Out-of-range values pass through.** Outside `[0, 1]` the headroom is zero, so `delta = 0` and the pixel is returned untouched rather than clamped, as the host contract requires. `delta` is still continuous in `e` there, because `lim` falls to zero continuously.
- **Monotone and exact at zero.** `delta` is strictly increasing in `raw` (derivative `sech²`, value and slope 1 at the origin), and `raw = 0` gives exactly `0` with no rounding.

## Texture

```text
E     = encode(luminance(rgb))
B     = guided_self(E, r_texture, EPS_TEXTURE)
delta = soft_clip(gain_texture(amount) * (E - B), E, LIMIT_TEXTURE)
out   = reconstruct(rgb, L, decode(E + delta))

EPS_TEXTURE  = 1.0e-2        LIMIT_TEXTURE = 0.10
gain_texture(a) = a/100 * 0.80    for a >= 0
                = a/100 * 0.70    for a <  0
```

**Why one edge-aware smoother.** Everything finer than the radius is missing from the base, so the residual holds all of it, down to the pixel; structure coarser than the radius is in the base and left alone. In Lightroom's exports Texture is the same: at `+100` it multiplies every fine scale by about 1.8, with no peak. `EPS_TEXTURE = 1.0e-2` puts the filter's half-way point at a window standard deviation of 0.1 encoded (26 of 255 codes): fine detail stays out of the base, and a strong edge drives `a` toward 1, so the base reproduces it and little of it is scaled. Twice that value left 14 codes of overshoot beside a step.

**Gain criterion.** At `+100` fine detail is multiplied by `1.80`, and at `-100` by `0.30`, equally at every period to 12 px. A strength of `-100` does not remove the residual whole: skin and foliage without any fine structure look painted. The absolute excursion is bounded at `LIMIT_TEXTURE = 0.10` encoded, about 25 of 255 codes.

## Clarity

```text
E      = encode(luminance(rgb))
E_red  = downsample(E, 4)
(a, b) = guided_self_coefficients(E_red, r_red, eps_clarity(amount))
B      = upsample(a, 4) * E + upsample(b, 4)
delta  = soft_clip(gain_clarity(amount) * (E - B), E, LIMIT_CLARITY)
out    = reconstruct(rgb, L, decode(E + delta))

LIMIT_CLARITY = 0.15
eps_clarity(a)  = 1.0e-2          for a >= 0
                = 8.0e-2          for a <  0
gain_clarity(a) = a/100 * 1.00    for a >= 0
                = a/100 * 0.62    for a <  0
```

The base is computed on the reduced grid because a full-resolution guided filter at 1.6% of the long side would need 321 × 321 window sums per pixel at 60 MP; on the reduced grid the same neighbourhood costs a sixteenth of that. For a positive amount `eps_clarity` puts the half-way point at `0.1` encoded (about 26 codes), so the broad base follows genuine edges and flattens only the lower-contrast structure between them. A negative amount's base follows only much stronger edges (0.28 encoded): with the positive value it kept a photograph's strongest detail and softened the rest, which left faces and foliage blotched rather than soft.

**Gain criterion.** At `+100` the residual is doubled, which measures as a band gain of **2.03** from 8 px to 2.0 at 64 px periods, falling to **1.11** at 1024 px, well above its base scale. At `-100` 0.62 of the residual is removed, measuring **0.40** surviving. The negative gain is deliberately not 1: removing the residual entirely replaces the image with its own base, a fog rather than the soft rendering a negative Clarity is reached for. The absolute excursion is bounded at `LIMIT_CLARITY = 0.15` encoded, about 38 codes.

## Dehaze

The atmospheric model, per channel, in encoded values:

```text
I = t*J + (1 - t)*A
```

### The global estimate: atmospheric light

Computed once from the host's 1/16-per-side box-average reduction of the whole stage (at most 0.25 megapixels at the largest stage the host accepts):

```text
d(p) = min(R_r(p), R_g(p), R_b(p))                 the pointwise channel minimum
N    = clamp(max(16, ceil(0.001 * pixels)), 1, pixels)
S    = the N pixels of R with the largest d, ties broken by the smaller row-major index
A_c  = max(mean over S of R_c, A_FLOOR)            A_FLOOR = 1e-3
```

The ordering is total (value then index), so the selection is deterministic for any input, including a constant frame. The pointwise channel minimum is used rather than a second windowed dark channel because the 16 × 16 box average has already removed isolated bright pixels and the host caps this input at 0.25 MP. `A_FLOOR` exists so the division by `A_c` below is always finite. The estimate is 3 `f64`, 24 bytes.

### Transmission

The line `t = base - slope * veil` that both directions share:

```text
s = |amount| / 100
amount > 0 :  base = 1                    slope = OMEGA_MAX * s
amount < 0 :  base = 1 - VEIL_MAX * s     slope = VEIL_SLOPE * s
```

On the unit's own 4× reduced grid (the reduction is of linear light, then encoded):

```text
d(p)      = min over channels of clamp(encode(I_red_c(p)) / encode(A_c), 0, 1)
least(p)  = min over the (2*r_dark+1)^2 window of d
dark(p)   = max over the (2*r_dark+1)^2 window of least
t_raw     = base - slope * dark^DARK_EXPONENT
(a, b)    = guided_coefficients(encode(luminance(I_red)), t_raw, r_guide, EPS_DEHAZE)
t         = clamp(upsample(a, 4) * encode(luminance(I)) + upsample(b, 4), base - slope, base)

DARK_EXPONENT = 0.75    OMEGA_MAX = 0.48    VEIL_MAX = 0.24    VEIL_SLOPE = 0.68
EPS_DEHAZE = 1e-4
```

- **The minimum is followed by a maximum**, a morphological opening. It still ignores every bright thing smaller than the window, and gives the haze its extent back: the minimum alone carries the haze-free estimate of a dark object past its outline, and leaves a light band of untouched haze around every ridge line.
- **`d` is clamped to `[0, 1]`.** Without it a pixel brighter than `A` would be read as opaque haze rather than as no haze. With it, `t_raw` lies in `[base - slope, base]` for every input.
- **The refined `t` is held in the same range**, because the guided refinement can overshoot beside a transition. So the recovery gain is at most `1/(1 - OMEGA_MAX)`, 1.92, everywhere.
- **`DARK_EXPONENT`** makes a thin veil count for more than its share, so the middle distance clears along with the horizon.

`OMEGA_MAX`, `VEIL_MAX`, `VEIL_SLOPE` and `DARK_EXPONENT` are fitted to Lightroom's exports of photographs at -100 to +100. `+100` is well short of the exact inverse: the last of a veil holds little but noise and the airlight's own tint, which a full inverse blows up into false colour.

### Applying it

```text
A'_c = encode(A_c) + AIRLIGHT_NEUTRAL * (mean over channels of encode(A) - encode(A_c))
                                                                AIRLIGHT_NEUTRAL = 0.5
amount > 0 :  out_c = decode((encode(I_c) - A'_c) / t + A'_c)          (the veil taken off)
amount < 0 :  out_c = decode((encode(I_c) - A'_c) * t + A'_c)          (the veil added)
```

**The airlight is drawn half way to its own grey.** A clear sky's blue is read wholly as haze by the estimator, and taking a blue veil from it leaves the complement behind: skies turned an acid cyan and everything below them yellow.

**The negative branch adds a veil to a clear photograph too.** With the estimated transmission alone a haze-free scene has `t = 1` everywhere and a negative Dehaze would do nothing. `VEIL_MAX` is the veil every pixel takes, and `VEIL_SLOPE` the further veil where the photograph already holds one, so added haze deepens with distance. `negative_dehaze_adds_the_forward_models_veil` checks that on a clear scene the encoded veil is one transmission shared by the three channels.

The veil-adding branch never leaves the span of `I` and `A'`. The other is not clamped, so a recovered value may leave `[0, 1]` and is preserved, per the host contract.

### Monotonicity

For `amount > 0` the encoded deviation from `A'` is divided by a `t` that decreases in the amount; for `amount < 0` it is multiplied by a `t` that decreases in `|amount|`. So the ratio of output to input deviation is nondecreasing across the whole range, which `every_unit_is_monotone_in_its_amount` asserts at sample points on the hazed fixture. Texture and Clarity are monotone by the compressive gain's own monotonicity in `raw`, checked the same way.

## Unit order

**Dehaze, then Texture, then Clarity**, the design's default.

1. **Dehaze first** because it undoes a degradation of the scene: it should see the recorded scene, not a scene whose local contrast two other units have already amplified. Running it later would make the dark-channel estimate a function of Texture's and Clarity's settings.
2. **Texture before Clarity** so Clarity's broad base is computed over a frame whose fine content is already final; the reverse order would make the residual Texture scales depend on how much broad contrast Clarity had added, coupling two controls that should read as independent.

The order is frozen. The halos add along it, which is what the summed bound above accounts for.

## Identity, finiteness and refusal

Each unit at amount 0 returns its input untouched through an explicit branch, not through an encode/decode round trip, so the identity is exact with no rounding — `every_unit_at_zero_is_the_exact_identity` asserts bit equality on eight images. Any pixel whose `delta` is exactly zero takes the same path, so a pass-through is exact too. A neutral payload compiles to no operation at all.

Every stage is a composition of `+`, `-`, `*`, `/` by a value bounded away from zero (`var + eps`, the transmission floor, `A_FLOOR`), `tanh`, `exp` and `powf` with a positive base, so a finite input gives a finite output; `every_output_is_finite` exercises this over every fixture at the four extreme parameter corners. A non-finite **input** is out of scope for this reference and is the host's explicit `resource-limit` error, never a silently produced `NaN`.

## Measured figures

Every figure below is recomputed from the reference on each test run and compared against [`fixtures/presence/measurements.json`](../../fixtures/presence/measurements.json) by `measurements_match_reference`, so the note and the code cannot drift apart silently. All measurements are at a stage long side of 6000; the fixtures are small because a tile of such a stage is small.

### Step edges

Maximum encoded excursion and the furthest affected pixel from the edge, on a 1024 × 8 step (and its 8 × 1024 transpose, which gives identical figures — the filters are isotropic).

| Fixture | Unit | Amount | Overshoot (encoded) | Halo width (px) | Declared halo |
| --- | --- | --- | --- | --- | --- |
| `step-high` (linear 0.05 → 0.75) | Texture | +100 | 0.0352 | 20 | 22 |
| `step-high` | Texture | −100 | 0.0311 | 20 | 22 |
| `step-high` | Clarity | +100 | 0.0531 | 176 | 199 |
| `step-high` | Clarity | −100 | 0.0947 | 180 | 199 |
| `step-low` (linear 0.35 → 0.55) | Texture | +100 | 0.0385 | 20 | 22 |
| `step-low` | Texture | −100 | 0.0341 | 19 | 22 |
| `step-low` | Clarity | +100 | 0.0512 | 171 | 199 |
| `step-low` | Clarity | −100 | 0.0408 | 166 | 199 |

Both units stay inside their frozen limits (0.10 and 0.15 encoded) and inside their declared halos, asserted by `step_edge_overshoot_stays_inside_the_frozen_limits`. Clarity's 176 px halo at 24 MP is the honest cost of a 96 px base: a broad local-contrast control produces a broad, low-amplitude gradient beside a strong edge. It is bounded, not absent.

The gradient is all there is: nothing thinner sits on the edge itself. `clarity_adds_no_rim_to_a_step_edge` holds neighbouring pixels up to the edge within one code of each other on three steps of 51 to 128 codes at ±100, and `dehaze_draws_no_black_outline_round_a_dark_object` holds the last pixel of a dark object (code 85) against bright haze (205) above 70% of the object's own code at +50 and +75, and `dehaze_draws_no_light_band_round_a_dark_object` holds the haze beside the object to the haze further off.

### Band response

Encoded peak-to-trough gain on a sinusoid of the given period (encoded amplitude 0.005, measured away from the frame edges). Periods of 2 and 3 pixels are not usable probes on an integer grid, so 2.5 px is the finest period quoted.

| Period (px) | 2.5 | 4 | 8 | 12 | 16 | 32 | 64 | 128 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Texture +100 | 1.80 | 1.80 | 1.80 | 1.80 | 1.76 | 1.70 | 1.29 | 1.08 |
| Texture −100 | 0.30 | 0.30 | 0.30 | 0.30 | 0.33 | 0.38 | 0.75 | 0.93 |

| Period (px) | 8 | 32 | 64 | 128 | 256 | 512 | 1024 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Clarity +100 | 2.03 | 2.01 | 2.00 | 1.96 | 1.92 | 1.40 | 1.11 |
| Clarity −100 | 0.40 | 0.40 | 0.39 | 0.41 | 0.43 | 0.75 | 0.93 |

Both units are flat below their base scale and fall away above it, Texture's from about 32 px and Clarity's from about 512. `texture_scales_all_fine_detail_and_no_broad_structure` and `clarity_is_a_broader_band_than_texture` assert the shape.

### Quantization on an 8-bit gradient

On a 512 × 8 ramp whose input steps are exactly one 8-bit code every four columns, the largest step between adjacent output codes:

| Setting | Maximum output code step |
| --- | --- |
| Texture +100 | 1 |
| Clarity +100 | 2 |
| Texture +100 and Clarity +100 | 3 |

This is the "extra quantization boundary" evidence the design asks for, and it behaves as amplification must: a unit that doubles local contrast doubles the quantization steps already present in an 8-bit source. Nothing here creates a boundary that was not in the input; it widens existing ones, which on a smooth 8-bit gradient is where banding would first become visible. The 3-code figure with both units maxed is the worst case measured and is asserted as the frozen bound.

### Noise amplification

Ratio of output to input standard deviation of encoded luminance, on 96 × 96 uniform noise about linear 0.2.

| Linear amplitude | Texture +100 | Texture −100 | Clarity +100 |
| --- | --- | --- | --- |
| 0.005 | 1.80 | 0.30 | 2.00 |
| 0.02 | 1.78 | 0.32 | 1.99 |
| 0.08 | 1.59 | 0.48 | 1.92 |

Both units scale noise as they scale detail of the same size; at the largest amplitude the smoother starts treating the noise as structure and protecting it. Detail's noise reduction runs before Presence for this reason.

### Haze removal

A synthetic scene built through the forward model with a known `t` and `A = [0.85, 0.88, 0.95]`, containing black cells so the dark-channel prior holds in every window and 32 rows of pure haze so the atmospheric-light estimator has something to find. The figure is how far `+100` takes the scene's black cells from their hazed value back to black, in encoded luminance: 1 is the whole veil. It is deliberately a part of it ([Transmission](#transmission)), and `dehaze_removes_much_of_a_synthetic_veil_and_crushes_nothing` asserts that no cell passes black.

| Fixture | Transmission | Share of the veil removed |
| --- | --- | --- |
| `haze-flat` | constant 0.4 | 0.18 |
| `haze-ramp-gentle` | 0.38 → 0.42 across 128 px | 0.18 |
| `haze-ramp` | 0.25 → 0.90 across 128 px | 0.26 |

### f32 filter error and the frozen tolerance

The self-guided filter evaluated in `f32` against the same filter in `f64`, on the encoded luminance of the textured patch:

| Window radius | Maximum difference |
| --- | --- |
| 11 (Texture) | 3.7e-7 |
| 24 (Clarity, positive, reduced grid) | 1.2e-6 |
| 24 (Clarity, negative, reduced grid) | 4.2e-7 |

The error grows with the window, as box sums over larger windows must: a 49 × 49 window accumulates about 2400 additions before dividing.

## Frozen tolerance

Production versus this `f64` reference: **`2e-4 + 2e-4 * |reference|`** in linear light, and at most one output code of difference after quantization.

How it was estimated, from the measured figures above rather than from first principles:

- The worst measured `f32` filter error at a frozen radius is `1.2e-6` in the encoded domain.
- **Through Texture and Clarity** it is multiplied by the gain (at most 1) and then by the encoded-to-linear slope, at most `2.4/1.055 = 2.28` at encoded 1.0: `2.8e-6`.
- **Through Dehaze** an error in the transmission propagates through `(E - A')/t`, whose sensitivity is `|E - A'| / t²`, at most `1/0.52²`, and then the same slope: `1.0e-5`.
- `2e-4` covers both with headroom and is still below one 8-bit code everywhere, including near black where a code spans about `3e-4` of linear light.

`the_frozen_production_tolerance_covers_the_measured_f32_filter_error` asserts both propagation paths against this number, so a later change to a radius or a gain that would invalidate it fails the build. The implemented CPU reference is checked against this independent oracle. GPU qualification uses the separate output-class limits; this numerical-unit tolerance does not define the GPU picture gate.

## Rejected candidates

- **Local Laplacian filtering** (the published foundation behind Lightroom-era Clarity, per the [Lightroom research](../research/lightroom/detail-and-local-contrast.md#published-local-laplacian-foundation)). Rejected: it cannot tile within the 512 px summed halo. The pinned darktable source is explicit that its own local-Laplacian path sets `process_tiling_ready = FALSE`, as the [darktable research](../research/darktable/detail-and-local-contrast.md#local-contrast-two-processing-paths) records. A pyramid's coarsest level depends on the whole frame, so there is no finite halo to declare; adopting it would mean either abandoning tiled execution or truncating the pyramid, which is a different algorithm with no stated bound.
- **Bilateral grid** (darktable's other local-contrast path). Rejected for the same reason in a weaker form: the grid is a full-frame structure, so a tile's slice depends on splats from outside its halo. A per-tile grid would not be tile-invariant, which the host requires.
- **Edge-aware wavelets** (darktable's contrast equalizer). Rejected: the à trous decomposition's support doubles per level, so a decomposition deep enough for a 96 px base reaches far past the halo bound, and a shallow one is a difference of box filters with more machinery.
- **Upsampling the reduced filter's value** for Clarity's base and Dehaze's transmission. Rejected: within a reduced pixel of an edge the enlarged value is a blur of the edge's two sides, whatever the filter preserved. Clarity +100 then peaked 0.14 encoded beside the high-contrast step, against 0.053 from the coefficients, and Dehaze +50 drove the last pixel of a dark object against bright haze to black.
- **Gaussian unsharp masking** for Texture. Rejected: infinite support, so any halo is a truncation choice rather than a bound; and without edge awareness the overshoot beside a strong step has no mechanism to collapse.
- **A difference of two smoothers for Texture**, a band around a 10 px period. Rejected: detail finer than the band was barely touched while the band itself was tripled, so `+100` thickened structure instead of crispening it, and `-100` left the finest grain on a face.
- **A full-resolution guided filter for Clarity's base.** Rejected on cost, not correctness: 321 × 321 window sums per pixel at 60 MP, for a base that is by definition smooth. The reduced grid gives the same neighbourhood for a sixteenth of the work and the same halo.
- **The exact inverse in linear light for Dehaze** (`omega = 1`, transmission floored at 0.1). Rejected: on photographs `+100` crushed the foreground to black, turned skies acid and measured about 10 ΔE from Lightroom's own export, against about 6 for the encoded form; `-100` was a flat grey fog.
- **A per-channel dark channel with a spatial window for `A`.** Rejected: the host's 16 × 16 reduction already removes isolated bright pixels, and a second windowed estimator would add a parameter without a measurement to justify it.

## Limitations

Stated honestly, this is what the three frozen units cannot do.

- **Clarity's halo is 176 px wide at 24 MP.** A broad local-contrast control necessarily produces a broad gradient beside a strong edge. The compressive gain bounds its amplitude at 0.15 encoded and the guided base keeps it off genuine edges, but it is present and measurable: 0.053 encoded at `+100` on a high-contrast edge, and 0.095 at `-100`.
- **Dehaze removes part of a veil, never all of it.** Pushing past `+100` needs a second adjustment, Contrast or Blacks.
- **Dehaze's negative branch is not purely the estimated transmission.** The part of the veil every pixel takes is uniform, not depth-shaped, because a haze-free photograph carries no depth to shape it with.
- **Neither luminance unit distinguishes noise from texture.** Texture amplifies 0.02-amplitude noise by 1.78, Clarity by 1.99. Noise and real texture overlap in scale; no threshold here separates them, and none is claimed. Detail and noise reduction are delivered by a separate module with its own design.
- **Above a 60 MP stage the radii stop scaling,** so the effect is finer relative to the frame on a 16384 px panorama than on a 24 MP photograph. The alternative was refusing the operation entirely on such a stage.
- **Clarity's base is quantised to the 4× reduced grid.** Below a long side of about 1000 px the reduced radius rounds to 1 or 2 and the effective base is broader, relative to the frame, than 1.6% of the long side. The fixtures exercise that path deliberately; the scale-covariance claim is made for stages large enough for the rounding not to dominate.
- **The constants are fitted, not derived.** Texture's gains, negative Clarity and Dehaze's five constants are chosen against Lightroom's exports of charts and photographs and by eye on the owner's photographs; the figures here are from synthetic fixtures.

## Files

- `docs/design/presence-study.md` — this document.
- [`crates/luxforge-reference/src/presence.rs`](../../crates/luxforge-reference/src/presence.rs) — the literal `f64` transcription of the equations above: the plane/rectangle machinery that makes halo violations fail loudly, the finite-support filters, the reduction and upsample, the compressive gain, the three units, the atmospheric-light estimator and the whole-frame `apply_presence`.
- [`crates/luxforge-reference/src/lib.rs`](../../crates/luxforge-reference/src/lib.rs) — `pub mod presence;`.
- [`crates/luxforge-reference/tests/studies/presence.rs`](../../crates/luxforge-reference/tests/studies/presence.rs) — the deterministic image specs, the property proofs (exact identity, bit-identical tiled evaluation, halo table, achromatic and hue invariance, the encoded range bound, monotonicity, finiteness), the measurements, the `f32` comparison, the `#[ignore]`d fixture generator and the two reload checks.
- [`fixtures/presence/cases.json`](../../fixtures/presence/cases.json) — ten oracle cases on 24 × 24 images at two stage sizes, with full `f64` output.
- [`fixtures/presence/measurements.json`](../../fixtures/presence/measurements.json) — the 76 figures quoted above.
- [`fixtures/presence/README.md`](../../fixtures/presence/README.md) — what each fixture is and the frozen tolerance.
