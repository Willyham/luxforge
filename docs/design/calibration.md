# Calibration

Status: implemented on the reference renderer and the GPU. Its strengths are chosen, not fitted to Lightroom.

The Colour mixer's **Calibration** tab holds Lightroom's Camera Calibration controls: Shadow tint, and a hue and saturation for each of the red, green and blue primaries. Presets are the main reason. Film looks lean on them, and an import without them loses much of its colour.

## Fields

`edit.set-mixer` takes seven more fields, each -100 to 100 and 0 by default: `calibration-shadow-tint`, and `calibration-{red,green,blue}-{hue,saturation}`. They reset and join a preset as one group, `calibration`. A mask can hold them, which Lightroom's cannot.

## Response

Calibration is one pointwise unit on linear RGB, ahead of the mixer's own unit, compiled only while a field is moved.

1. **Primaries.** Each primary's offset from grey turns around the grey axis by up to 25° (positive runs red, yellow, green, cyan, blue, magenta) and scales by up to ±50%. The three moved primaries are weighed so they still add to white. The result is one 3×3 matrix whose rows sum to 1, so no grey moves and exposure does not change the colour.
2. **Shadow tint.** With luminance `Y` and weight `w = (0.1 / (0.1 + max(Y, 0)))²`, green is scaled by `2^(-0.15·t·w)` and red and blue by `2^(0.377·t·w)`, where `t` is the slider over 100. A grey keeps its luminance to first order.

Nothing is clamped. `luxforge_reference::mixer::calibrate` is the independent reference.

## Presets

`ShadowTint`, `RedHue`, `RedSaturation`, `GreenHue`, `GreenSaturation`, `BlueHue` and `BlueSaturation` transfer as the same number, under the `EnableCalibration` switch.

## Outstanding

- Fitting the strengths to Lightroom's measured response
- Process version and camera profile, the other controls of Lightroom's panel
