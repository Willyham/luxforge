# Lateral colour fringes

Status: implemented on the reference renderer and the GPU. Its M4 qualification is open, and it is not compared with Lightroom's.

A lens focuses red and blue at slightly different sizes from green, so edges toward the corners carry a red-cyan or blue-yellow line, one to four pixels wide on the RAW photographs measured. The **Colour fringes** group, which [Detail](detail.md) declares and the [Lens correction](lens-and-perspective.md) section draws, puts the planes back on one another, as Lightroom's Remove Chromatic Aberration does. It moves colour to where it belongs, where [Defringe](defringe.md) fades the colour that remains; the two work together.

## Controls and commands

- **Auto**, in the group's header, measures the fringes and sets the four sliders in one undoable entry. `edit.auto-colour-fringes {asset_id, mutation}` is an [analysis action](modules-and-api.md#analysis-actions) and `query.auto-colour-fringes {asset_id, entry_id?}` answers the same values without committing.
- **Red–cyan** and **Blue–yellow** (`red-shift`, `blue-shift` of `edit.set-detail`, −30 to 30, default 0) say how far that plane lies outward of green at the corners, in ten-thousandths of half the diagonal: 10 is 3.6 pixels at 24 MP. The picture is corrected by that much inward.
- **Red–cyan curve** and **Blue–yellow curve** (`red-shift-curve`, `blue-shift-curve`, the same range) bend the shift between the centre and the corners, which stay put.

A photograph without fringes gets 0. One with too little fine detail to measure is refused with the reason `too-little-detail`. The values belong to the lens at one focal length and aperture, so Auto, in a preset or pasted, is measured again on each photo. Lightroom's `AutoLateralCA` imports as Auto.

## Correction

For a pixel at `p`, with `ρ` its distance from the picture's centre `c` in half-diagonals, `s` the shift and `k` the curve:

```text
q   = c + (p - c) (1 + 10⁻⁴ (s + k (ρ² - 1)))
out = Catmull-Rom of the plane at q          16 samples, edge-clamped
```

Green is untouched, and so is a plane whose shift and curve are zero. It is Detail's first unit, so noise reduction and sharpening see planes that agree. The unit is compiled only while a value is not zero. On the GPU one pass holds the change of red and blue. The reference is `luxforge_reference::detail::lateral`.

The planes are linear sRGB, after the camera's matrix has mixed the sensor's. An edge's first-order displacement survives the mix, which is what the measurement reads and the correction undoes.

## Measurement

The query reads the stage Detail receives, at full resolution off the catalog owner, one band at a time, and keeps eight numbers for each 128-pixel block ([`BlockMeasure`](../../crates/luxforge-core/src/tiles/region.rs)). It reads nothing the sliders set, so pressing Auto twice changes nothing.

1. A block takes part if it has an edge, lies at least 0.12 half-diagonals from the centre and is not clipped. Each plane's detail is the square root of its light, smoothed over 3 pixels, less a wide smoothing.
2. Red's and blue's detail are fitted as green's, moved along the radius and scaled. A fit that leaves the two unalike, or an edge that runs along the radius, answers nothing.
3. The curve above is fitted through the blocks' shifts, each weighed by the slope it was read from, and refitted with outliers discounted. At least 12 blocks are needed, and the curve is kept straight unless they span the radius.
4. A shift nowhere past 0.15 pixels is no fringe.

## Outstanding

- A crop made in the camera, or a shifted lens, whose optical centre is not the picture's
- Correction in the sensor's own colours, before the matrix
- M4 qualification and the corpus gate
