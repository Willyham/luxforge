# Defringe

Status: implemented on the reference renderer and the GPU. Its strength and reach are not measured against Lightroom, and its M4 qualification is open.

**Purple** and **Green** in the **Defringe** group, which [Detail](detail.md) declares and the [Lens correction](lens-and-perspective.md) section draws (`purple-fringe` and `green-fringe` of `edit.set-detail`, each 0 to 20, default 0) fade the coloured lines a lens leaves beside strong edges, such as purple along branches against a bright sky. The range is Lightroom's Defringe amount's. Detail is maskable, so a mask can defringe a part of the picture alone.

Each colour has a range of hues, **from** and **to** (`purple-fringe-from` and `-to`, 0 to 100, default 30 and 70; `green-fringe-from` and `-to`, default 40 and 60), on Lightroom's numbers and with its defaults. The panel draws each pair as one band with two handles over the hues, **Purple hues** and **Green hues**. Purple's scale runs from blue to pink and green's from orange to blue. The two ends may be in either order, and matter only while the colour's amount is above zero. Lightroom presets bring their ranges.

## Processing

Defringe follows [lateral fringe removal](lateral-fringes.md) in Detail, before noise reduction and sharpening, so neither spreads nor sharpens a fringe. For a pixel's Oklab `(L, a, b)` with hue `h`:

```text
range  = max L - min L over the 7 x 7 window       edge-clamped; 3 pixels each way at full resolution
edge   = smoothstep((range - 0.10) / 0.20)
mid_c  = at50_c + ((from_c + to_c) / 2 - 50) * step_c       at50 305° and 145°, step 1° and 2°
half_c = |to_c - from_c| / 2 * step_c + 5°                  25° for both at the defaults
near_c = smoothstep((cos(h - mid_c) - cos(half_c + 20°)) / (cos half_c - cos(half_c + 20°)))
share  = edge * min 1, sum over c of (1 - (1 - amount_c / 20)²) * near_c
a, b   = (1 - share) * (a, b)
```

Lightness never changes, and colour with no strong edge within reach is untouched, so a purple flower or a lawn keeps its colour inside its outline. A proxy's reach is `ceil(3 * scale)`, at least one pixel.

A colour drawn finely against a bright or dark background can lose saturation, as with Lightroom's: grass blades against a white sky at a high Green. Use the least amount that clears the fringe, or a mask.

The unit is compiled only while a slider is above zero, on the GPU as well, so the other Detail sliders' drags carry none of its passes. The reference is `luxforge_reference::detail::defringe`.

## Outstanding

- The fringe picker, which sets a colour's amount and range from a click on a fringe
- How Lightroom's hue numbers map to colours is not published; the scales here are chosen so its defaults cover the usual purple and green fringes
- Fitting to Lightroom from the owner's exports, M4 qualification and the corpus gate
