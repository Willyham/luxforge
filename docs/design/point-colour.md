# Point colour

Status: implemented on the reference renderer and the GPU. Its strengths and ranges are not fitted to Lightroom, and its M4 qualification is open.

Pick a colour in the photograph and shift that colour alone: one red coat, one stretch of sea. The [Colour mixer](presence-mixer-vignette.md)'s eight ranges are fixed hues; a point sits on the colour you picked, in hue, chroma and lightness together.

## Behaviour

- **Point colour** (`luxforge.point`) is a collapsed section after the Colour mixer, with four points as tabs. Each has **Hue**, **Saturation** and **Luminance** (−100 to 100), **Range** (0 to 100, default 50) and the colour it holds, as Oklab hue, chroma and lightness. The panel draws that colour on the point's tab in place of the three numbers, which stay fields of the API.
- **Pick colour**, above the tabs, arms a pick on the photograph. A click reads the mean of 5 by 5 pixels as the section's layer receives them and fills the first point that shifts nothing, so a wrong pick is replaced by the next one, and shows that point's tab. It refuses a place too grey to have a hue, and a pick while all four points shift a colour.
- Until a pick, the points hold a common orange, green, blue and red, so their sliders already do something. A point's reset returns it there and clears its shifts.
- The section works inside masks.

`edit.set-point-colour` and `edit.reset-point-colour` are the ordinary field-patch actions, with fields `point-1-hue` to `point-4-colour-lightness`. `query.point-colour-sample {asset_id, x, y}` is the pick: it returns the three colour fields of the point it would fill and commits nothing.

## Processing

One colour unit after the Colour mixer. For a pixel with Oklab lightness `L`, chroma `C` and hue `h`, and a point at `(L0, C0, h0)`:

```text
s = 4 ^ ((range - 50) / 50)
d = | (L - L0) / 0.5 s,  (C - C0) / (0.08 + 0.8 C0) s,  (h - h0) / 30° s |
w = smoothstep(C / 0.02) · smoothstep(1.25 (1 - d))
```

`w` is 1 within a fifth of the point's reach and falls smoothly to 0 at its edge. The points' shares add up, all measured on the pixel as it arrives:

```text
h' = h + 60° · Σ w · hue / 100
C' = C · max(0, 1 + Σ w · saturation / 100)
L' = L ^ (2 ^ (-Σ w · luminance / 100))
```

A pixel no point reaches keeps its exact value.

## Outstanding

- Importing Lightroom's `PointColors`
- A swatch of the colour each point holds
- Showing what a point reaches on the photograph
- Fitting to Lightroom and M4 qualification
