"""Builds the app icon from a square picture of the LumaClip disc.

    python scripts/make-icon.py <picture.png>

Writes apps/lumaclip-studio/src-tauri/icons/icon.ico, which the app, its window, its
notification icon, the installer and the shortcuts all use. Needs Pillow.

The picture is expected to show the dark disc centred on a lighter background. The disc is
found by its edge and everything outside it becomes transparent.
"""
import struct
import sys
from io import BytesIO
from pathlib import Path

from PIL import Image, ImageDraw

# The sizes Windows asks for at 100 % to 250 % scaling, and 256 for large views.
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
# The disc's edge is a soft transition; the mask ends this many source pixels inside it.
EDGE_INSET = 1.5
# Share of the canvas the disc fills.
FILL = 0.985
OUT_DIR = Path(__file__).resolve().parent.parent / "apps" / "lumaclip-studio" / "src-tauri" / "icons"


def find_disc(picture):
    """Centre and radius of the dark disc, from where the middle row and column go dark."""
    grey = picture.convert("L")
    width, height = grey.size

    def dark_span(values):
        dark = [i for i, v in enumerate(values) if v < 70]
        if not dark:
            raise SystemExit("No dark disc found in the picture.")
        return dark[0], dark[-1]

    left, right = dark_span([grey.getpixel((x, height // 2)) for x in range(width)])
    top, bottom = dark_span([grey.getpixel((width // 2, y)) for y in range(height)])
    radius = ((right - left) + (bottom - top)) / 4
    return (left + right) / 2, (top + bottom) / 2, radius


def cut_out(picture):
    """The disc on a transparent square canvas, at the picture's own resolution."""
    cx, cy, radius = find_disc(picture)
    radius -= EDGE_INSET
    # The mask is drawn four times larger and reduced, which gives it a smooth edge.
    scale = 4
    big = Image.new("L", (picture.width * scale, picture.height * scale), 0)
    ImageDraw.Draw(big).ellipse(
        [(cx - radius) * scale, (cy - radius) * scale, (cx + radius) * scale, (cy + radius) * scale],
        fill=255,
    )
    disc = picture.convert("RGBA")
    disc.putalpha(big.resize(picture.size, Image.LANCZOS))
    half = radius / FILL
    return disc.crop((round(cx - half), round(cy - half), round(cx + half), round(cy + half)))


def resized(disc, size):
    # Reduced with the colours weighted by their opacity ("RGBa"), so the transparent
    # surroundings do not bleed into the disc's edge.
    return disc.convert("RGBa").resize((size, size), Image.LANCZOS).convert("RGBA")


def bmp_entry(image):
    """An icon image in the classic form: a bottom-up 32-bit bitmap and a 1-bit mask."""
    size = image.width
    rows = [image.crop((0, y, size, y + 1)).tobytes("raw", "BGRA") for y in range(size)]
    mask_row_bytes = ((size + 31) // 32) * 4
    mask = b""
    for y in reversed(range(size)):
        bits = bytearray(mask_row_bytes)
        for x in range(size):
            if image.getpixel((x, y))[3] == 0:
                bits[x // 8] |= 0x80 >> (x % 8)
        mask += bytes(bits)
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    return header + b"".join(reversed(rows)) + mask


def png_entry(image):
    out = BytesIO()
    image.save(out, format="PNG", optimize=True)
    return out.getvalue()


def write_ico(path, images):
    # Small sizes as bitmaps and 256 as PNG: what every tool that reads .ico files accepts.
    entries = [(im.width, png_entry(im) if im.width >= 256 else bmp_entry(im)) for im in images]
    offset = 6 + 16 * len(entries)
    out = struct.pack("<HHH", 0, 1, len(entries))
    for size, data in entries:
        out += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    path.write_bytes(out + b"".join(data for _, data in entries))


def main():
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    picture = Image.open(sys.argv[1]).convert("RGB")
    if picture.width != picture.height:
        raise SystemExit("The picture has to be square.")
    disc = cut_out(picture)
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    write_ico(OUT_DIR / "icon.ico", [resized(disc, size) for size in ICO_SIZES])
    print(f"Wrote {OUT_DIR / 'icon.ico'}")


if __name__ == "__main__":
    main()
