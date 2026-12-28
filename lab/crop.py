import sys
from PIL import Image
import numpy as np
n, side = sys.argv[1], int(sys.argv[2])
im, m = Image.open("images.png").convert("RGB"), Image.open("masks.png")
m = Image.fromarray(((np.array(m.convert("L")) > 127) * 255).astype("uint8"))
x0, y0, x1, y1 = m.getbbox()
s = min(max(int(max(x1 - x0, y1 - y0) * 2.2), 512), *im.size)
cx, cy = (x0 + x1) // 2, (y0 + y1) // 2
X, Y = min(max(cx - s // 2, 0), im.width - s), min(max(cy - s // 2, 0), im.height - s)
b = (X, Y, X + s, Y + s)
im.crop(b).resize((side, side), Image.LANCZOS).save("in.png")
m.crop(b).resize((side, side), Image.NEAREST).save("mask.png")
