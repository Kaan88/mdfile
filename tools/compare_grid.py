"""Compare the Grid pane with local Look A mockup 04, omitting the View popup."""

import argparse
from pathlib import Path
import tempfile

import numpy as np
from PIL import Image
from compare_details import capture


def compare(ref, actual, scale):
    def load(path):
        with Image.open(path) as image:
            if image.size != (1280 * scale, 800 * scale):
                raise ValueError(f"Unexpected frame size {image.size} for {path}")
            return np.array(image.convert("RGB"), dtype=np.int16)

    expected, rendered = load(ref), load(actual)
    diff = np.abs(expected - rendered).max(axis=2)

    def crop(x, y, w, h):
        return diff[round(y * scale):round((y + h) * scale),
                    round(x * scale):round((x + w) * scale)].ravel()

    def cells(indices, top, height):
        return np.concatenate([crop(254 + i % 8 * 120, 96 + i // 8 * 158 + top,
                                    112, height) for i in indices])

    pane = crop(240, 84, 1040, 690)
    # Pending image band, index 15. Top-left pixel is unobstructed page fill.
    def pending(image):
        return image[round(262 * scale):round(358 * scale),
                     round(1094 * scale):round(1206 * scale)]

    def bounds(band):
        y, x = np.nonzero(np.any(band != band[0, 0], axis=2))
        return f"{x.min()},{y.min()}..{x.max()},{y.max()}" if x.size else "empty"

    before, after = pending(expected), pending(rendered)
    print(f"{actual.stem}: pane {np.mean(pane == 0):.3%} >16 {np.mean(pane > 16):.3%}",
          *[f"{name} {np.mean(region == 0):.3%}" for name, region in [
              ("cells", cells(range(20), 0, 150)),
              ("pictures", cells(range(20), 8, 96)),
              ("labels", cells(range(20), 110, 33)),
              ("pending", cells([15], 8, 96)),
              ("failed", cells([16], 8, 96)),
          ]],
          f"pending RGB MAE {np.abs(before - after).mean():.3f}",
          f"ink ref/actual {bounds(before)} / {bounds(after)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--chrome", type=Path)
    parser.add_argument("--capture-only", action="store_true")
    opts = parser.parse_args()
    out = opts.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    kit = Path(__file__).resolve().parents[1] / "docs/mockups"
    source = (kit / "04-grid.html").read_text(encoding="utf8")
    if source.count("over:menu") != 1:
        raise ValueError("Check mockup 04 View popup")
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        page = Path(tmp) / "04.html"
        page.write_text(source.replace("<head>", f'<head><base href="{kit.as_uri()}/">')
                        .replace("over:menu", "over:''"), encoding="utf8")
        for theme in ("light", "dark"):
            for percent in (100, 125, 150):
                name = f"grid-{theme}-{percent}.png"
                ref = out / f"ref-{name}"
                if opts.chrome:
                    capture(opts.chrome, ref, theme, percent / 100, page)
                if not opts.capture_only:
                    compare(ref, out / name, percent / 100)


if __name__ == "__main__":
    main()
