#!/usr/bin/env python3
"""Write docs/images/gradients/*.svg: a color bar for each gradient preset.

Run this when a preset in src/raster.rs is added or changed. The presets are
read from there, and the colors are blended as `raster::blend` does it. A bar
runs from 1 to 255 visits and is logarithmic, like the one in the web UI's
gradient editor. It's drawn on a dark or a light background, whichever kind of
map the preset is for, so that a partly transparent color looks as it would.
"""

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "docs" / "images" / "gradients"
BACKGROUND = {"Dark": "#191a1a", "Light": "#f4f4f4"}
WIDTH, HEIGHT, PAD, STEPS = 320, 28, 6, 154

PRESET = re.compile(
    r'GradientPreset::new\(\s*"([\w-]+)",\s*PresetTheme::(\w+),\s*&\[(.*?)\],\s*\);', re.S
)
STOP = re.compile(r"\((\d+), \[0x(\w\w), 0x(\w\w), 0x(\w\w), 0x(\w\w)\]\)")


def to_oklab(rgb):
    r, g, b = (
        c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
        for c in (v / 255 for v in rgb)
    )
    l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b) ** (1 / 3)
    m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b) ** (1 / 3)
    s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b) ** (1 / 3)
    return (
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    )


def to_srgb(lab):
    L, a, b = lab
    l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3
    m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3
    s = (L - 0.0894841775 * a - 1.2914855480 * b) ** 3
    linear = (
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    )
    out = []
    for c in linear:
        c = min(max(c, 0), 1)
        c = 12.92 * c if c <= 0.0031308 else 1.055 * c ** (1 / 2.4) - 0.055
        out.append(round(c * 255))
    return out


def color_at(stops, visits):
    """The color for a visit count, as [r, g, b, alpha from 0 to 1]."""
    for (low, start), (high, end) in zip(stops, stops[1:]):
        if low <= visits < high:
            t = (visits - low) / (high - low)
            from_alpha, to_alpha = start[3] / 255, end[3] / 255
            alpha = from_alpha + (to_alpha - from_alpha) * t
            mixed = [
                (p * from_alpha * (1 - t) + q * to_alpha * t) / alpha
                for p, q in zip(to_oklab(start[:3]), to_oklab(end[:3]))
            ]
            return [*to_srgb(mixed), alpha]
    color = stops[-1][1]
    return [*color[:3], color[3] / 255]


def bar(name, theme, stops):
    step = (WIDTH - 2 * PAD) / STEPS
    rects = []
    for i in range(STEPS):
        r, g, b, alpha = color_at(stops, round(255 ** (i / (STEPS - 1))))
        opacity = "" if alpha == 1 else f' fill-opacity="{alpha:.3f}"'
        rects.append(
            f'<rect x="{PAD + i * step:g}" y="{PAD}" width="{step:g}" '
            f'height="{HEIGHT - 2 * PAD}" fill="#{r:02x}{g:02x}{b:02x}"{opacity}/>'
        )
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" '
        f'viewBox="0 0 {WIDTH} {HEIGHT}" shape-rendering="crispEdges">\n'
        f"<title>{name}</title>\n"
        f'<rect width="{WIDTH}" height="{HEIGHT}" fill="{BACKGROUND[theme]}"/>\n'
        + "\n".join(rects)
        + "\n</svg>\n"
    )


def main():
    source = (ROOT / "src" / "raster.rs").read_text(encoding="utf-8")
    OUTPUT.mkdir(parents=True, exist_ok=True)
    for old in OUTPUT.glob("*.svg"):
        old.unlink()
    for name, theme, body in PRESET.findall(source):
        stops = [(int(n), [int(c, 16) for c in rgba]) for n, *rgba in STOP.findall(body)]
        (OUTPUT / f"{name}.svg").write_text(bar(name, theme, stops), encoding="utf-8", newline="\n")
        print(name, theme, len(stops))


if __name__ == "__main__":
    main()
