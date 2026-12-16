#!/usr/bin/env python3
"""Draw the pictures of the shipped Classic skin (skins/classic/images).

Small gradient strips and frames, nine-sliced or stretched by skin.json, so
the skin stays a few kilobytes. Deterministic: rerun after editing a colour.
"""

from pathlib import Path

from PIL import Image

OUT = Path(__file__).resolve().parents[2] / "skins/classic/images"


def hexrgb(h: str) -> tuple[int, int, int, int]:
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4)) + (255,)


def mix(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def vertical(w: int, h: int, top: str, bottom: str) -> Image.Image:
    a, b = hexrgb(top), hexrgb(bottom)
    im = Image.new("RGBA", (w, h))
    for y in range(h):
        for x in range(w):
            im.putpixel((x, y), mix(a, b, y / max(1, h - 1)))
    return im


def frame(im: Image.Image, color: str) -> Image.Image:
    c = hexrgb(color)
    w, h = im.size
    for x in range(w):
        im.putpixel((x, 0), c)
        im.putpixel((x, h - 1), c)
    for y in range(h):
        im.putpixel((0, y), c)
        im.putpixel((w - 1, y), c)
    return im


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    # Title bar: brushed light grey with a hairline below.
    bar = vertical(4, 30, "#FCFCFC", "#AEAEAE")
    for x in range(4):
        bar.putpixel((x, 29), hexrgb("#727272"))
    bar.save(OUT / "titlebar.png")
    # Selected row: the classic blue with a lighter top edge.
    sel = vertical(4, 33, "#4CAFE4", "#1284CA")
    for x in range(4):
        sel.putpixel((x, 0), hexrgb("#99DFF8"))
        sel.putpixel((x, 32), hexrgb("#165581"))
    sel.save(OUT / "highlight.png")
    # Progress and volume: recessed grey track, glossy blue fill.
    for name, upper, lower, edge in (
        ("track", ("#FCFCFC", "#EEEEEE"), ("#E3E3E3", "#F5F5F5"), "#CACACA"),
        ("fill", ("#8BADFF", "#66A3FF"), ("#398DEC", "#5BBCFF"), "#659BCC"),
    ):
        glossy = Image.new("RGBA", (8, 12))
        glossy.paste(vertical(8, 6, *upper), (0, 0))
        glossy.paste(vertical(8, 6, *lower), (0, 6))
        frame(glossy, edge).save(OUT / f"{name}.png")
    # Battery: outline with a nub; the level is a green bar drawn beneath.
    battery = Image.new("RGBA", (28, 14), (0, 0, 0, 0))
    edge = hexrgb("#484848")
    for x in range(25):
        battery.putpixel((x, 0), edge)
        battery.putpixel((x, 13), edge)
    for y in range(14):
        battery.putpixel((0, y), edge)
        battery.putpixel((24, y), edge)
    for y in range(4, 10):
        for x in range(25, 28):
            battery.putpixel((x, y), edge)
    battery.save(OUT / "battery.png")
    vertical(4, 10, "#ACEC83", "#39A31E").save(OUT / "battery_fill.png")
    vertical(4, 10, "#FF9C8A", "#D93025").save(OUT / "battery_low.png")


if __name__ == "__main__":
    main()
