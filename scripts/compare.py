# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow", "numpy"]
# ///
"""Compares two screenshots pixel by pixel.

uv run scripts/compare.py original.png ours.png out.png [--tolerance N] [--crop X,Y,W,H] [--ours X,Y]

Writes the original, ours and the difference beside each other, and the difference
alone as `out-difference.png`. Pixels that differ are magenta; the others are the
original's, darker. A pixel differs if a channel is more than N (0 to 255) away, 0 by
default. `--crop` compares a part, which `--ours` finds elsewhere in our picture.
"""

import argparse
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont

MAGENTA = (255, 0, 255)
HEAD, GAP = 36, 8

parser = argparse.ArgumentParser()
parser.add_argument("original")
parser.add_argument("ours")
parser.add_argument("out", type=Path)
parser.add_argument("--tolerance", type=int, default=0)
numbers = lambda text: tuple(map(int, text.split(",")))
parser.add_argument("--crop", type=numbers)
parser.add_argument("--ours", dest="at", type=numbers)
args = parser.parse_args()

first, second = (Image.open(path).convert("RGB") for path in (args.original, args.ours))
if args.crop:
    x, y, w, h = args.crop
    ox, oy = args.at or (x, y)
    first, second = first.crop((x, y, x + w, y + h)), second.crop((ox, oy, ox + w, oy + h))
if first.size != second.size:
    parser.error(f"the sizes differ: {first.size} and {second.size}")

a, b = (np.asarray(image, dtype=np.int16) for image in (first, second))
differs = np.abs(a - b).max(axis=2) > args.tolerance
shown = (a * 0.45).astype(np.uint8)
shown[differs] = MAGENTA
difference = Image.fromarray(shown)
share = differs.mean() * 100

width, height = first.size
sheet = Image.new("RGB", (width * 3 + GAP * 2, height + HEAD), (12, 12, 14))
draw, font = ImageDraw.Draw(sheet), ImageFont.load_default(20)
titles = ("Original (Rider)", "Ours (RiderCraft)", f"Difference: {share:.1f}% of pixels" + (f", more than {args.tolerance}/255 off" if args.tolerance else ""))
for i, (title, image) in enumerate(zip(titles, (first, second, difference))):
    left = i * (width + GAP)
    draw.text((left + 8, 6), title, fill="white", font=font)
    sheet.paste(image, (left, HEAD))
sheet.save(args.out)
difference.save(args.out.with_stem(args.out.stem + "-difference"))
print(f"{args.out.name}: {differs.sum()} of {differs.size} pixels differ ({share:.2f}%)")
