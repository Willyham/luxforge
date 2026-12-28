# Detail numerical study

Status: independent numerical reference frozen; **quality qualification is incomplete**. The broad correlated-chroma, proposed proxy p99 and literal noisy-ramp neighbour-jump gates fail. These failures are not passing evidence.

The independent `f64` equations live in `crates/luxforge-reference/src/detail.rs`. This crate imports no production crate. `tests/studies/detail.rs` generates and reloads the 40 deterministic specifications and complete reference outputs in `fixtures/detail/cases.json`, and recomputes all 116 rows of `measurements.json`. The production implementation is checked against those outputs rather than used to generate them. The measurement report retains its failing rows: the two rejected three-level chroma controls and the four-level sigma-16, proxy p99 and noisy-ramp gates.

## Frozen equations and mappings

The eight fields are sharpening 0–150, radius 0.5–3.0 px (Gaussian sigma, default 1), sharpen-detail 0–100 (default 25), sharpen-masking 0–100 (default 0), luminance 0–100 (default 0), luminance-detail 0–100 (default 50), colour 0–100 (default 0) and colour-detail 0–100 (default 50). All three strengths default to zero. Ancillary fields remain stored and editable at zero strength.

Each unit converts signed linear sRGB to the project's Oklab, retaining extended values. Every separable smoothing pass uses `center + Σ weight * (sample − center)`, excluding the center tap. B3 taps occur in order −2, −1, +1, +2. Gaussian taps occur in ascending coordinate order excluding zero. Constants are therefore exact. A zero accumulated Lab delta returns the original RGB without conversion back. Otherwise, when both reconstructed opponent channels have absolute value at most `1e-6`, all channels equal `L³`; other values use the published Oklab inverse. No intermediate RAW clipping or gamut clamp occurs.

Noise reduction uses three luminance and **four chroma** undecimated B3 levels with spacings 1, 2, 4 and 8. The fourth level affects chroma only. A level's threshold is

```text
T_L = 0.04 * (luminance/100)^1.2 * [1, 0.40, 0.17]        * tone(L)
T_C = 0.03 * (colour/100)^0.8    * [1, 0.80, 0.50, 0.22]  * tone(L)
tone(L) = clamp((0.5 / L)^0.5, 0.7, 3.0)                    3.0 where L <= 0
```

The level factors are a photograph's noise, not white noise's (0.89, 0.20, 0.09, 0.04): demosaicing leaves luminance grain about two pixels across and colour blotches several pixels across, which factors for white noise leave standing. They are measured on flat areas of the owner's high-ISO RAW files. `L` is the first level's smoothed lightness at the pixel: noise is stronger where a photograph is darker, and one threshold for the whole frame either leaves the shadows grainy or smears the light. The strengths are fitted between Lightroom's exports of photographs, which are gentler, and what the high-ISO files need. The fixed moderate settings are luminance 40, colour 40, sharpening 50 and radius 1, with ancillary defaults.

Protection uses a direct 3×3 box mean of the band's squared lightness, or the chroma vector's squared magnitude. `π = energy/(energy+(3T)²)` and `T_eff = T*(1−detail/100*π)`. The share `T_eff²/(energy+T_eff²)` of the scalar or whole chroma vector is taken off, so the energy around a pixel decides and not the pixel's own value: a non-negative garrote of each pixel's magnitude, tried first, kept noise's stray peaks as isolated specks, which sharpening then brought out. Zero energy contributes zero delta. The sum of shrinkage deltas is added to the original Lab rather than reconstructed from separately rounded bands.

Sharpening smooths lightness with a sampled normalized Gaussian of sigma radius and support `ceil(3*radius)`. The residual is `L−blur`; coring is `r*r²/(r²+θ²)`, with `θ=0.01*(1−sharpen-detail/100)²`. The guide is a Gaussian of sigma 1, with central differences in both axes. Masking is 1 at zero and otherwise `E²/(E²+(sharpen-masking/100*0.05)²)`. The change is

```text
gain  = 3.6 * (sharpening/100)^1.1
delta = 0.11 * tanh(gain * cored * mask / 0.11)
```

The gain is fitted to Lightroom's exports of photographs at Amount 40, 80 and 150, and the limit to their edges. The limit is one distance for every pixel. A limit on the range of the 3×3 neighbours, tried first, stopped fine texture at about Amount 40 whatever the slider said, because the extremes of a texture are its own pixels.

## Support, sampled kernels and resources

True image edges clamp; tile, region and crop cuts require the full support. Exact denoise support is 31 px with four chroma levels (15 px for three). Exact sharpening support is `max(ceil(3*radius),4)`, at most 9 px. The full-resolution denoise/sharpen caps are 32/16 px, and the full-resolution operation cap is 48 px.

At a sampled scale `(sx,sy)`, each denoise level uses a Gaussian per axis with `sigma=h*s`, radius `max(1,ceil(3*sigma))`, normalized in f64 and then cast in production. No level is floored or skipped; underflowing noncentral weights yields identity. Exact scale 1 uses B3. Thresholds stay fixed. Protection stays 3×3. Sharpen blur sigma is radius times scale; guide sigma is scale and the central-difference radius remains at least one pixel. Denoise halo is the larger per-axis sum of the level radii plus one; sharpen halo is the larger of blur radius and guide radius plus one. Four-level sampled denoise can reach **46 px near scale 1**, so its sampled cap is 46 and the evaluated operation cap is 62; the full-resolution cap is not a proxy clamp.

