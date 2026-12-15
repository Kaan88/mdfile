"""Compare Look A mockup 07's first title strip with the Painter specimens."""

import argparse
from pathlib import Path
import tempfile

import numpy as np
from PIL import Image

from compare_details import capture


def compare(reference, specimen, scale):
    def load(path):
        with Image.open(path) as image:
            if image.size != (1280 * scale, 800 * scale):
                raise ValueError(f"Unexpected frame size {image.size} for {path}")
            return np.asarray(image.convert("RGB"), dtype=np.int16)

    delta = np.abs(load(reference) - load(specimen)).max(axis=2)

    def crop(left, right):
        return delta[:round(40 * scale), round(left * scale):round(right * scale)]

    strip = crop(50, 988)
    print(f"{specimen.stem}: exact {(strip == 0).mean():.3%}, "
          f">16 {(strip > 16).mean():.3%}, active {(crop(230, 410) == 0).mean():.3%}, "
          f"hover {(crop(590, 770) == 0).mean():.3%}, plus {(crop(950, 988) == 0).mean():.3%}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--chrome", type=Path)
    parser.add_argument("--capture-only", action="store_true")
    opts = parser.parse_args()
    out = opts.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    kit = Path(__file__).resolve().parents[1] / "docs/mockups"
    source = (kit / "07-tabs.html").read_text(encoding="utf8")
    if source.count("over:tmenu") != 1:
        raise ValueError("Check mockup 07 context popup")
    # The popup's shadow extends above y=40 into the title row.
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        page = Path(tmp) / "07.html"
        page.write_text(source.replace("<head>", f'<head><base href="{kit.as_uri()}/">')
                        .replace("over:tmenu", "over:''"), encoding="utf8")
        run(opts, out, page)


def run(opts, out, page):
    for theme in ("light", "dark"):
        for percent in (100, 125, 150):
            name = f"tabs-{theme}-{percent}.png"
            ref = out / f"ref-{name}"
            if opts.chrome:
                capture(opts.chrome, ref, theme, percent / 100, page)
            if not opts.capture_only:
                compare(ref, out / name, percent / 100)


if __name__ == "__main__":
    main()
