# Auto straighten

Status: implemented; verified on synthetic lines. Its success rate on natural photographs is not measured.

**Auto**, beside Straighten in the crop section's Angle group, finds the angle that levels the picture. From the idle section it opens the crop draft at that angle; Apply commits it, as any crop. Lightroom's Auto in the Crop panel is the reference for what the button does.

## Command

`query.suggest-angle {asset_id, entry_id?}` is a read-only query of `luxforge.crop`. It answers `{"outcome": "found", "angle": a}`, with the `angle` that `edit.crop` and `edit.crop-fit` take, or `{"outcome": "no-line"}`, and `renderer {record, reason}`. A client applies it with `edit.crop-fit {"angle": a}`. The crop-frame canvas declaration names it as `level`, so the desktop offers Auto for any module that declares one.

## Method

The query reads the stage the crop layer receives, so lens, perspective and quarter turns ahead of the crop are included and the crop's own angle is not. The stage is reduced by block means to at most 1024 on its long side ([bounded region](modules-and-api.md)), off the catalog owner.

1. Each pixel's Scharr gradient of the square root of luminance gives an edge's strength and tilt from the nearer axis. Weak edges and tilts beyond 15° are dropped: a steeper line is composition.
2. Each edge votes, for every candidate angle within 2° of its own tilt, for the line through it at that angle. Candidates are 0.1° apart.
3. An angle's score is the sum over its lines of the squared votes above a floor of 12% of the short side, so one long line outweighs many short ones. A mild preference favours small corrections, and an upright line counts less the further it stands from the middle, because perspective leans it.
4. The best angle, refined between candidates and rounded to 0.05°, is the answer. When no line passes the floor there is none, and the desktop suggests drawing one with Straighten.

## Outstanding

- Measuring it on natural photographs, tilted by known angles
- Correcting converging verticals (Lightroom's Upright), which needs the perspective layer as well as the crop