Scratch is checked before allocation: denoise `14*4*w*h` bytes (Lab 3, coarse 3, next 3, separable temporary 1, delta 3, tone 1), sharpen `6*4*w*h` bytes (Lab 3, temporary 1, blur 1, guide 1). The direct 3×3 energy calculation uses scalar accumulators. Scratch is the maximum of the units, not the sum. No full-frame Lab image is required in production. Units declare support once from their compile context; evaluating a cut cannot change it. The host passes its cancellation token to each unit; Detail checks every wavelet level and every row of each separable, conversion and reconstruction pass. A cancelled unit returns no tile output, and the host releases its reservation.

The production tolerance is `1e-5 + 1e-5*|reference|` in linear light and at most one terminal output code at a quantization boundary. The rounded f32 Oklab round trip alone can differ by 2.6e-6 in gamut and 1.1e-5 for extended values, so 1e-6 would be below the conversion floor. Constants, copy-if-unchanged, point/full, region/full and serial/pool equality are exact requirements.

## Gate dispositions

Measurements are synthetic, not photographic guarantees. The flat-patch probes use 256×256 levels 0.01, 0.05, 0.18 and 0.45, both prescribed Poisson–Gaussian pairs, SplitMix64 plus Box–Muller, JPEG quantization or f32 RAW input, and central 192×192 green/Rec.709 luma statistics. Full per-configuration reductions and mean drifts remain in the measurement file, including any failing rows.

The 5° slanted edge uses 4×4 integration of optical Gaussian sigma 0.5 and 0.8, linear 0.10→0.50 and 0.10→0.78 edges, sigma 0.0015 noise, quarter-pixel ESF bins, a central-difference LSF, Hann window and direct Fourier evaluation of the real signal. MTF50 uses interpolation at the 0.5 crossing. Moderate sharpening improves MTF50 by 42–47%; overshoot and undershoot are 8–17% of the edge's contrast, inside the 20% gate and most where the edge is sharpest and lowest in contrast. The absolute limit holds them under 0.11 in lightness on any edge.

The correlated-chroma probe uses Gaussian-smoothed normal fields at sigma 8 and 16, normalized to RMS 0.003 in Oklab a with b=a/2, on L=0.6. Three levels fail both cases. The specified fourth chroma level raises sigma-8 reduction to 34.0%, passing 25%; sigma-16 reaches only **14.1%, failing 25%**. The four-scale coarse residual retains this broad structure even when all included bands are removed. The reference records the failure; no fifth scale has been accepted or implemented.

The 384×257 proxy probe is a noisy multiaxis grating with noninteger sampled axis scales at reductions 2, 3, 4, 6 and 8. Errors use unrounded encoded-code units. The selected Gaussian rule reaches RMS **1.39 codes** at 2× against a bound of 1.5, and its p99 at 2× is **6.09 codes**, exceeding the proposed 3. The proposal is therefore rejected by this probe, not silently relaxed to a passing gate. Clamp and skip controls, with their full figures, are retained in the same file; the selected rule has the lowest RMS at 2×, 3× and 4×. This establishes a measured approximation, not an exact moving preview.

The dark-ramp probe holds input codes 8–40 with 1.5-code Gaussian noise. After denoise it compares 8-bit, 16-bit and float hand-offs, then exposure +2 EV and the independent Basic Shadows +100 curve. Actual adjacent output-code jumps reach 15 codes with 8-bit and **13 codes with either 16-bit or float**, failing the literal one-code gate. Stochastic noise survives the shrinkage, so this metric cannot isolate quantization contours. Row-averaged neighbouring columns reach 0.63 codes with 8-bit, 0.47 with 16-bit and 0.41 with float; these are supplementary diagnostics, not substitutes for the failed gate. A revised banding-isolation metric has not been accepted. The production gate must not claim success based on these averages.

The three known failing gate tests carry explicit ignored reasons and can be run individually with `--ignored`; they keep their assertions and fail when explicitly run. Their skips are incomplete qualification. Passing default reference tests proves fixture consistency, the independent flat-patch/edge/RMS properties and the independent sigma-8 chroma gate.

## Full-pipeline probes and photographs

`fixtures/detail/production_probes.rs` reuses the independent probe constructors and metrics through the real render, and `render_corpus.rs` renders the four photographs of `corpus.json`; the [fixtures' README](../../fixtures/detail/README.md) says how to run both. Neither has been run with the present coefficients, and `production-measurements.json` holds the figures of the previous ones.

Known ISO/exposure classes, paired registered clean/noisy captures, and the full skin/hair/fabric/sky/coloured-edge/repeating-pattern matrix remain unavailable. The corpus records all 48 required controlled scene/ISO cells as gaps. The synthetic failures and these gaps prevent a quality-complete claim; unavailable cells are not marked passed.
