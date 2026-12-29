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

## Presets

A black-and-white preset imports: `ConvertToGrayscale` and the eight `GrayMixer*` values ([mapping](presets.md#mapping)). A preset holding `ConvertToGrayscale` false turns black and white off, because a named field at its neutral value resets it. A preset's Amount scales the mix and keeps the switch as the preset holds it, except at 0.

## Outstanding

- An automatic mix, as Lightroom's Auto gives
- Fitting the mix's strength to Lightroom's from the owner's exports
- M4 qualification and the corpus gate
