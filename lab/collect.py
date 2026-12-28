import subprocess, sys
from pathlib import Path
import numpy as np
from PIL import Image

HF = "https://huggingface.co/datasets/BaiLing/RemovalBench/resolve/6dcd0fbe7d81755fb132f2fe8c27edfc602b9965"
MODES = ["whole", "m2r", "m4r", "m2", "r"]
W = 256
names = sorted(p.name[6:] for p in Path("art").glob("klein-*"))
sheet = Image.new("RGB", (W * 7, W * len(names)))
rgb = lambda im: np.asarray(im.convert("RGB"), float)
psnr = lambda a, b, m: 10 * np.log10(255**2 / max(((a - b)[m] ** 2).mean(), 1e-9))
print("photo  mode   vs whole  vs empty scene (region PSNR, dB)")
for r, n in enumerate(names):
    for d in ("images", "masks", "gt"):
        subprocess.run(["curl", "-fsSL", "-o", f"{d}.png", f"{HF}/{d}/{n}.png"], check=True)
    subprocess.run([sys.executable, "crop.py", n, "512"], check=True)
    im = Image.open("images.png")
    # The same crop of the empty scene.
    Image.open("in.png").save("photo.png")
    Image.open("gt.png").convert("RGB").resize(im.size).save("images.png")
    subprocess.run([sys.executable, "crop.py", n, "512"], check=True)
    gt, photo, mask = Image.open("in.png"), Image.open("photo.png"), np.asarray(Image.open("mask.png")) > 127
    cells = [photo]
    whole = rgb(Image.open(f"art/klein-{n}/{n}-whole.png"))
    for mode in MODES:
        out = Image.open(f"art/klein-{n}/{n}-{mode}.png")
        cells.append(out)
        print(f"{n:6} {mode:6} {psnr(rgb(out), whole, mask):7.2f}  {psnr(rgb(out), rgb(gt), mask):7.2f}")
    cells.append(gt)
    for k, c in enumerate(cells):
        sheet.paste(c.convert("RGB").resize((W, W), Image.LANCZOS), (k * W, r * W))
sheet.save("sheet.jpg", quality=88)
