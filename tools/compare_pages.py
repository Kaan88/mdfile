"""Mockup 17, all three windows. See docs/measurements/m1-pages.md."""

import argparse
from pathlib import Path
import tempfile

import numpy as np
from PIL import Image
from compare_details import capture


def compare(ref, actual, scale, area):
    def load(path):
        with Image.open(path) as img:
            if img.size != (1280 * scale, 800 * scale):
                raise ValueError(f"Unexpected dimensions: {path}: {img.size}")
            return np.asarray(img.convert("RGB"), dtype=np.int16)

    diff = np.abs(load(ref) - load(actual)).max(axis=2)

    def crop(box):
        x, y, right, bottom = [round(n * scale) for n in box]
        return diff[y:bottom, x:right].ravel()

    pane = np.concatenate([crop((240, 84, 1280, 774)), crop((0, 774, 320, 800))])
    focus = crop(area)
    print(f"{actual.stem}: pane {np.mean(pane == 0):.3%} "
          f"content {np.mean(focus == 0):.3%} >16 {np.mean(focus > 16):.3%}")


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("output", type=Path)
    args.add_argument("--chrome", type=Path)
    args.add_argument("--capture-only", action="store_true")
    opts = args.parse_args()
    out = opts.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    kit = Path(__file__).resolve().parents[1] / "docs/mockups"
    source = (kit / "17-offline-share.html").read_text(encoding="utf8")
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        page = Path(tmp) / "17.html"
        for index, (state, area) in enumerate([
            ("connecting", (620, 350, 900, 510)),
            ("offline", (545, 335, 975, 525)),
            ("lost", (240, 84, 1280, 325)),
        ]):
            # Thumb mode shows only the first window. Select a single window
            # from the original JS without changing its layout or styles.
            page.write_text(source.replace("<head>", f'<head><base href="{kit.as_uri()}/">')
                            .replace("a+b+c", "abc"[index]), encoding="utf8")
            for theme in ("light", "dark"):
                for percent in (100, 125, 150):
                    name = f"{state}-{theme}-{percent}.png"
                    ref = out / f"ref-{name}"
                    if opts.chrome:
                        capture(opts.chrome, ref, theme, percent / 100, page)
                    if not opts.capture_only:
                        compare(ref, out / name, percent / 100, area)


if __name__ == "__main__":
    main()
