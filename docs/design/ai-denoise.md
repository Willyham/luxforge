# AI noise reduction

Status: implemented. The models have been run on Linux. The owner tried it on their Mac with 0.4.0 and reports that it works well; that is a hands-on try, not a measured check. They have not been run on Windows.

AI noise reduction cleans a RAW photo's sensor data with a model on this computer, before white balance and every other edit. The owner asked for two qualities, one quick and one better, rather than a single model.

## Behaviour

- **AI noise reduction** is a group in the **Detail** section, after Noise reduction, offered for RAW photos only and not inside a mask. It holds a switch, **Fast** or **Best quality**, a line on what the chosen one is for, and one button, **Reduce noise**, which cleans the photo and applies the result: [one-step task controls that offer a choice](module-capabilities.md#desktop).
- Each quality downloads its own model the first time it is used, through the host's consent and progress: 55 MB for Fast, 207 MB for Best quality. Settings › Models removes either. The photo stays on the computer.
- Once the photo is cleaned, the button gives way to **Amount** (0 to 100, first 80, so a fifth of the noise stays as grain). At 0 the photo is developed as it was.
- A photo keeps the result of each quality it was cleaned with, so changing between them again is immediate. Choosing one it does not hold shows the button.
- White balance, exposure and every later edit use the cleaned photo without cleaning it again, and so does export. The original file is never touched.
- The group's reset takes the cleaning off, and a cleaned photo lights Detail's dot. Detail's own reset restores its sliders and leaves the cleaning. Every change is one history entry.
- The result belongs to one photo, so presets, copy and paste do not carry it.
- Bayer and X-Trans RAW photos are supported. A linear DNG or a monochrome RAW is refused by name.

## Models

| Quality | Model | Licence | 33 MP Bayer, 16 cores | Average on 12 noisy Sony photos, ISO 3200 / 12800 / 51200 |
| --- | --- | --- | --- | --- |
| Fast | RawNIND (darktable-ai `release-5.6.0`) | GPL-3.0 | 7 s | 30.9 / 29.8 / 28.6 dB |
| Best quality | Okeinla 1.2 (`AyedaOk/okeinla@58c5c5c7`) | GPL-3.0-only | 45 s | 31.1 / 30.2 / 28.8 dB |

Without noise reduction the same photos average 21.8 / 16.4 / 12.4 dB, and with Detail's sliders at 100, 27.6 / 21.3 / 15.5 dB. The two are close on Bayer photos; Best quality keeps clearly more on X-Trans, which its note in the section says.

Each model is a pinned darktable model package, a zip of two networks: one takes the Bayer mosaic and answers full-size camera RGB, the other cleans demosaiced linear Rec. 2020, which an X-Trans photo is put to. A `local-runtime` capability holds one network of its package at a time. Both run on the processor on every system: RawNIND leaves the 16-bit range on Apple's GPU and Neural Engine.

## Cleaning a photo

The tasks `clean-noise-fast` and `clean-noise-best` read the `sensor` boundary: the RAW original's retained mosaic, which no edit changes.

1. The mosaic has black subtracted and sensor white at one, with no white balance and nothing clamped.
2. The model runs on tiles of 512 cells that overlap by 32 on each side, mirrored past the edges so a site keeps its colour. Each answer is scaled to its tile's own mean, which the models leave free.
3. Each colour is held to the mosaic's own: over cells of 32 pixels, the average difference between the mosaic and the model at that colour's sites, smoothed over the neighbouring cells, is added back. Noise does not move an average that wide, so this takes out only the model's own colour drift. It raised a Z6 photo at ISO 12800 by 6 to 7 dB.
4. Where the mosaic nears sensor white, 0.85 to 0.95, the demosaic takes over, so the highlight rebuild still recognises a clipped highlight.

## The cleaned frame

The result is a derived artifact of kind `cleaned-frame`: camera RGB before white balance over the whole sensor. Values are stored as 14-bit codes on a square-root scale, predicted from their neighbours and deflated in independent blocks of 64 rows a plane, at most 256 MB.

The module is `luxforge.denoise`, whose one group names Detail as its `section` ([modules and API](modules-and-api.md#a-group-in-another-section)), so it has no section, order or switch of its own and is on while Detail is. Its effect, `luxforge.denoise.frame`, is a source-stage layer directly after the RAW development, with the payload `{quality, amount, fast?, best?}` or `{}`. It compiles to the identity: the RAW development reads the frame itself. A development is keyed by its white-balance gains, the frame and the amount; the demosaic is replaced by `demosaic + amount * (frame * gains - demosaic)`, and the highlight rebuild, the DNG corrections and the camera matrix follow as always. The frame is read on the source worker and counts neither against the artifacts held ready nor against a recipe's own table.

While Amount is dragged the preview keeps the development it has and is labelled approximate; releasing it develops the photo again.

The layer is part of what a correction and an object selection record of their input, so changing it marks those made before as made on another input, as any change before them does.

## Limits

Cleaning needs the whole photo in memory several times over: about 1.1 GB for Fast and 1.9 GB for Best quality on 24 MP. There is no strength per colour, no mask, and no batch over several photos yet.
