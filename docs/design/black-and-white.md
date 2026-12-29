# Black and white

Status: implemented on the reference renderer and the GPU, verified on Linux. Its strength is not measured against Lightroom, and its M4 qualification is open.

Black and white is a stage of the [colour mixer](presence-mixer-vignette.md#colour-mixer-one-pointwise-unit)'s one layer, in the HSL stage's place and before [grading](colour-grading.md), so a grade tones the greys. It adds nine fields to `edit.set-mixer`: the switch `black-and-white` (default `false`) and `red-grey`, `orange-grey`, `yellow-grey`, `green-grey`, `aqua-grey`, `blue-grey`, `purple-grey` and `magenta-grey`, each −100 to 100, default 0. The mixer is maskable, so a mask can hold its own conversion.

## Processing

With the switch on, for a pixel's Oklab `(L, a, b)`:

```text
ramp  = smoothstep(C / 0.08)                C the Oklab chroma
m     = ramp * 1.5 * sum(w_i * mix_i / 100) w_i the mixer's two hue weights
L_out = L ^ (2 ^ -m)                        the mixer's luminance response, exact at 0 and 1
a_out = b_out = 0                           three bit-identical channels
```

- The hue weights, centres and response are the [mixer study](mixer-study.md)'s.
- The ramp is four times as wide as HSL's (0.02). A grey picture shows a tone step that colour hides, so a pale sky fading to white, or colour noise around a grey, must not cross the whole ramp within a few codes.
- The gain of 1.5 lets Blue at −100 take a blue sky near the black a red filter gives.
- The HSL fields are kept and not read while the switch is on, as Lightroom's are. The mix is kept and not read while it is off.

The reference is `luxforge_reference::mixer::monochrome`; production is held to it at every code of a colour-rich image on the byte and RAW linear paths, and the GPU program to the pointwise limits.

## Auto

**Auto mix**, under the sliders, converts the photograph and sets the eight sliders so that colours that differ stay apart as greys. `edit.auto-black-and-white {asset_id, mutation}` is an [analysis action](modules-and-api.md#analysis-actions) and `query.auto-black-and-white {asset_id, entry_id?}` answers the mix without committing. It works on the whole photograph's layer, not a mask's.

The query reads the stage the mixer receives, reduced by block means to at most 256 on its long side. Each place is paired with one nearby and one at random, and each pair asks for a difference in grey of `ΔL + 0.5 Δa + 0.87 Δb`: their difference in lightness, and the warmer place lighter by its difference in colour. That is what a yellow or orange filter on the lens does, so a blue sky darkens behind its clouds and skin and brick lift. The mix's effect on a grey is linear in its sliders to first order, so the best mix is one 8 × 8 least-squares solve, with a cost on each slider and on moving the picture's mean lightness. Sliders are held to ±60. A colour the picture does not hold stays at 0, and a picture without colour gets a mix of zeros.

## Drag on photo

The tab holds the mixer's [drag on photo](presence-mixer-vignette.md#drag-on-photo), which moves the mix slider of the colour under the press.

## Presets

A black-and-white preset imports: `ConvertToGrayscale` and the eight `GrayMixer*` values ([mapping](presets.md#mapping)). A preset holding `ConvertToGrayscale` false turns black and white off, because a named field at its neutral value resets it. A preset's Amount scales the mix and keeps the switch as the preset holds it, except at 0.

## Outstanding

- Comparing Auto's mix with Lightroom's
- Fitting the mix's strength to Lightroom's from the owner's exports
- M4 qualification and the corpus gate
