"""Compare the six Tree specimens with local Look A mockup 06 (Pillow and NumPy).

Pass --chrome to capture references in a disposable profile. Omit it to reuse
the six ref-tree-{light,dark}-{100,125,150}.png files. All coordinates are logical.
"""

import argparse
from pathlib import Path

import numpy as np
from PIL import Image
from compare_details import capture


def compare(reference, specimen, scale):
    def load(path):
        with Image.open(path) as image:
            if image.size != (1280 * scale, 800 * scale):
                raise ValueError(f"Unexpected frame size {image.size} for {path}")
            return np.asarray(image.convert("RGB"), dtype=np.int16)

    expected, actual = load(reference), load(specimen)
    diff = np.abs(expected - actual).max(axis=2)

    mask = np.zeros(expected.shape[:2], dtype=bool)

    def region(x, y, right, bottom, include):
        mask[round(y * scale):round(bottom * scale),
             round(x * scale):round(right * scale)] = include

    def crop(x, y, right, bottom):
        return diff[round(y * scale):round(bottom * scale),
                    round(x * scale):round(right * scale)].ravel()

    def bounds(image, x, y, right, bottom):
        band = image[round(y * scale):round(bottom * scale),
                     round(x * scale):round(right * scale)]
        ys, xs = np.nonzero(np.any(band != band[0, 0], axis=2))
        return f"{xs.min()},{ys.min()}..{xs.max()},{ys.max()}" if xs.size else "empty"

    region(240, 84, 1280, 774, True)   # Tree header and rows
    for row in range(23):
        if row != 15:                  # Keep Loading row 15 and empty rows below row 22 compared
            y = 116 + row * 28
            region(847, y, 995, y + 28, False)  # Fixture timestamps on entry rows only
    pane = diff[mask]
    header = crop(240, 84, 1280, 114)
    names = crop(240, 116, 846, 774)
    tail = crop(996, 116, 1280, 774)
    hovered = crop(244, 228, 846, 256)
    selected = crop(244, 452, 846, 480)
    loading = crop(244, 536, 1276, 564)
    ref_load = bounds(expected, 244, 536, 846, 564)
    act_load = bounds(actual, 244, 536, 846, 564)
    print(f"{specimen.stem}: pane {(pane == 0).mean():.3%} >16 {(pane > 16).mean():.3%}, "
          f"header {(header == 0).mean():.3%}, name {(names == 0).mean():.3%}, "
          f"type+size {(tail == 0).mean():.3%}, hov4 {(hovered == 0).mean():.3%}, "
          f"sel12 {(selected == 0).mean():.3%}, load15 {(loading == 0).mean():.3%}, "
          f"load ink ref/actual {ref_load} / {act_load}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--chrome", type=Path, help="Chrome executable for fresh captures")
    parser.add_argument("--capture-only", action="store_true")
    opts = parser.parse_args()
    out = opts.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    page = Path(__file__).resolve().parents[1] / "docs/mockups/06-tree-in-list.html"
    for theme in ("light", "dark"):
        for percent in (100, 125, 150):
            name = f"tree-{theme}-{percent}.png"
            ref = out / f"ref-{name}"
            if opts.chrome:
                capture(opts.chrome, ref, theme, percent / 100, page)
            if not opts.capture_only:
                compare(ref, out / name, percent / 100)


if __name__ == "__main__":
    main()