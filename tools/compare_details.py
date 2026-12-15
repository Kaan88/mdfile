"""Compare the six Details specimens with mockup 03 (Pillow and NumPy).

Pass --chrome to capture references in a disposable profile. Omit it to reuse
the six ref-{light,dark}-{100,125,150}.png files. All coordinates are logical.
"""

import argparse
from pathlib import Path
import subprocess
import tempfile

import numpy as np
from PIL import Image


def capture(chrome, output, theme, scale, page=None):
    page = page or Path(__file__).resolve().parents[1] / "docs/mockups/03-details.html"
    with tempfile.TemporaryDirectory(dir=output.parent) as profile:
        fresh = Path(profile) / "capture.png"
        subprocess.run([
            str(chrome), "--headless", "--disable-background-networking",
            "--disable-sync", "--no-first-run", "--disable-extensions",
            "--disable-gpu", "--host-resolver-rules=MAP * ~NOTFOUND",
            f"--user-data-dir={profile}",
            f"--force-device-scale-factor={scale}", "--window-size=1280,800",
            f"--screenshot={fresh}",
            f"{page.as_uri()}?thumb=1&look=a&theme={theme}",
        ], check=True, timeout=30)
        # Chrome can exit successfully without writing a screenshot.
        with Image.open(fresh, formats=["PNG"]) as image:
            if image.size != (1280 * scale, 800 * scale):
                raise ValueError(f"Unexpected capture size {image.size}")
            image.load()
        fresh.replace(output)


def compare(reference, specimen, scale):
    def load(path):
        with Image.open(path) as image:
            if image.size != (1280 * scale, 800 * scale):
                raise ValueError(f"Unexpected frame size {image.size} for {path}")
            return np.array(image.convert("RGB"), dtype=np.int16)

    expected = load(reference)
    actual = load(specimen)
    mask = np.zeros(expected.shape[:2], dtype=bool)

    def region(x, y, right, bottom, include):
        mask[round(y * scale):round(bottom * scale),
             round(x * scale):round(right * scale)] = include

    region(240, 84, 1280, 774, True)   # header and rows
    region(0, 774, 320, 800, True)     # left status text
    region(847, 116, 995, 774, False)  # fixture timestamps
    region(244, 508, 1276, 592, False) # .ico, zip and shortcut in natural order
    diff = np.abs(expected - actual).max(axis=2)[mask]
    nav = np.abs(expected - actual).max(axis=2)[
        round(45*scale):round(78*scale), round(8*scale):round(158*scale)]
    print(f"{specimen.name}: exact {(diff == 0).mean():.3%}, "
          f"max channel difference >16: {(diff > 16).mean():.3%}; "
          f"navigation exact {(nav == 0).mean():.3%}, >16: {(nav > 16).mean():.3%}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--specimen", required=True, type=Path,
                        help="MDFILE_DETAILS_SPECIMEN light 100%% PNG")
    parser.add_argument("--references", required=True, type=Path)
    parser.add_argument("--chrome", type=Path, help="Chrome executable for fresh captures")
    args = parser.parse_args()
    if args.chrome:
        args.references.mkdir(parents=True, exist_ok=True)
    for theme in ("light", "dark"):
        for percent in (100, 125, 150):
            name = f"{theme}-{percent}"
            ref = args.references.resolve() / f"ref-{name}.png"
            if args.chrome:
                capture(args.chrome, ref, theme, percent / 100)
            png = args.specimen
            if name != "light-100":
                png = png.with_suffix(f".{name}.png")
            compare(ref, png, percent / 100)


if __name__ == "__main__":
    main()
