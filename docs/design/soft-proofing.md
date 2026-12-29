# Soft proofing

A soft proof shows the open photograph as a printer or a press will print it. It changes what the canvas draws and nothing else: no edit, history entry, sample or export.

## Behaviour

- **Export menu › Soft proof › Proof with a printer profile…**, and the command palette, choose an ICC profile (`.icc` or `.icm`): the one a print shop or a paper's maker supplies. The canvas is drawn as that print at once, edits included as they are made, and the status bar names the profile.
- **Show paper and ink** also shows the paper's white and the ink's black, which look dull beside a white interface and are what the print reflects. Without it, white and black are the screen's, as the eye adapts to a print seen alone.
- **Stop soft proof** draws the photograph again. A proof lasts until then or until Luxforge closes.
- The histogram and the clipping overlays describe the picture drawn, so they follow the proof. The pixel readout and the pickers read the photograph.
- Filmstrip and grid pictures are never proofed.

`proof.set {path?, paper?}` and `proof.clear` do the same for the client that calls them. Its session's `proof` is `null` or `{name, paper}`. The file is read off the catalog owner and is not kept.

## Profiles

RGB and CMYK profiles of a printer, a press, a screen or a colour space, of up to 16 MiB, that convert both to and from the device. A profile of anything else, or without both conversions, is refused with the reason and leaves the proof as it was.

## Colour

A profile is read once into two 33-point colour tables over sRGB codes, one without and one with paper and ink (`luxforge_core`'s `proof.rs`). For a linear sRGB colour `x`:

1. Black point compensation: `x' = b + (1 - b) x`, where `b` is the luminance of the profile's darkest print of black, relative to its paper.
2. `p`: `x'` converted to the profile and back to sRGB, both by relative colorimetric intent.
3. Without paper and ink, `(p - b) / (1 - b)`. With them, `p` under the paper's white: in XYZ, times the profile's media white over D50.

Both ends of the compensation are taken as neutral, which makes it one factor for every channel. The table is the last colour unit of the stack (`Recipe::proof`), after the vignette and grain, looked up as a [creative profile](creative-profiles.md) is, so the reference renderer and the GPU draw it alike. A preview's identity includes the proof, so its frame and histogram are never taken for the photograph's own.

## Limits

- The canvas is sRGB: a print's colours outside it, mostly strong cyans, are shown at sRGB's edge, and a photograph's colours outside sRGB are proofed from that edge.
- There is no gamut warning, and no choice of perceptual intent.
- Exporting in the printer's own space is not offered. Export in Adobe RGB or sRGB and let the shop convert.
