# PNG and TIFF originals

Status: implemented; verified on Linux with synthetic files.

A PNG or TIFF opens, browses, merges into a panorama and exports as a JPEG does. Scans and files saved by another editor are the reason: Lightroom opens both.

## What opens

| | PNG | TIFF |
| --- | --- | --- |
| Colour | Grey, RGB, palette | Grey, RGB |
| Bits per channel | 1 to 16 | 8, 16 |
| Compression | Its own | None, LZW, Deflate, PackBits |
| Orientation | `eXIf` | Orientation tag |

A CMYK, palette, floating-point, separate-plane or JPEG-compressed TIFF is refused, and its error names why. Only a TIFF's first image is read.

## Behaviour

- **One kind.** The file is a `jpeg` source: the 8-bit sRGB byte path, with every control and limit that path has (64 MP). The API's `jpeg` source kind and the grid's JPEG filter mean the byte path, not the container. The title bar names the container by the file's extension.
- **Precision.** 16-bit samples round to 8. A continuous 16-bit path would keep more shadow detail and is outstanding.
- **Colour.** An embedded profile converts to sRGB exactly as a JPEG's does, and a file with none is read as sRGB.
- **Transparency** is laid over white. Exports have no alpha.
- **Telling a TIFF from a RAW.** NEF, ARW, CR2, PEF and DNG are TIFF files too. A TIFF is a picture only when its first image is full size, grey, palette or RGB, in a lossless compression, and the file has no DNG version. Everything else goes to the RAW decoders as before.
- **Size.** A file is read whole, to 512 MiB: a 16-bit TIFF of a full frame is as large as a RAW. Neither format decodes at a reduced scale, so a grid thumbnail costs a whole decode.
- **Pairs.** A PNG or TIFF beside a RAW of the same name is a photograph of its own, not the RAW's camera JPEG.

## Outstanding

- A 16-bit linear path, so a TIFF keeps the precision it was saved with
- CMYK and JPEG-compressed TIFF, and HEIC, which needs a decoder with its own licence decision
- Thumbnail cost measured on photo-sized files
