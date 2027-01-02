# Lens blur

Status: implemented. The model has been run on Linux. The owner tried it on their Mac with 0.4.0 and reports that it works well; that is a hands-on try, not a measured check. It has not been run on Windows.

Lens blur fakes a shallow depth of field: a depth model on this computer estimates how far everything in the photo is, and what lies away from the chosen focus is blurred as a wide aperture would.

## Behaviour

- A **Lens blur** section in Develop holds one button, **Add lens blur**, which runs the depth model once for the photo and applies the result: a [one-step task control](module-capabilities.md#desktop). The first use asks to download the model (99 MB, Apache-2.0) through the host's consent and progress flow, as every task does; Settings › Models removes it. The photo stays on the computer.
- **Amount** (0 to 100, 50 when depth is first applied) sets the largest blur. **Focus** (0 far to 100 near) is the distance that stays sharp and **Focus range** (0 to 100, first 10) is how deep the sharp band is. The three take the button's place once the photo has its depth.
- Focus 50 is the subject: the median depth of the middle third of the frame, which the map holds at one half. A subject elsewhere is reached by moving Focus or with **Pick focus**: a click on the photo runs `query.lens-blur-focus`, which answers the map's nearness there, and sets Focus to it.
- The section's reset takes the blur off. Every change is one history entry.
- The depth belongs to one photo, so presets, copy and paste do not carry the layer.

## Module and storage

The module is `luxforge.lensblur`. It owns its model resource, its `local-runtime` capability, `task.find-depth`, `query.lens-blur-focus` and one unmasked restoration layer of effect `luxforge.lensblur.depth`, ordered after Detail, so sharpening is blurred with the rest and the blur acts on scene-linear light before tone. The payload is `{depth, amount, focus, range}`, or `{}`.

The depth map is a derived artifact, kind `depth-map`: a little-endian `u16` for each cell, 0 far and 65535 near, at the model's output size, at most 1036 on its long side. The model's inverse depth is scaled to 0 to 1 over the photo, then stretched each side of the subject so that the subject is at one half, by at most 1.25 times on a side, so neither side of a subject near an end is blown up. It lives in content space, so crop and geometry do not touch it.

The model is Depth Anything V2 Small, pinned by revision, length and SHA-256 at `onnx-community/depth-anything-v2-small`. V3 Small was tried: its edges are softer and it puts the sky at mixed depths. The input is the repair stage's output as sRGB, reduced to at most 1024 pixels on its long side and brought to a short side of 518 (a long side of at most 1036), each side a multiple of 14, normalized by the ImageNet mean and deviation; the output is inverse depth. It runs on the processor on every system, about a second a photo, because the Core ML runtime's copy of a model has one input size and this input follows the photo's shape.

## Rendering

For a stage whose diagonal is `g` pixels, whatever its scale:

```text
R      = min(amount/100 * 0.015 * g, 350)               the largest radius, in pixels; under 0.3 no blur
d(p)   = the depth map, bilinear at p
r(p)   = R * clamp(2 * max(|d(p) - focus| - range/2, 0), 0, 1)
S      = the least power of two with R / S <= 14;  F = max(1, S / 4)
```

Two levels gather over block means of the colour and depth, `F` with radii capped at 6 blocks and `S` uncapped (skipped when `S = F`). For cell `i` and each cell `j` within the level's reach at distance `q`:

```text
n_ij   = clamp(20 (d_j - d_i), 0, 1)                    j is nearer than i
e_ij   = n_ij r_j + (1 - n_ij) min(r_i, r_j)            a farther cell cannot spill over a nearer sharp one
w_ij   = clamp(e_ij + 0.5 - q, 0, 1) / max(r_j, 0.5)^2
blur_i = sum w_ij colour_j / sum w_ij
E_i    = max(r_i, max over j of n_ij clamp(r_j + 0.5 - q, 0, 1) min(r_j, 3))
```

A pixel is its own colour, blended to the fine level by `smoothstep((E_F - 0.3) / F)` and then to the coarse one by `smoothstep((E_S - 2.5 F) / (3.5 F))`, both levels upsampled bilinearly and `E` in pixels.

Blocks sit on the stage's own grid, so tiles agree. The halo is `(ceil(R / S) + 2) S`, or the fine level's when larger, at most 512. The CPU unit is held to an `f64` reference in `luxforge-reference` and the GPU program to the declared tolerance; the depth map reaches the GPU as the unit's storage block.

## Limits

The estimate misses fine structure such as hair, wire and spokes, and glass and mirrors take the depth of what they show. Highlights a JPEG clipped do not bloom as a lens's would. Bokeh shapes, a highlight boost, painting the depth and masks are outside the first version.
