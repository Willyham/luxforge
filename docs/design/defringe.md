# Defringe

Status: implemented on the reference renderer and the GPU. Its strength and reach are not measured against Lightroom, and its M4 qualification is open.

Two sliders in [Detail](detail.md)'s **Defringe** group, **Purple** and **Green** (`purple-fringe` and `green-fringe` of `edit.set-detail`, each 0 to 20, default 0), fade the coloured lines a lens leaves beside strong edges, such as purple along branches against a bright sky. The range is Lightroom's Defringe amount's. Detail is maskable, so a mask can defringe a part of the picture alone.

## Processing

Defringe is Detail's first unit, before noise reduction and sharpening, so neither spreads nor sharpens a fringe. For a pixel's Oklab `(L, a, b)` with hue `h`:

```text
range  = max L - min L over the 7 x 7 window       edge-clamped; 3 pixels each way at full resolution
edge   = smoothstep((range - 0.10) / 0.20)
near_c = smoothstep((cos(h - centre_c) - cos 45°) / (cos 25° - cos 45°))   centres 305° and 145°
share  = edge * sum over c of (1 - (1 - amount_c / 20)²) * near_c
a, b   = (1 - share) * (a, b)
```

Lightness never changes, and colour with no strong edge within reach is untouched, so a purple flower or a lawn keeps its colour inside its outline. A proxy's reach is `ceil(3 * scale)`, at least one pixel.

A colour drawn finely against a bright or dark background can lose saturation, as with Lightroom's: grass blades against a white sky at a high Green. Use the least amount that clears the fringe, or a mask.

The unit is compiled only while a slider is above zero, on the GPU as well, so the other Detail sliders' drags carry none of its passes. The reference is `luxforge_reference::detail::defringe`.

## Outstanding

- Lateral chromatic aberration (Lightroom's Remove Chromatic Aberration): a rescale of the red and blue planes about the optical centre, from the lens profile or measured from the picture
- Hue range sliders and the fringe picker; importing a preset's hue ranges
- Fitting to Lightroom from the owner's exports, M4 qualification and the corpus gate
