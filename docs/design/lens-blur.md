# Lens blur

Status: design; not implemented.

Lens blur fakes a shallow depth of field: a depth model on this computer estimates how far everything in the photo is, and what lies away from the chosen focus is blurred as a wide aperture would.

## Behaviour

- A **Lens blur** section in Develop holds **Find depth**, which runs the depth model once for the photo and applies the result. The first use asks to download the model (99 MB, Apache-2.0) through the host's consent and progress flow, as every task does. The photo stays on the computer.
- **Amount** (0 to 100, default 50 once depth is found) sets the largest blur. **Focus** (0 far to 100 near) is the distance that stays sharp and **Range** (0 to 100, default 8) is how deep the sharp band is. Finding depth sets Focus to the median depth of the middle of the frame. A pick on the photo that sets Focus comes after the first version.
- The section's reset takes the blur off. Every change is one history entry.
- The depth belongs to one photo, so presets, copy and paste do not carry the layer.

## Module and storage

The module is `luxforge.lens-blur`. It owns its model resource, its `local-runtime` capability, `task.find-depth` and one unmasked restoration layer of effect `luxforge.lens-blur.depth`, ordered after Detail, so sharpening is blurred with the rest and the blur acts on scene-linear light before tone. The payload is `{depth, amount, focus, range}`, or `{}`.

The depth map is a derived artifact, kind `depth-map`: width, height and a `u8`-pair (`u16`, little-endian) value per cell, 0 the farthest and 65535 the nearest cell of the photo, in inverse depth. Its long side is at most 1024. It lives in content space, so crop and geometry do not touch it.

The model is Depth Anything V2 Small, pinned by revision, length and SHA-256 at `onnx-community/depth-anything-v2-small`. V3 Small was tried: its edges are softer and it puts the sky at mixed depths. The input is the repair stage's output as sRGB, short side 518, each side a multiple of 14, normalized by the ImageNet mean and deviation; the output is inverse depth.

## Rendering

For a stage whose full-resolution diagonal is `g` pixels, at sampling scale `z`:

```text
R      = amount/100 * 0.015 * g * z                     the largest radius, in pixels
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

Blocks sit on the stage's own grid, so tiles agree. The halo is `ceil(R) + 3 S`, at most 512. The CPU unit is held to an `f64` reference in `luxforge-reference` and the GPU program to the declared tolerance; the depth map reaches the GPU as the operation's block.

## Limits

The estimate misses fine structure such as hair, wire and spokes, and glass and mirrors take the depth of what they show. Highlights a JPEG clipped do not bloom as a lens's would. Bokeh shapes, a highlight boost, painting the depth and masks are outside the first version.
