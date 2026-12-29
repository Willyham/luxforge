# Tone curve

Status: implemented and verified on the M4 Mac; its photo-sized measurements are not taken and not tracked ([constraints](#resource-and-responsiveness-constraints)). This design answers the "Tone Curve" row of the Basic design's [later modules](basic-and-histogram.md#outcome-and-delivery-order). The reconstruction below black is [decided](#decided); the other consequential choices are [proposals with recorded defaults](#proposals-with-recorded-defaults) the module is built on and the owner can revise. Nothing here claims Lightroom or darktable numeric equivalence: Lightroom's Tone Curve panel is the familiarity reference for the name, the plot and the point gestures, not a rendering target.

The section is drawn on the [Tone curve board](develop-workspace/tone-curve.webp) (a point drag, with every planned section in its panel place) and in its states on the [planned module panels](develop-workspace/planned-module-panels.webp); [its own render](develop-workspace/modules/tone-curve.webp) shows the neutral and S-curve states. The boards are design references, not evidence of anything built; the delivered section differs from them where [Controls and interaction](#controls-and-interaction) says so.

It builds on what is delivered: the [field-patch module contract](modules-and-api.md#field-patches), the [`curve` control kind and parameter kind](ui-components.md#control-kinds) with the point editor, the channel switch and the histogram background that the developer controls proof already exercises, the [pointwise colour run](basic-and-histogram.md#pointwise-colour-processing), the [masked colour primitive](masking.md#masked-colour-and-masked-spatial), [presets](presets.md) over every field-patch action, and the frozen [Basic tone](basic-tone.md) vocabulary: the encoded luminance domain, the sRGB transfer continued past `[0, 1]`, the luminance-ratio reconstruction and its near-black threshold.

## Outcome and scope

One Lightroom-familiar section, **Tone curve**, that shapes the tones of the whole photograph with a point curve a person drags and an agent posts as the same list of points.

In scope:

- One module, `luxforge.curve`, owning one colour-stage layer with a **composite channel** that maps encoded luminance to encoded luminance and, after it, [one curve for each colour channel](#channel-curves), on the supported JPEG subset and every implemented RAW source alike.
- Points a person adds, drags, nudges, types and deletes in the curve editor, with the histogram drawn behind the plot; the same points through `edit.set-curve`; the module's sampled curve through `query.sample-curve`.
- The shared curve editor's gesture and layout changes listed under [module boundaries](#module-boundaries), which every `curve` control receives.
- Masks, presets, Lightroom preset import of the composite point curve, history, undo and redo, with the exact-image and numerical verification every module has.

Out of scope, with no placeholders: a "linear versus strong contrast" preset menu, dragging the histogram, adding a curve point from the photograph, non-monotone curves, a second curve editor, the board's full-width plot, dashed reference diagonal, `# Input Output` header and row layout without remove buttons, and any approximate preview.

## Module boundaries

| Component | Owns | Does not own |
| --- | --- | --- |
| Tone curve module (`crates/luxforge-core/src/modules/curve/`) | The field table, neutrality, the history words, the curve control and its sample query, the interpolant (its construction, extension and per-segment coefficients), and the one pointwise unit that applies it to luminance | Colour run execution, quantization, placement among other modules' layers, masks, drafts, history |
| Shared host, as delivered | Field-patch parsing, planning and labels; the `curve` kind's validation (point count, `0..=1` coordinates, strictly increasing `x`, non-decreasing `y`); the colour run and its output clamp; masked blending; the draft lifecycle; presets over `set-curve`; the curve editor and the sample-query plumbing | Any curve equation |
| Shared core, extended with this module | `Values::curve` in `modules/field_patch.rs`, the first module read of a curve field; `colour::luma::reconstruct_over_floor` in `colour.rs`, the floor-subtracted reconstruction, used by the curve unit, the Look and Basic's Tone unit | Any module-specific rule |
| Shared curve editor and desktop, changed with this module | The gesture classification, drag slop, snapping add, end-point and limit refusals, selection after add and remove, the hint and the Points disclosure ([controls](#controls-and-interaction)); the label rule for a curve that is the only control of a headerless group | Any recipe state: every change is a gesture or view state |
| Harnesses, extended with this module | The presets smoke's patch model over non-number fields, the latency harness's named-module curve, the evidence curve steps for the Points list and typed coordinates, the `tone-ramp.jpg` fixture and the `curve` smoke scenario | Product behaviour |

The descriptor vocabulary needs no change: no new control kind, parameter kind, stage, limit or timer. The UI components acceptance that "the Tone Curve … module can be declared against this vocabulary with no widget or desktop change" ([UI components](ui-components.md#verification-and-acceptance)) holds for the declaration; the module itself needs `Values::curve`, beside `number` and `is_default`, to read its field. The widget and desktop parts are the gestures and layout (a single click adds a point, double-click on a point removes it, the point list starts closed, the plot fills the panel's width) and what they need to work reliably: `CurveEditorEvent::Points(bool)`, `CurveEditorModel` and `CurveControl` fields, and a `CurveUi` flag. Every `curve` control receives them, the developer controls proof's included.

## The module

- **Identity.** Module `luxforge.curve`, title `Tone curve`, hint `A point curve over the photograph's tones`; effect `luxforge.curve.tone` (`CURVE_EFFECT`, exported at the crate root beside `MIXER_EFFECT`), stage `color`, order `5`, `single`, `maskable`; actions `set-curve` (the field patch) and `reset-curve`; query `sample-curve`. The registry lists it directly after Presence, which follows Basic, so its section follows Presence in the tools panel, collapsed, where the [workspace tool array](develop-workspace.md#tool-array) places it, and ahead of the [Detail](detail.md) section ([panel order](#landing-beside-detail-and-lens)).
- **Four curve fields**, `luminance`, `red`, `green` and `blue`, declared alike; what follows describes `luminance`, and the others are in [channel curves](#channel-curves): kind `curve` with `points_min 2`, `points_max 16`, `monotone true`, no `fixed_x`; default `[[0, 0], [1, 1]]`; `step 0.01`, `precision 2`, no `fine_step` (the Option nudge falls back to a tenth of the step, `0.001`). The host stores exactly the points it was sent, which the `curve` kind has already checked. Its refusals are the kind's generic texts, which name the field: "parameter luminance has an invalid curve point count" and "parameter luminance has an invalid curve point N". A patch that changes nothing is a no-op; `{}` is the canonical neutral payload and `{"luminance": [[0, 0], [1, 1]]}` the same state written differently.
- **One group**, `tone-curve`, drawn under the band with no header of its own: the curve, `Control::curve("set-curve", …, "Tone curve", "sample-curve")` with `background: histogram`, its four channels chosen by the editor's switch and no label line because the band names it; then the four [region sliders](#region-sliders) and Drag on photo, with the splits as handles on the plot. The curve control names the sliders and splits in its `regions`, which is how a client knows to draw the splits on the plot and which fields to send with a sample. The group is one reset and one preset scope, and the band carries the module reset and the active dot.
- **History words.** The field declares `.history("Tone curve")`, so a field patch is labelled by the delivered rule for a curve, its point count: `Tone curve 3 points`. A patch that returns the field to its default is `Reset Tone curve`, and so is `reset-curve`. A recipe row reads `Tone curve 3 points` or `Neutral`.
- **Neutrality** is the framework's rule: the layer is neutral exactly when `luminance` is canonically its default two points. An agent that posts exact on-diagonal points, or a person who clicks the drawn identity diagonal (the add snaps to a sample on it, so `x == y` exactly; [controls](#controls-and-interaction)), adds a point that a geometric rule would treat as a no-op whose point vanishes on the next refresh. So an on-diagonal three-point curve is a stored, described, labelled layer. `compile` still maps a curve that is the exact identity map to a colour operation with no units, so such a layer keeps the identity byte path and shares the source allocation. The exact identity test is, in `f64`, `points[0] == [0.0, 0.0] && points[n - 1] == [1.0, 1.0] && every x == y`, so `-0.0` equals `0.0`. Any other curve compiles to exactly one unit.
- **Points are a function of the encoded tone.** The plot's `x` axis is the sRGB-encoded luminance the histogram is drawn in, so the histogram background and the curve share one axis by construction, and `y` is the encoded output luminance. This is the same domain the Basic tone controls act in; the curve's `x = 0.5` is Basic's contrast pivot.

### Implementation layout

- `crates/luxforge-core/src/modules/curve/mod.rs`: `pub const CURVE_EFFECT: &str = "luxforge.curve.tone"`; `pub(crate) struct Curve` implementing `FieldPatch`; `pub(crate) type CurveModule = FieldPatchModule<Curve>`; constants `MAX_POINTS: usize = 16`, `SAMPLE_QUERY: &str = "sample-curve"` and `SAMPLE_SEGMENTS: usize = 256`. `modules/mod.rs` declares `mod curve;` and re-exports `CURVE_EFFECT`; `lib.rs` re-exports it beside `MIXER_EFFECT`.
- `crates/luxforge-core/src/modules/curve/unit.rs`: `pub(super) struct Interpolant { xs, ys, h, d: Vec<f64> }` with `fn new(points: &[[f64; 2]]) -> Self`, `fn value(&self, x: f64) -> f64` (the query's `f64` path) and `fn is_identity(points: &[[f64; 2]]) -> bool`; `pub(super) struct ToneCurve`, the `PointwiseColor`, built by `ToneCurve::new(&Interpolant)`.
- The spec:

  ```rust
  Spec::new("luxforge.curve", "Tone curve", "A point curve over the photograph's tones", CURVE_EFFECT, EffectStage::Color)
      .order(5)
      .maskable()
      .set_notes("A monotone point curve over encoded luminance, placed after Basic and before the colour mixer by declared order")
      .fields([Field::new(
          ParameterDescriptor::curve("luminance", 2, MAX_POINTS).monotone().step(0.01).precision(2).default(json!([[0, 0], [1, 1]])),
          "Luminance",
      ).history("Tone curve")])
      .group(Group::new("Tone curve", ["luminance"]).extra(
          Control::curve(SET_CURVE, vec![CurveChannel { parameter: "luminance".into(), label: "Luminance".into() }], "Tone curve", SAMPLE_QUERY)
              .background(CurveBackground::Histogram),
      ))
      .query(ActionDescriptor {
          parameters: vec![ParameterDescriptor::curve("luminance", 2, MAX_POINTS).monotone()],
          ..ActionDescriptor::new(SAMPLE_QUERY, "Sample tone curve", "257 samples of the curve through the submitted points")
      })
      .collapsed()
  ```

  The query's parameter is the field's kind exactly, optional and without a default, which the descriptor validator requires of a sample query.
- `crates/luxforge-core/src/modules/registry/mod.rs`: `linked_modules` is `[Arc<dyn ToolModule>; 14]` with `Arc::new(CurveModule::new())` directly after `PresenceModule`, which follows `BasicModule`.

## Placement

The delivered host places a new layer by its effect's stage and declared order and never moves an existing layer ([registry](modules-and-api.md#registry)). Basic declares order `0` and the mixer `10` in the colour stage; the curve declares **order `5`**, so a curve layer always lands after the Basic layer and before the mixer layer whichever was touched first, and a stack stored in another order renders in its stored order. Within a mask the same rule places the masked curve layer after the masked Basic layer and before the masked mixer layer, and masked curve layers follow the global one in mask-list order ([mask order](masking.md#order)).

Why after Basic: the curve finishes the global tone shaping Basic starts, in the same encoded domain, so the composition is one monotone luminance map a person reads from the plot. Why before the mixer: the mixer addresses the colours of the toned photograph, and its order-10 place is kept. Why not after the mixer: a luminance curve after Oklab hue and chroma changes would still be hue-preserving, but the panel would then read top to bottom in an order the pipeline did not follow. The neutral picker samples the stage the Basic layer receives, so the curve never sits in front of it.

Canonical stack for a fully edited photograph: source (RAW only) → Detail restoration → Basic → **Tone curve** → mixer → presence → orientation → lens correction → perspective → crop → vignette → grain.

## Processing contract

The unit is one `PointwiseColor` in the layer's colour operation, evaluated in the existing run with no new quantization boundary and the run's single clamp at the end: values outside `[0, 1]` and negative values are preserved, nothing is clamped inside the unit, alpha is never touched, and a non-finite value fails the render or sample as every colour unit's does. Per pixel:

```text
L        = 0.2126*R + 0.7152*G + 0.0722*B        Rec. 709 luminance on linear sRGB
x        = encode(L)                             the sRGB OETF, analytically continued (basic-tone.md)
y        = C(x)                                  the curve, below
L_out    = decode(y)                             the inverse, continued the same way
L_floor  = decode(C(0)) = decode(y_0)            the curve's black level, once per curve
|L| <  1e-6:  rgb_out = rgb + (L_out - L)                        the additive near-black rule
|L| >= 1e-6:  rgb_out = L_floor + rgb * ((L_out - L_floor) / L)  the floor-subtracted ratio
```

`encode`, `decode`, the luminance weights and the `1e-6` threshold are the Basic tone contract's: production uses `colour::srgb::{encode_f32, decode_f32}`, `colour::luma::rec709` and `colour::luma::NEAR_BLACK` from `crates/luxforge-core/src/colour.rs` and never restates the transfer function. The reconstruction is the frozen one applied to the floor-subtracted output: both branches of the frozen rule act on `L_out - L_floor` in place of `L_out`, and `L_floor` is added back to every channel. The additive branch simplifies to the frozen additive rule unchanged. Production implements it as `colour::luma::reconstruct_over_floor(rgb, l_in, l_out, l_floor)`, which calls `colour::luma::reconstruct` unchanged when `l_floor == 0.0`.

Properties of the reconstruction, proved by the study and then by production tests:

- **The frozen rule when the black is not lifted.** When `y_0 = 0`, `L_floor = decode(0) = 0` exactly, and the unit is the frozen luminance-ratio reconstruction bit for bit (`reconstruct_over_floor` calls `reconstruct`). Every curve whose first point has output `0` is in this case.
- **Greys stay grey.** Three equal channels go through the same operations and stay bit-identical to each other.
- **A non-negative scale.** For `|L| >= 1e-6`, `k = (L_out - L_floor) / L >= 0` for every admissible curve: `C` is non-decreasing with `C(0) = y_0`, and `encode` and `decode` are increasing with `encode(0) = 0`, so `L_out - L_floor` has the sign of `L` or is zero. No channel's offset from the floor grey changes sign, and no hue inverts.
- **Hue.** When `y_0 = 0` the output is `k · rgb` with `k >= 0`: Oklab hue is exactly preserved, because a uniform non-negative scale of linear RGB scales `a` and `b` equally, and relative saturation (chroma over luminance) is preserved; the study measures at most `1.9e-11` degrees of hue and `2.2e-13` of relative saturation, which is `f64` rounding. When `y_0 > 0` the output is the floor grey plus a non-negative scale of the input: the deep shadows desaturate toward that grey, as a matte curve does, and Oklab hue there is not claimed exact.
- **Bounded at the threshold.** At `|L| = 1e-6` the two branches differ by `(k - 1) · (rgb - L)`, and `k` near black is bounded by the curve's slope there, so the switch adds no visible step. The frozen ratio under a lifted black would scale by `L_out / L`, which grows as `L_floor / L`.

This reconstruction is the one way the composite differs from a per-channel curve, which colours greys and shifts hues; the difference is stated to people in the user guide and the channel choice stays a [proposal](#proposals-with-recorded-defaults).

### The curve `C`

Given the checked points `(x_0, y_0) … (x_{n-1}, y_{n-1})`, `n` in `2..=16`, `x` strictly increasing, `y` non-decreasing:

1. **On the span `[x_0, x_{n-1}]`: a monotone piecewise-cubic Hermite interpolant** (PCHIP, Fritsch–Carlson monotonicity with Fritsch–Butland weighted-harmonic-mean knot slopes), the construction the [mixer's hue warp](mixer-study.md#the-warp) already froze, here open rather than periodic. With `h_i = x_{i+1} - x_i` and secants `Δ_i = (y_{i+1} - y_i) / h_i`, all in `f64`:
   - interior knot slope `d_i = (w_1 + w_2) / (w_1 / Δ_{i-1} + w_2 / Δ_i)` with `w_1 = 2 h_i + h_{i-1}` and `w_2 = h_i + 2 h_{i-1}`, and `d_i = 0` when either adjacent secant is `0`;
   - end slopes `d_0 = Δ_0` and `d_{n-1} = Δ_{n-2}`;
   - **a non-finite secant** (only possible for a subnormal `h_i`): segment `i` is linear, `C = y_i + (y_{i+1} - y_i) · t`, and `Δ_i` enters its neighbours' harmonic means as `+∞` (its term `w / Δ_i` is `0`). A knot slope with no finite adjacent secant, and an end slope taken from a non-finite secant, belong only to linear segments, are never evaluated and are stored as `0`;
   - on segment `i`, with `t = (x - x_i) / h_i`: `C(x) = y_i h00(t) + h_i d_i h10(t) + y_{i+1} h01(t) + h_i d_{i+1} h11(t)`, the cubic Hermite basis, and a segment whose two `y` are equal is exactly constant by a direct rule rather than by evaluating the basis.
2. **Inside `[0, 1]` but outside the span: held flat** at `y_0` below `x_0` and at `y_{n-1}` above `x_{n-1}`, the rule the controls proof states and the one a moved endpoint means in a curve editor (an endpoint dragged inward clips the tones beyond it). So `C(0) = y_0` and `C(1) = y_{n-1}` for every point list.
3. **Outside `[0, 1]`: a unit-slope extension**, `C(x) = y_0 + x` for `x < 0` and `C(x) = y_{n-1} + (x - 1)` for `x > 1`. Exposure and white balance run before this unit and routinely push encoded luminance past `1` on the JPEG path, and scene-linear RAW planes carry values above white until the terminal boundary. Holding flat there would collapse every over-white value to one output, which the mixer and Presence downstream would then see as a plateau; a tangent extension would amplify them by the end segment's slope, which the tone study measured and rejected for its own family. Slope one keeps them finite, keeps their ordering, keeps them apart from each other by exactly the distance they had, and is continuous with the curve at the boundary. For the identity curve it is the identity.

Properties, each proved by the study and then by production tests rather than asserted:

- **Interpolation.** `C(x_i) = y_i` at every knot.
- **Monotone.** `C` is non-decreasing on the whole real line for every admissible point list: on each segment both Hermite slopes lie in `[0, 3 · min(Δ_{i-1}, Δ_i)]` (the harmonic mean is at most three times the smaller secant, the end slopes are exactly one secant), which is inside the Fritsch–Carlson monotone region; linear segments, the flat holds and the unit-slope tails are monotone by inspection; and the pieces meet continuously. A non-decreasing curve on a non-decreasing luminance never inverts two tones, so the composition with Basic's monotone curve is monotone. Strict positivity is not claimed: a person may draw a flat segment, and it is exactly flat.
- **No overshoot.** On segment `i`, `C(x)` lies within `[y_i, y_{i+1}]`, so a curve never leaves `[0, 1]` for an input in `[0, 1]`, whatever the points.
- **Smooth.** `C` is C1 across every interior knot whose two segments are cubic (the two segments share `d_i`), which is what keeps a gradient from showing a crease at a point; it is only C0 at the span's ends where it meets a flat hold, at `0` and `1` where it meets the tails, and beside a linear segment, and that is stated.
- **Identity.** Points all on the diagonal with the span covering `[0, 1]` give slopes exactly `1` and `C(x) = x` to within `f64` rounding (at most `3.3e-16` over the grid for 1,000 random on-diagonal lists); `Interpolant::value` returns `x` exactly for an exact identity point list, and production compiles that case to no unit at all.
- **Two points are an affine map.** `[[0, a], [1, b]]` is `C(x) = a + (b - a) x`: the black and white points, the remap Basic's Whites and Blacks perform, so an agent can post one without a slider. The pixels agree with Basic's, a lifted black included, within 10⁻¹⁵ relative over 99,674 pixels in the study ([study](#reference-study-and-fixture)).
- **Finite.** Every finite input and every admissible point list gives finite knot slopes and a finite `C(x)`, the subnormal-spacing case included: a non-finite secant makes its segment linear, and every division is by a strictly positive `h_i` or a strictly positive harmonic-mean denominator. The sRGB encode and decode are finite on the tested `[-0.5, 2.0]` extended domain, as the tone study proved.

Why this interpolant and not another, measured by the study on the same point sets over a 4001-point grid and an 8-bit ramp: a natural cubic spline and a Catmull–Rom spline overshoot between points and can leave `[0, 1]` or invert tones, so a person could not trust that the plot's monotone points give a monotone map; linear interpolation is monotone but only C0, and its slope steps at every knot show as creases on a smooth gradient; Akima is not guaranteed monotone. PCHIP is the smallest construction that is shape-preserving, local (moving one point changes at most the two segments either side plus their neighbours' slopes) and already frozen in this repository. Its known cost is that its slope at a knot is bounded by the smaller neighbouring secant, so a curve rises a little less steeply into a sharp corner than a free spline would draw; that is the trade for never overshooting.

What `curve_study_figures` prints for the comparison, with the flat holds and unit-slope tails the same for every candidate and a step down counted as an inversion only beyond eight ulps of the value:

| Candidate | Named sets leaving `[0, 1]` (largest overshoot) | Named sets inverting | 10,000 random lists leaving `[0, 1]` / inverting | Largest slope jump at a knot, steep sets aside |
| --- | --- | --- | --- | --- |
| Linear | 0 | 0 | 0 / 0 | `1.80` (`wiggle-16`); `0.40` on `midtone-lift`, `s-curve` and `inverse-s` |
| Natural cubic | 4, three by overshoot (`38.4` on `steep-600`, `1.9e6` on `collapsed-1e-8`, `2.2e13` on `collapsed-4eps`) and `subnormal` non-finite | 6: those four, `wiggle-16` and `flat-pair` | 4,930 (largest `4.8e4`) / 8,993 | `4.4e-16` |
| Catmull–Rom | 2 (`0.147` on `steep-600`, `0.148` on `subnormal`, which also goes non-finite) | 4: those two, `wiggle-16` and `flat-pair` | 684 (largest `0.134`) / 8,578 | `0` |
| PCHIP | 0 | 0 | 0 / 0 | `0`; only `subnormal`'s linear segment meets its neighbour with a jump |

Inside a segment the free splines also leave the segment's own knot values, by `0.0132` (natural cubic) and `0.0046` (Catmull–Rom) on `wiggle-16` and `0.0109` and `0.0250` on `flat-pair`, so a flat segment is not flat under either. On the 512-pixel 8-bit ramp (input code `round(k · 255 / 511)`, the curve's output quantized) the candidates use nearly the same codes where none overshoots, 230 or 231 on `midtone-lift`, `s-curve` and `inverse-s` with a longest run of 4, so linear's cost is the crease, not lost codes; on `wiggle-16` linear and PCHIP use 128 codes and the free splines 140 and 144, the extra codes coming from their excursions.

### Channel curves

`red`, `green` and `blue` hold one curve each, in the same kind, bounds and interpolant as `luminance`. They are one second `PointwiseColor`, `ChannelCurves`, after the luminance unit: `c_out = decode(C_c(encode(c)))` for each linear channel `c`, with the frozen transfer functions and `C`'s tails, so values outside `[0, 1]` keep their order and nothing is clamped. A channel whose curve is the exact identity passes untouched, bit for bit, and with all three the unit is not compiled. Unlike the luminance curve it moves greys and hues, which is its purpose. The GPU program is `channels.wgsl`. History names them `Red curve 3 points`, and a curve returned to the diagonal is `Reset Red curve`.

### Region sliders

The sliders under the plot are Lightroom's parametric curve: `region-highlights`, `region-lights`, `region-darks` and `region-shadows` (-100 to 100, 0 by default), and `region-shadow-split` (10 to 70, 25), `region-midtone-split` (20 to 80, 50) and `region-highlight-split` (30 to 90, 75). They make one curve that runs ahead of the luminance curve through the same `ToneCurve` unit and program, compiled only while a region slider is moved.

With the splits `a < b < c` as fractions, each closer than 0.1 to the one below read as 0.1 above it, a region adds `v / 100 · reach` times a smooth bump that is 1 at its centre and 0 outside its support:

| Region | Support | Centre | Reach at 100 |
| --- | --- | --- | --- |
| Shadows | 0 to `b` | `a / 2` | half the centre's distance from 0 |
| Darks | 0 to `c` | `(a + b) / 2` | 0.3 of the centre's nearer side |
| Lights | `a` to 1 | `(b + c) / 2` | 0.3 of the centre's nearer side |
| Highlights | `b` to 1 | `(c + 1) / 2` | half the centre's distance from 1 |

**In the panel.** `regions.splits` are drawn as three handles on a rail under the plot, on the plot's own axis, each held at least `least_gap` from its neighbours; `sample-curve` takes the region fields with `luminance` and answers `result`, the curve the regions and the points make together, which the plot draws bright, over the points' own curve in a faint line, while a region slider is away from 0. On the Red, Green and Blue channels the sliders and handles are hidden: they shape luminance alone.

The sum over `x` is read at sixteen even tones, held to `[0, 1]` and to a running maximum, so opposing sliders flatten tones and never reverse them. Those points are the curve. `luxforge_reference::curve::region_points` is the independent reference. The reaches are chosen, not fitted to Lightroom.

#### Drag on photo

A `picker` under the sliders enters the module's canvas mode, a `sample-apply` with `drag: true` ([canvas](modules-and-api.md)), as [the Colour mixer's](presence-mixer-vignette.md#drag-on-photo) does. A press locates the content pixel and runs `query.curve-region-sample {x, y}`, which reads the mean of a 5 × 5 patch of the stage the layer receives and answers `{tone, fields}`: its encoded luminance in percent, and the slider of the region that tone lies in by the splits the layer holds. Dragging up or down moves that slider through its own draft, committed as one entry on release, and the mode stays on. It moves no point of the point curves.

### Production evaluation

`ToneCurve::new` builds everything in `f64` and casts each value to `f32` once:

- per knot, `x_i` (as `x32`) and per segment `inv_h_i = 1 / h_i`, cast saturating at `f32::MAX`;
- per segment, the `t`-form coefficients `c0 = y_i`, `c1 = h_i d_i`, `c2 = 3 Δy − 2 h_i d_i − h_i d_{i+1}`, `c3 = −2 Δy + h_i d_i + h_i d_{i+1}` with `Δy = y_{i+1} − y_i`; a flat segment has `c1 = c2 = c3 = 0`, and a linear segment (non-finite secant) has `c1 = Δy`, `c2 = c3 = 0`;
- `y_0`, `y_{n-1}` and `L_floor = decode(y_0)`.

Per pixel, the curve is evaluated by the first rule that applies:

1. `x < 0`: `y_0 + x`;
2. `x > 1`: `y_{n-1} + (x − 1)`;
3. `x <= x32[0]`: `y_0`;
4. `x >= x32[n−1]`: `y_{n-1}`;
5. otherwise `i = partition_point(x32, |k| k <= x) − 1`, clamped to `0..=n−2`; `t = ((x − x32[i]) * inv_h[i]).clamp(0.0, 1.0)`; `C = c0 + t · (c1 + t · (c2 + t · c3))`.

`h` and `1 / h` are never computed in `f32`, and no local-`u` polynomial is used: knots closer than an `f32` step collapse to one `f32` value, and the rules above then pick the later segment, give a finite `t` and keep `C` within the segment's knot values up to `f32` rounding (every `|c| <= 9`). `is_finite` checks every cast coefficient; `describe` writes `luxforge.curve.tone` and the `f64` points with the shortest round-trip form. The unit ignores the row coordinates.

### Cost

Per pixel, in `f32`: the luminance, one `encode`, a segment search over at most sixteen knots (four comparisons), one cubic in `t` by Horner, one `decode` and the reconstruction's subtract, divide and three multiply-adds. That is the Basic tone unit's own work minus its `exp`. The recorded cost of Exposure plus the three composed Tone stages over the colour baseline is about 48 ms (24 MP) and 127 ms (60 MP) on the `editor-performance` crop-fit stack, whose output stage is 3695 × 2077 and 5542 × 3116 ([performance](../specs/performance.md#core-render-one-run-30-samples-per-recipe)), not a full frame. One curve unit is expected to cost less on the same stack; `editor-performance` carries a `tone_curve_layer()` row (the `s-curve` set) on that stack to measure it, and its figure is not yet recorded. No lookup table: a 4096-entry table with linear interpolation can miss a steep segment's cubic by more than the frozen tolerance, and the direct cubic is already cheap. The unit runs in the existing colour run, so it takes the colour pass's measured parallel threshold, the row-chunk scratch budget and the masked-run blend as delivered; it adds no pass kind, no allocation that scales with the image, no timer and no hop on the input path.

### Sample query and point queries

`query.sample-curve` takes `asset_id`, an optional `entry_id`, an optional `mask` (the host adds it for a maskable module) and one of the four curves. With `luminance` it also takes the region sliders and splits, and then answers `result` beside `points` ([region sliders](#region-sliders)). With exactly one curve it returns `{"points": [[i / 256, C(i / 256)] for i in 0..=256]}`, computed by `Interpolant::value` in `f64`, the construction production casts its coefficients from, so the plot shows the curve the pixels receive. With none or several it is refused with "sample-curve requires exactly one channel's points". `entry_id` and `mask` are accepted and select nothing: the answer depends only on the submitted points. It runs on the catalog owner, reads no pixel and allocates no frame (the answer is a small JSON value); it is answered for the entry the desktop shows, and only while the curve is on screen, as the delivered sampling rule says. It reads no pixel, so it stays an owner query while pixel-reading queries go to the tile service ([Detail](detail.md#pixel-reads-off-the-owner)).

The owner plans `render.sample`, the neutral picker and other pixel reads in `O(layers)` without reading a pixel, then the tile service evaluates them off the owner. The unit is pointwise, and no-op detection and validation compare payloads, never pixels.

## Frozen tolerance

Fixture inputs are `f32`-representable linear triples, so the tolerance measures the unit and not the input cast.

- **Forward tolerance.** For a point set whose steepest slope `s_max` (the largest value of `C'` on any segment, computed exactly from each segment's quadratic derivative by `CurvePoints::peak_slope`) is at most `64`, production versus the `f64` reference is within **`1e-5 + 1e-5 × |reference|`** per channel in linear float, and at most one output code after quantization: the Basic tone tolerance.
- **Backward tolerance.** For a steeper set, the `f32` luminance and encode errors (about `1e-7` relative) are amplified by the slope and the forward bound does not hold. Production must then lie, per channel, within the range of the reference evaluated with the encoded input perturbed to `x · (1 − 2^-20)` and `x · (1 + 2^-20)` (`luxforge_reference::curve::curve_pixel_with_input_error`), widened by the forward tolerance; and the unit must stay finite and monotone on the grey ramp. The study measures that band, the largest change of a grey pixel from a `2^-20` relative error in its encoded input over 20,001 encoded inputs in `[0, 1]` plus 1,025 per segment: at most `0.26` forward tolerances on every named set of peak slope up to `2.755` (`wiggle-16`), `26.1` on `steep-600` (`3.99e-4` linear) and `1.6e4` on both collapsed sets (`0.186` linear).

The bound is on the peak slope rather than the knot slopes: a steep segment between two flat ones has both knot slopes `0` and a peak slope of one and a half times its secant. Production's largest deviation of each class over the fixture is recorded with the module, as the tone and mixer studies did for theirs. As `production_matches_the_frozen_curve_fixture_within_tolerance` measures it over the 1,204 cases: in the forward class, `7.6e-7` in linear light (`0.014` forward tolerances, `wiggle-16/ramp-63`); in the backward class, `4.8e-7` from the unperturbed reference (`steep-600/ramp-63`) and no channel outside the backward band. Through `render`, every channel is at most one code from the reference's code: on the RAW linear path over the 1,204 cases, and on the byte path over every grey code and a colour cube in steps of 51 under each named set.

### Reference, study and fixture

- **Reference** `crates/luxforge-reference/src/curve.rs`, registered as `pub mod curve;` in `lib.rs`: `pub struct CurvePoints` with `CurvePoints::new(&[[f64; 2]])` (panics on an inadmissible list), `knot_slopes(&self) -> &[f64]`, `peak_slope(&self) -> f64` and `floor(&self) -> f64` (`L_floor`); `pub fn curve(points: &CurvePoints, x: f64) -> f64`; `pub fn curve_pixel(points: &CurvePoints, rgb: [f64; 3]) -> [f64; 3]`; `pub fn curve_pixel_with_input_error(points: &CurvePoints, rgb: [f64; 3], relative: f64) -> [f64; 3]`. `curve_pixel` returns an exact identity point list's input unchanged, as production compiles that curve to no unit. It calls `crate::tone::luminance` and `crate::srgb::{encode_extended, decode_encoded}` and declares `const EPSILON_L: f64 = 1e-6`, documented as `tone.rs`'s; it does not edit the frozen `tone.rs` and restates no transfer function (`cargo xtask check-repository`'s `srgb-transfer-function` rule).
- **Study** `crates/luxforge-reference/tests/studies/curve.rs`, registered as `mod curve;` in `tests/studies/main.rs`, over the named point sets and 10,000 seeded random admissible lists (2 to 16 points) from the crate's `SplitMix64`. Tests: `interpolates_every_knot`, `dense_forward_differences_are_nondecreasing_for_named_and_10000_random_lists` (a 4001-point grid over `[-0.5, 2.0]`), `no_segment_leaves_its_knot_values`, `knot_slopes_are_at_most_three_times_the_smaller_secant`, `is_c1_at_interior_knots`, `on_diagonal_points_are_the_identity`, `two_points_are_affine`, `equal_outputs_are_exactly_flat`, `subnormal_and_collapsed_spacing_stays_finite_and_monotone`, `greys_stay_grey_and_hue_is_kept_when_black_is_not_lifted`, `a_lifted_black_never_inverts_a_channel_about_the_floor`, `a_curve_through_basic_black_and_white_points_matches_basic` (for Whites ≥ 0, the points `[[bp, 0], [wp, 1]]`, or `[[0, y_0], [wp, 1]]` where Blacks lifts black to `y_0`, against `tone_pixel`, for pixels whose encoded luminance lies between the points), `lifted_black_near_black_noise_spread`, `committed_curve_case_fixture_matches_the_reference`; ignored: `regenerate_committed_curve_case_fixture`, `curve_study_figures` (the candidate comparison and every figure this document quotes) and `visual_review_writes_curve_sweeps_to_a_temp_dir`.
- **Lifted-black noise.** `lifted_black_near_black_noise_spread` renders 20,000 pixels whose channels are drawn independently with mean `0.0015` and standard deviation `0.0015` in linear light (Box–Muller over `SplitMix64(1)`) through `lifted-black`, quantizes with `srgb::code`, and measures each pixel's channel spread (largest code minus smallest). It asserts a 99th-percentile spread of at most 24 codes and no pixel above 48, prints the 50th, 90th and 99th percentiles and the maximum, and prints the frozen ratio's figures on the same field for comparison. Percentiles are by nearest rank. The study measures:

  | Rendering of the field | p50 | p90 | p99 | Max | Pixels above 40 codes |
  | --- | --- | --- | --- | --- | --- |
  | No curve (the field itself) | 7 | 12 | 16 | 22 | 0% |
  | `lifted-black`, floor-subtracted ratio | 7 | 13 | 19 | 40 | 0% |
  | `lifted-black`, frozen ratio | 32 | 65 | 169 | 255 | 28.6% |
  | Basic Blacks `+100` | 6 | 11 | 16 | 30 | 0.0% |
- **Named point sets:** `identity` `[[0, 0], [1, 1]]`; `identity-3` `[[0, 0], [0.5, 0.5], [1, 1]]`; `midtone-lift` `[[0, 0], [0.5, 0.6], [1, 1]]`; `s-curve` `[[0, 0], [0.25, 0.2], [0.75, 0.8], [1, 1]]`; `inverse-s` `[[0, 0], [0.25, 0.3], [0.75, 0.7], [1, 1]]`; `lifted-black` `[[0, 0.1], [1, 1]]`; `cut-white` `[[0, 0], [1, 0.9]]`; `inner-span` `[[0.2, 0], [0.8, 1]]`; `wiggle-16` with `x_k = k / 15` and `y_k = k / 15 + 0.03 · (−1)^k` for `k` in `0..16`; `flat-pair` `[[0, 0], [0.4, 0.35], [0.6, 0.35], [1, 1]]`; `steep-600` `[[0, 0], [0.5, 0], [0.5025, 1], [1, 1]]` (peak slope 600); `collapsed-4eps` `[[0, 0], [0.5, 0.4], [0.5 + 4 · f64::EPSILON, 0.6], [1, 1]]`; `collapsed-1e-8` `[[0, 0], [0.5, 0.4], [0.50000001, 0.6], [1, 1]]`; `subnormal` `[[0, 0], [1e-310, 1], [1, 1]]`. Their peak slopes, as the study prints them: `identity` and `identity-3` 1, `midtone-lift` 1.28, `s-curve` 1.3304, `inverse-s` 1.2727, `lifted-black` 0.9, `cut-white` 0.9, `inner-span` 1.6667, `wiggle-16` 2.755, `flat-pair` 2.1667, `steep-600` 600, `collapsed-4eps` `3.378e14`, `collapsed-1e-8` `3.0e7` and `subnormal` infinite (its first secant overflows `f64`, so that segment is linear); the last four take the backward tolerance. `lifted-black` (`L_floor = 0.0100`) and `wiggle-16` (`y_0 = 0.03`, `L_floor = 0.0023`) are the sets with a lifted black.
- **Fixture** `fixtures/curve/curve-cases.json`: `{"point_sets": {name: {"points": [[x, y], …], "peak_slope": s}}, "cases": [{"name", "set", "input_linear_rgb", "expected_linear_rgb"}], "samples": {name: [[x, C(x)] × 257]}}`, with `peak_slope` `null` where it is not finite (`subnormal`) and each case named `{set}/{input}`. 86 inputs per set, 1,204 cases: an encoded grey ramp over `[-0.5, 2.0]` in 64 steps (65 greys), decoded and cast to `f32`; the eight corners of the unit cube (black, white, the three primaries and their three complements) at full intensity and scaled by `0.25`; near-black chroma `(3e-4, 1e-5, 1e-5)` and `(2e-4, -1e-4, 3e-4)`; negative luminance `(-0.1, 0, 0)` and `(0.2, -0.1, 0.1)`; over-white `(1.5, 1.2, 0.9)`; each value `f32`-representable. Generated by the ignored test and reloaded on every ordinary run at `1e-12`, as `fixtures/mixer/README.md` describes for the mixer; described in `fixtures/curve/README.md` and a paragraph in `fixtures/README.md`.

## Controls and interaction

A point drag drafts through `draft.begin`, `draft.set` and `draft.commit`, previews each accepted value with the GPU's frame, or where the GPU does not draw it the reference renderer's whole frame (the CPU proxy in a session without a GPU), following motion, the histogram marked updating until the release's counts, and commits once on release; Escape cancels; arrow keys nudge the selected point by `0.01`, Shift by ten times and Option by a tenth, each coordinate rounded through `f32`; right-click copies the exact `edit.set-curve` request. Adding, removing and typing commit at once, as the desktop does for every curve. The widget's changes, shared by every `curve` control:

- **Click classification.** The widget classifies a left press with `iced::mouse::Click::new(point, mouse::Button::Left, state.last_click)`, as `widgets/double_click.rs` does, using iced's thresholds (300 ms, 6 px). `Kind::Single` on a point selects it and arms a drag; `Kind::Single` away from every point publishes `Add` and arms a drag on the point the host adds: once the model holds one more point than at the press, motion past the slop moves the host's selected point, which is the new one. An add the host refuses leaves the count, so its drag moves nothing. The add has already committed, so the drag is its own draft and history entry; the desktop opens that draft on the first move after the add's answer, so it drafts on the revision the add made; `Kind::Double` on a point publishes `Remove(index)` and nothing else; `Kind::Triple` publishes nothing. A `Kind::Double` whose first press published `Add` publishes nothing, whether or not the host has answered the add by then, so a double-click on empty plot adds one point and never removes the point it just added; a `Kind::Double` away from every point publishes nothing either.
- **Drag slop.** `const DRAG_SLOP: f32 = 3.0`: after a press on a point, or one that added a point, no `Move` is published until the pointer has moved more than 3 px from the press. A press and release without motion, or with jitter inside the slop, opens no draft and commits nothing, so the first press of a double-click on a point never drafts a move.
- **Where an add lands.** When the pointer is within `CURVE_SNAP_RADIUS = 4.0` px of the drawn sampled curve, the widget publishes `Add` at the nearest sample, `[k / 256, C(k / 256)]` as the host supplied it, so a click on the drawn line adds a point on the curve (exactly `x == y` on the identity). Otherwise it publishes the pointer's fraction, and the desktop clamps `y` between the neighbours as delivered. An add at an existing point's `x` is ignored as delivered.
- **Selection.** After an add the new point's sorted index is selected; after a remove the selection is cleared, so the next nudge or Delete acts on the point the person sees selected.
- **Refusals, with status text** rather than a silent return: past the maximum, "`{label}` holds at most `{max}` points" ("Tone curve holds at most 16 points"); below the minimum, "`{label}` needs at least `{min}` points"; removing the first or last point by double-click or Delete, "The end points move but are not removed" (the API is unchanged and may remove them). The minimum is checked first, so a remove on a curve at its minimum point count reports "Tone curve needs at least 2 points" whichever point it names, end points included.
- **The label line.** A curve control that is the only control of a headerless group draws no label line (`CurveControl::label_shown` is false), so the section does not print "Tone curve" twice.

**The point list is closed until opened.** Under the plot a one-line hint, "Click to add a point, or double-click one to remove it", is shown when points can be added and removed (no `fixed_x`, and `points_min != points_max`). Below it a **Points** disclosure row, a button styled like `sub_group_header` with a chevron, "Points" and the right-aligned count (`4 of 16`); the numeric list of input and output fields appears only after the person opens it. The rows keep their delivered layout: X and Y captions and a remove button per row. Each Enter commits one coordinate, validated against the current points, so a typed value that would make the curve decreasing is refused with the kind's text until the neighbouring point is typed first. Open or closed is view state: `CurveUi::points_open` (default closed), keyed by control like the channel switch, shared by the global and masked targets, kept while the window is open and not cleared by a sample refresh or a photo change. Opening sends no request; closing drops that control's uncommitted typed text. The widget reports it as `CurveEditorEvent::Points(bool)`, and its model carries `points_open`, `points_max` and `hint: Option<String>`. The drag's draft bar and the status bar carry the moving point's values, so a closed list hides nothing a gesture needs; an agent posts the same points through `edit.set-curve` either way.

The plot is square and fills the panel's width up to 320 px (`PLOT_MAX_SIDE`), centred in any wider column, so in the 300 px tools panel it spans the content width; it draws its reference diagonal only when the curve is the identity. The histogram drawn behind the plot is the inspector's current one; it is a hint and edits nothing. The band's dot shows a non-neutral layer; a single-group section has no Original or Custom caption.

## API

Generated from the descriptor and listed by `module.list` and `schema.list`: `edit.set-curve {asset_id, luminance?: [[x, y], …], red?, green?, blue?, mask?}`, `edit.reset-curve {asset_id, mask?}`, `query.sample-curve {asset_id, entry_id?, mask?, luminance?, region-…?}`, every field-patch rule (the patch stored as sent, deduplication by request id, no entry for a patch that changes nothing) and `draft.begin` over `set-curve`. `recipe.describe` reports the layer's points as its `values`. The [built-in descriptor snapshot](../engineering/development.md#the-built-in-descriptor-snapshot) changes with registration and is regenerated by its ignored test and reviewed, never hand-merged. UI and API parity is proved by the [field-patch conformance chapter](../engineering/development.md#the-field-patch-conformance-chapter), which discovers every registered field-patch module from its descriptor, so registration alone enrols the module; the suite's `KNOWN` list holds `luxforge.curve` only so that a later descriptor change cannot drop it silently.

## Masks

The effect declares `maskable`, which is the whole of what a module does to inherit masking: the host adds the `mask` target to both actions and the query, places masked curve layers after the global one in mask-list order, blends the masked run against its own input in linear light before the run's clamp, keeps `render.sample` equal to the rendered byte through it, and shows the Masks panel's scope chip on the section. A masked curve is a colour layer, so it does not count toward the masked-spatial cap `MAX_MASKED_SPATIAL_LAYERS` that masked Presence and masked Detail share. What is verified is that a masked curve behaves as the masked Basic layer does: one layer per mask target, two refused by name, a curve layer bound beside the mixer on one mask and listed in placement order, its order kept through `mask.reorder` and `mask.duplicate`, `render.sample` equal to the rendered byte, the drag through a mask target, the scope chip and the coverage overlay reading the curve layer's input (`mask::commands::input_site`); and that the [masking design](masking.md#how-a-mask-reaches-an-effect) lists the curve among the maskable effects. The masked blend itself is effect-independent and already proved by `render/mask_tests.rs`. The masking acceptance chapter's `render.sample` oracle is the owner's own bound stack for the current entry, its in-process preview evaluation rendered on the decoded source, rather than a recipe fetched over JSON: a brush component's strokes come back over JSON as content addresses without their points, so a recipe read that way cannot be rendered outside the owner.

## Presets

`set-curve` is presettable because every field-patch action is (`ModuleRegistry::patch_action`): a settings set may carry `{"set-curve": {"luminance": [[…]]}}`, capture reads the layer's points, apply overwrites them, and the create form offers a Tone curve group. A preset acts on the recipe stack, which is the same for a JPEG and a RAW photo; the curve's RAW rendering is the module's own test. The presets smoke scenario's patch model (`Patches` in `xtask/src/presets_smoke.rs`) holds each field's default as a `Value` and compares canonical values (numbers as `f64`, arrays element-wise), because `develop.xmp`'s curve maps.

Lightroom import maps the composite point curve and the three channel curves:

| Lightroom setting | Luxforge target | Rule |
| --- | --- | --- |
| `ToneCurvePV2012` | `set-curve.luminance` | `Rule::CurveTransfer { action: "set-curve", field: "luminance" }`, a value transfer. Parsed in this order, each refusal with its reason: a list (XMP `rdf:Seq` and lrtemplate pair arrays both arrive as `"x, y"` items), else "not a list of \"x, y\" points"; the count in `2..=16` before any item is parsed, else "has {n} points; Luxforge's tone curve holds at most 16" or "has {n} points; Luxforge's tone curve needs at least 2" ("has 1 point" for one); each item split once at `,`, trimmed and read with `json_number`, else "point {k} is not \"x, y\"" (an odd flat lrtemplate array arrives as bare numbers and is refused here); each value in `0..=255`, else "point {k} is outside 0..255"; `x` strictly increasing, else "point {k}'s input does not increase"; `y` non-decreasing, else "point {k}'s output decreases; Luxforge's tone curve is monotone". The value is `[x / 255, y / 255]` in `f64`, in order, checked with `check_value` against the registry parameter; never decimated, clamped or reordered. An identity list is mapped like any other (the two-point identity transfers as `[[0, 0], [1, 1]]` and resets the curve). Lightroom applies its composite curve to each channel and Luxforge applies it to luminance, so the tonal intent transfers and the colour rendering is Luxforge's own |
| `ToneCurveName2012` | none | Neutral when `ToneCurvePV2012` is in the preset (`Unless::Present("ToneCurvePV2012")`), because it names the points the list carries, and neutral as `Linear`; otherwise unsupported, "names a curve whose points are not in the preset" |
| `ToneCurvePV2012Red`, `Green`, `Blue` | `set-curve.red`, `green`, `blue` | The same transfer; an identity curve is written too, and resets its channel |
| `ParametricShadows`, `Darks`, `Lights`, `Highlights` | `region-shadows`, `region-darks`, `region-lights`, `region-highlights` | The same number |
| `ParametricShadowSplit`, `MidtoneSplit`, `HighlightSplit` | `region-shadow-split`, `region-midtone-split`, `region-highlight-split` | The same number; neutral while all four regions are 0 |
| `CurveRefineSaturation` | none | Unsupported, "Luxforge's tone curve changes no saturation"; neutral at `100` |
| `EnableToneCurve` | panel switch | As delivered: when false, the mapped curve is refused as disabled in the preset. `Rule::CurveTransfer` joins `Rule::Transfer` in the switch-off, legacy-era and unknown-switch arms, so a disabled or legacy curve is refused, never reported neutral |

There is no blanket "no curve" reason. The legacy `ToneCurve` and `ToneCurveName` are refused in an earlier-process preset. The import fixtures `fixtures/presets/curve.xmp`, `curve-17-points.xmp`, `curve-decreasing.lrtemplate` and `curve-disabled.xmp` cover a mapped, an over-long, an inverted and a switched-off curve, and a module-level test proves `set-curve`'s capture, create, apply, export and re-import through the JSON method table.

## History

Each committed drag, add, remove, typed coordinate and reset is one entry with the labels above; undo, redo, a read-only preview and restore return the stack of the entry they name and re-render byte for byte; the stored parameters are the patch as sent (at most sixteen pairs); a preset that includes the curve is one `Preset: <name>` entry. Nothing new is asked of the history model.

## Resource and responsiveness constraints

The existing limits hold unchanged; the unit adds no allocation, queue, timer or subscription. Bounded quantities: sixteen points per curve (the kind's own maximum is thirty-two; sixteen is enough for any tone shape a person draws by hand and keeps the per-pixel search to four comparisons), 257 samples per query answer. Each drag move also asks the owner for a sample query, one in flight and one pending, as delivered.

`editor-latency --control curve --action set-curve --parameter luminance` resolves a curve parameter of a registered, non-developer field-patch action; the setup commits `[[0, 0], [0.5, 0.5], [1, 1]]` so that point 1 is a mid-tone point rather than the white point; the view steps collapse every section above the module and expand it; without `--action` it drags the developer proof's curve, and a number parameter with `--control curve`, or a curve parameter without it, is refused by name.

**Not measured.** No photo-sized figure is recorded or tracked for a point drag: input-to-presented-frame at Fit, the settled histogram, and the unit's own frame cost (the `tone_curve_layer()` row on the Basic rows' crop-fit stack). Its budgets are the [slider budget](../specs/performance.md#provisional-budgets) (16 ms p95, acceptable below 32 ms, at warm 24 MP) and the settled-histogram budget (200 ms p95). A measured miss is reported with its figures and blocks nothing; nothing is added to claim a pass, and a change that would close the miss, such as a cache under [performance rule 14](../engineering/performance-rules.md#rules), is written up as a proposal with its measured trade-offs. Every implementation handoff answers the [performance checklist](../engineering/performance-rules.md#review-checklist).

## Landing beside Detail and Lens

The Tone curve, [Detail](detail.md), and [lens and perspective](lens-and-perspective.md) modules share these contracts:

- **Panel and registry order** (`linked_modules`): Crop, transform, straighten · Presets · (Pixel) · (RAW) · (Look, on a RAW photo) · Basic · **Tone curve** · Detail · Presence · Colour mixer · Lens correction · Perspective · Vignette · Grain · (Controls). The registry array, its doc comment and `the_one_assembly_serves_test_modules_only_in_developer_mode` in `registry/tests.rs` cover this order.
- **Compile context.** `CompileStage` carries actual and full-resolution dimensions and sampling scale through `ToolModule::compile` and `FieldPatch::compile`; the curve ignores stage and scale.
- **The field-patch framework** (`modules/field_patch.rs`) has `Values::curve`, restoration and geometry shapes, and non-presettable actions, covered by framework tests.
- **Generated and registry files**: the descriptor snapshot, the conformance `KNOWN` list, the smoke `SCENARIOS`, the fixture `TABLE` in `xtask/src/fixtures.rs`, and the reference crate's `lib.rs` and `tests/studies/main.rs` hold the curve's entries; the descriptor snapshot is regenerated from the registry.
- **Placement.** Exact JPEG and signed-linear RAW tests combine active Detail, the curve, Lens/Perspective, masks and crop in reference whole frames and point samples, with GPU windows qualified against the reference; the curve keeps order 5 among colour layers.

## Verification and acceptance

1. **Frozen numerics before production.** The reference, study and fixture [above](#reference-study-and-fixture), with every property proved, the candidate comparison (linear, natural cubic and Catmull–Rom against PCHIP for overshoot beyond `[0, 1]`, inversions and the largest slope discontinuity; distinct codes and longest identical run on a 512-pixel 8-bit ramp), the lifted-black noise figures, and this document's numbers filled from what `curve_study_figures` prints.
2. **The shared curve editor.** Widget and desktop tests for click classification, drag slop, the snapping add, selection after add and remove, the refusal texts, the hint, the Points disclosure and its dropped text, and the label rule.
3. **Exactness and bounds.** Production matches the reference within the frozen tolerance on every fixture case directly and through `render` on the byte and RAW linear paths; the neutral payload and the exact identity map keep the identity byte path and share the source buffer; every other admissible curve compiles to one unit; collapsed and subnormal knot spacing compiles to finite coefficients and renders finite and monotone; an over-white linear pixel passes through the unit-slope tail; the descriptor's limits refuse a seventeenth point, a decreasing `y`, a repeated `x` and a coordinate outside `0..=1` by name; the sample query returns 257 samples of the submitted points.
4. **Conformance and placement**, through the JSON method table: the module passes the field-patch conformance suite (discovery, drafts, no-ops, deduplication, resets, one layer per target and per mask, history, undo, redo, restore, sample equal to render on both paths through a straightened crop, an unavailable provider, reopen) in `cargo test` and in release inside `editor-acceptance`; its own chapter, `tone_curve`, proves the curve after Basic and before the mixer in all six touch orders of the three layers with identical bytes, masked curve layers after the global one in mask order, `query.sample-curve` equal to the independent reference at every sample to `1e-12`, and an 8-bit grey ramp, a 2048 × 16 JPEG the chapter writes itself with each code an 8 px column of whole blocks, through an S-curve layer within one code of the quantized reference at every code, with the number of off-by-one codes recorded.
5. **Native M4 rendered evidence** from a background `curve` smoke scenario over the generated `tone-ramp.jpg` (512 × 256: rows 0–127 an encoded grey ramp with code `round(x · 255 / 511)` in column `x`; rows 128–255 four 128-px patches of the four quadrant colours of `fixtures/s0/orientation-1.jpg`). Steps: open (section collapsed, no layer); collapse Basic; expand Tone curve; set three on-diagonal points through the API (a layer that compiles to nothing, identity bytes); drag point 1 to `y` 0.60, 0.65, 0.70 (drafted frames, no commit); release (one entry `Tone curve 3 points`); add `[0.25, 0.25]` (`Tone curve 4 points`); remove point 2 (`Tone curve 3 points`); open Points (no request); add `[0.75, 0.75]` (`Tone curve 4 points`); type an S-curve, outputs `0.2` and `0.8` for points 1 and 2, one coordinate per Enter in an order that stays monotone at every step; reset from the band (`Reset Tone curve`, the same layer id); create a radial mask and drag through it (the scope chip on the Tone curve band). Checks are relative to the neutral frame: no decrease along the ramp row where the neutral row does not decrease; channel spread at most the neutral spread plus one code; rows sampled at least 16 px from the band edge; each patch's mean Oklab hue angle within 1° of the neutral one's wherever no channel reads as clipped; the S-curve lowers the lower half's mean and raises the upper half's; the editor on screen with the histogram behind it; every frame correlated with `asset.state`, the draft and the events log. Double-click-to-remove is proved by the widget tests; the scenario removes through the evidence step.
6. **Presets**: capture, apply, export and re-import of `set-curve`; every Lightroom row and refusal above; the presets smoke passing with the curve mapped.
7. **Masks**: the masking acceptance chapter binds a curve layer and proves listing, placement order, reorder, duplicate and sample equal to render; the panel tests prove the scope chip and the coverage overlay's input for a mask whose only bound layer is a curve.
8. **Documentation** current for demonstrated behaviour only: [feature status](../features.md), the [user guide](../user-guide.md) (a Tone curve section after Basic stating that hue and relative saturation are preserved except that a lifted black mixes the floor grey into the shadows, and that each Enter commits one coordinate; the method list; the import list), the [tool array](develop-workspace.md#tool-array), the [module contract](modules-and-api.md) descriptor paragraphs and registry list, the [presets mapping](presets.md#mapping), the [masking](masking.md#how-a-mask-reaches-an-effect) maskable list, the [architecture](architecture.md) crate and module lists, the [development guide](../engineering/development.md)'s conformance module list, the chapter and the `editor-latency` options, and the [decisions](../decisions.md#ui-components) note that the curve vocabulary has its consumer.

Items 1 to 8 pass on the M4 Mac; the measurements are not recorded ([above](#resource-and-responsiveness-constraints)).

## Limitations

- **Global and pointwise.** Two tones map the same way wherever they are; the curve cannot lift a backlit subject without lifting the sky's equal tones, exactly the [Basic tone limitation](basic-tone.md#limitations).
- **The luminance curve keeps colour.** An S-curve on it does not increase saturation as a per-channel curve would, and a colour cast is the channel curves' work. Hue and relative saturation are preserved when the black is not lifted.
- **A lifted black desaturates.** With `y_0 > 0` the floor grey is added to every channel: the deep shadows move toward grey, and a saturated mid-tone shifts by a few codes against the plain ratio (the study renders `(0.2, 0.05, 0.02)` under `lifted-black` to codes 146/79/55, against 149/78/49 under the plain ratio). This is the matte look, and it is what keeps shadow noise from turning into coloured speckle.
- **Steep segments.** A segment steeper than a slope of 64 is held to the backward tolerance, not the forward one; the desktop's drag clamp can place two points `4 · f64::EPSILON` apart, and such a curve renders as a step.
- **Monotone only.** The host refuses a decreasing `y`, so solarization and other inversions are not expressible; a flat segment is expressible and discards the tones it covers.
- **Bounded by the points.** Sixteen points; a Lightroom curve with more is refused at import rather than decimated.

## Decided

- **Reconstruction below black.** The curve unit uses the floor-subtracted ratio, `rgb_out = L_floor + rgb · (L_out − L_floor) / L` with `L_floor = decode(C(0))`, and the additive near-black rule `rgb_out = rgb + (L_out − L)` below `|L| < 1e-6`; it is identical to the frozen rule when `C(0) = 0`. Basic's Blacks uses the same reconstruction ([Basic tone](basic-tone.md#luminance-ratio-and-gamut-policy)).

## Proposals with recorded defaults

Recommendations for the owner, recorded as proposals until decided. The module is implemented on the defaults.

| Question | Default the module runs on | Alternatives |
| --- | --- | --- |
| What the composite channel acts on | Encoded luminance with the reconstruction above: hue-preserving where the black is not lifted, one axis shared with the histogram, the frozen Basic vocabulary reused | Lightroom's per-channel composite, which applies one curve to R, G and B and so saturates on an S-curve; or both, as two channels of the one control |
| Channels | One, `luminance` | Red, Green and Blue curves as further channels of the same control, evaluated after the composite one, under their own study and per-channel arithmetic |
| Order in the colour run | `5`: after Basic, before the mixer | After the mixer (order above 10) |
| Section place | After Basic and Presence, before Detail, collapsed | After the mixer |
| Endpoints | Free: `x` and `y` of every point move, with the curve held flat inside `[0, 1]` beyond the span | Endpoints fixed at `x = 0` and `x = 1` with only their `y` movable, which needs a validation hook the field-patch framework does not have |
| Behaviour past white and below black | The unit-slope tail | Flat (collapses over-white values) or tangent (amplifies them) |
| Point limit | 16 | The kind's maximum, 32 |
| Neutrality | The framework rule (points equal the default), with the exact identity map compiled to nothing | A geometric rule (any identity map is neutral), which makes a point added on the diagonal a no-op that vanishes |
| Lightroom `ToneCurvePV2012` | Transferred onto the luminance curve as a value, refused above sixteen points or when not monotone | Refused outright as a different rendering |
| A Lightroom identity `ToneCurvePV2012` | Mapped: transferred as written, so it resets the curve, as every mapped control transfers its neutral value | Neutral, reported among the settings Luxforge has no tool for |
| Interpolant | Open PCHIP with harmonic-mean slopes and secant end slopes | Linear (creases), a free cubic spline (overshoots), or PCHIP with three-point end slopes |
| Where a desktop click adds a point | Within 4 px of the drawn curve, at the nearest sample `x = k / 256` with the sample's `y`; otherwise at the pointer, `y` clamped between the neighbours | Always at the pointer |
| Removing an end point from the desktop | Refused with "The end points move but are not removed"; the API may remove it | Allowed, which flattens every tone below (or above) the next point |
| Point-list layout | The delivered rows (X and Y captions, a remove button per row) with only the hint and the Points disclosure added; a square plot filling the panel's width up to 320 px, centred beyond it | A fixed 200 × 200 px plot; the board's dashed reference diagonal, `# Input Output` header and rows without remove buttons |

## References

- Repository contracts: [modules and API](modules-and-api.md), [UI components](ui-components.md), [Basic and histogram](basic-and-histogram.md), [Basic tone](basic-tone.md), [mixer study](mixer-study.md) (the frozen PCHIP construction), [masking](masking.md), [presets](presets.md), [Develop workspace](develop-workspace.md), [Detail](detail.md), [lens and perspective](lens-and-perspective.md), [architecture](architecture.md), [performance rules](../engineering/performance-rules.md), [development](../engineering/development.md).
- Local research, context only: [Lightroom tone and colour](../research/lightroom/tone-and-color-tools.md#contrast-and-curves) (a point curve's interpolation matters; per-channel curves shift hue), [Lightroom presets](../research/lightroom/presets.md) (`ToneCurvePV2012` as an `rdf:Seq` of `"x, y"` items on a 0–255 scale), [darktable tone and colour](../research/darktable/tone-and-color-tools.md).
- F. N. Fritsch and R. E. Carlson, "Monotone Piecewise Cubic Interpolation", SIAM J. Numer. Anal. 17(2), 1980; F. N. Fritsch and J. Butland, "A method for constructing local monotone piecewise cubic interpolants", SIAM J. Sci. Stat. Comput. 5(2), 1984.
