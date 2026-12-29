# HEIC originals

Status: implemented; verified on Linux with synthetic files and on the M4 Mac with 18 files, the system's own pictures among them, each within one 8-bit level of `sips`. Phone photos are not yet verified.

A HEIC (`.heic`, `.heif`, `.hif`), the format iPhones and recent cameras save, opens, browses, edits and exports as a JPEG does. It follows [PNG and TIFF](png-and-tiff.md): the same 8-bit sRGB byte path, the same `jpeg` source kind and limits, read whole and never written.

## The decoder is the system's

HEIC pictures are HEVC-coded. HEVC is covered by patents that an open-source licence does not grant, so Luxforge ships and links no HEVC decoder:

- **macOS:** ImageIO, part of the system.
- **Linux:** the installed libheif 1 with its HEVC decoder, loaded when the first HEIC is decoded. It is optional: nothing else needs it, and a photo opened without it is refused with what to install (`libheif1` and `libheif-plugin-libde265` on Debian and Ubuntu; `libheif` elsewhere, and `libheif-freeworld` on Fedora).
- **Windows:** refused by name.

`luxforge-heif` is the one crate that calls either, behind one function: the primary image as stored, in 8-bit RGBA codes of its own colour, no larger than the size its caller expects. A bundled decoder would replace that function's body and nothing else.

## What Luxforge reads itself

The container's `meta` box is read by the core (`heif.rs`), without a decoder, so the index lists a HEIC's size, orientation, camera and capture time on any system:

- **Size:** the primary item's `ispe`, checked against the byte path's limits before anything is decoded, cropped to its `clap`.
- **Turn:** `irot` and `imir`, in the order the item lists them. The EXIF block's own orientation repeats them and is ignored, as the format requires.
- **Colour:** an embedded ICC profile, or the coded sRGB or Display P3; either converts to sRGB as a JPEG's does.
- **EXIF:** the `Exif` item, wherever in the file it is.
- **Length:** a file that ends before its coded pictures do is refused. ImageIO would draw the missing part black and report nothing.

## Refused

An HDR image coded in PQ or HLG, other coded primaries, and a HEIF coded as anything but HEVC, AVIF included, are refused by name. An iPhone photo's HDR gain map is a second image: the standard-range photo opens and the map is not applied.

## Tests

`fixtures/heic/` holds four synthetic files of a few hundred bytes and the script that makes them. The tests that decode one are skipped, saying so, where the system has no HEVC decoder; CI installs one and sets `LUXFORGE_REQUIRE_HEIC=1`, which makes a missing decoder a failure.

## Outstanding

- Ten-bit precision: 10-bit HEICs round to 8
- The thumbnail inside the file: a grid thumbnail costs a whole decode
- Live Photos' video, bursts, depth and gain maps
