#!/bin/sh
# Makes the HEIC fixtures in the current folder with Pillow and libheif's heif-enc and x265 plugin
# (Ubuntu: python3-pil, libheif-examples, libheif-plugin-x265).
set -e
python3 - <<'P'
from PIL import Image
image = Image.new("RGB", (96, 64))
quarters = [(200, 40, 40), (40, 180, 60), (50, 70, 200), (220, 200, 60)]
for y in range(64):
    for x in range(96):
        image.putpixel((x, y), quarters[(y >= 32) * 2 + (x >= 48)])
exif = Image.Exif()
exif[0x010F], exif[0x0110], exif[0x0112] = "Apple", "iPhone 15", 6
exif.get_ifd(0x8769)[0x9003] = "2026:05:04 10:11:12"
image.save("turned.jpg", quality=100, subsampling=0, exif=exif)
image.save("plain.png")
image.crop((0, 0, 95, 63)).save("odd.png")
P
heif-enc -q 90 -p chroma=444 turned.jpg -o turned.heic
heif-enc -q 90 odd.png -o odd.heic
heif-enc -q 90 --colour_primaries 12 --transfer_characteristic 13 --matrix_coefficients 6 plain.png -o p3.heic
heif-enc -q 90 --colour_primaries 9 --transfer_characteristic 16 --matrix_coefficients 9 plain.png -o pq.heic
rm turned.jpg plain.png odd.png
