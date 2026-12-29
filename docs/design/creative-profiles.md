# Creative profiles

A creative profile is a colour table (a LUT) applied after every other colour adjustment, at an amount. Film emulations and camera looks are sold and shared as `.cube` files; importing one makes a preset that applies it.

## Behaviour

- **Import** in Presets, and `preset.import-lut {path, name?, group?, mutation}`, read a `.cube` file holding a 3D LUT of 2 to 65 points a side. The preset takes the file's name and joins the group Profiles. A one-dimensional table, a file that is not a whole cube and one past 32 MiB are refused with the reason and store nothing.
- **Apply** it as any preset: a click, a hover preview, a batch, the preset Amount. It leaves every other setting alone.
- **Adjust** it in Develop's Profile section, which names the profile and holds its Amount: 0 to 200, 100 being the profile as it was made. The section's reset takes the profile off.
- Copy settings, preset creation and paste carry the profile and its amount.
- The original `.cube` file is not needed after the import.

A preset that applies a profile cannot be exported as a Luxforge preset document, which holds settings and no table; the refusal says so. Applying one in another catalog is refused by the artifact's name.

## Storage

The table is a [derived artifact](module-capabilities.md) of the catalog, kind `creative-lut`: the points a side, the domain and the values, little-endian. The preset's settings and each photo's layer name it by identity. Garbage collection keeps an artifact that a history entry references or a preset names.

The module is `luxforge.creative`, with one colour-stage layer of effect `luxforge.creative.profile` (declared order 30, the last). Its payload is `{profile, name, amount}`, or `{}` with no profile. `edit.set-creative-profile` patches it and `edit.reset-creative-profile` clears it.

## Rendering

For a linear sRGB pixel `x`, amount `a = amount / 100`, per channel:

1. `c = clamp(x, 0, 1)` and `e = encode(c)`, the sRGB encoding, since a `.cube` file is made for display colours.
2. `t = table(e)`: `e` scaled over the file's domain, clamped to it, by tetrahedral interpolation.
3. `y = decode(max(e + a (t - e), 0)) + max(1 - a, 0) (x - c)`.

At 0 the result is `x`; at 100 it is the table's colour. The mix is made on encoded values, so half an amount looks half as strong and past 100 the shadows do not run away. A highlight above 1 takes the table's white, which is what a faded look needs.

The CPU unit and its GPU program (`lf_creative_profile`) share the arithmetic; the table travels to the GPU as the unit's block. The CPU is held to an independent `f64` reference in `luxforge-reference`, and the program to the pointwise limits.

## Limits

Tables made for log footage or another colour space need that space as their input and look wrong on a photo; the file does not say so, so Luxforge cannot tell. Lightroom's own profiles (`.xmp` with an embedded table, `.dcp`) are not read. A profile applies to the whole photo, not to a mask.
