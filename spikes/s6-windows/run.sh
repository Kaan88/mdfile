#!/bin/sh
# Runs the S6 spike headless on Linux: both modes of `twice`, then `windows` twice (one shared
# Gfx, then a Gfx per window), with a screenshot of the X screen while three windows are open.
# Usage: sh run.sh [out-dir]   (needs xvfb-run; the screenshot needs ImageMagick's `import`)
set -u
cd "$(dirname "$0")"
out=${1:-out}
mkdir -p "$out"
cargo build --release || exit 1
screen="-screen 0 1180x280x24"
xvfb-run -a -s "$screen" ./target/release/twice 2>&1 | tee "$out/twice.log"
xvfb-run -a -s "$screen" ./target/release/twice thread 2>&1 | tee "$out/twice-thread.log"
xvfb-run -a -s "$screen" sh -c '
  ./target/release/windows --seconds 5 2>"$1/windows-shared-gfx.log" &
  sleep 2.5
  command -v import >/dev/null && import -window root "$1/three-windows.png"
  wait
' sh "$out"
cat "$out/windows-shared-gfx.log"
xvfb-run -a -s "$screen" ./target/release/windows --seconds 5 --gfx-per-window 2>&1 \
  | tee "$out/windows-gfx-per-window.log"
