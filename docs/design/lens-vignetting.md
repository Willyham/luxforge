# Lens vignetting

Status: implemented on the reference renderer and the GPU. Its strength is not fitted to Lightroom, and its M4 qualification is open.

Lenses pass less light to the corners than to the centre, most of all wide open. Two sliders in the **Lens vignetting** group, which [Detail](detail.md) declares and the [Lens correction](lens-and-perspective.md) section draws, give it back: **Vignetting** (`vignetting` of `edit.set-detail`, −100 to 100, default 0) and **Vignetting midpoint** (`vignetting-midpoint`, 0 to 100, default 50). They stand for the Vignetting sliders of Lightroom's Lens Corrections. The [Vignette](presence-mixer-vignette.md) section is the creative one: it follows the crop, and this one stays with the lens.

## Processing

For a pixel `ρ` half-diagonals from the picture's centre, before any crop:

```text
gain = 2 ^ (2 · vignetting / 100 · ρ ^ p)       p = 3 · 2 ^ ((midpoint - 50) / 50)
```

All three linear channels take the gain, so colour does not change. At 100 the corner gains two stops. A low midpoint reaches toward the centre and a high one keeps to the corners. It runs after [lateral fringe removal](lateral-fringes.md) and before defringe, noise reduction and sharpening, and is compiled only while Vignetting is not 0. On the GPU it is a gain at the pixel and runs no pass.

Lightroom's `VignetteAmount` and `VignetteMidpoint` import as the same numbers.

## Outstanding

- Correction from the lens's profile: the pinned Lensfun subset holds distortion only
- Measuring it from the photograph
- Fitting to Lightroom, M4 qualification and the corpus gate
