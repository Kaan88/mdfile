#!/bin/sh
# Runs the S6 spike headless on Linux: both modes of `twice`, then `windows` twice (one shared
# Gfx, then a Gfx per window), with a screenshot of the X screen while three windows are open.
# Usage: sh run.sh [out-dir]   (needs xvfb-run; the screenshot needs ImageMagick's `import`)
#
# Every step's exit status is checked (no pipe hides it): the script exits 1 if any step
# failed, after running the rest, and names each failure.
set -u
cd "$(dirname "$0")" || exit 1
out=${1:-out}
mkdir -p "$out" || exit 1

if ! command -v xvfb-run >/dev/null 2>&1; then
  echo "run.sh: xvfb-run not found" >&2
  exit 1
fi
# winit prefers Wayland when these are set: the windows would open on the real desktop, not on
# Xvfb, and the screenshot would show an empty screen. Force X11 (Xvfb's DISPLAY).
unset WAYLAND_DISPLAY WAYLAND_SOCKET

cargo build --release || exit 1

screen="-screen 0 1180x280x24"
failed=""

# step NAME LOG CMD...: runs CMD with its output in LOG, shows the log, records a failure.
step() {
  name=$1
  log=$2
  shift 2
  "$@" >"$log" 2>&1
  status=$?
  cat "$log"
  if [ "$status" -ne 0 ]; then
    echo "run.sh: step '$name' FAILED (exit $status)" >&2
    failed="$failed $name"
  fi
}

step twice "$out/twice.log" xvfb-run -a -s "$screen" ./target/release/twice
step twice-thread "$out/twice-thread.log" xvfb-run -a -s "$screen" ./target/release/twice thread
step windows-shared-gfx "$out/windows-shared-gfx.run.log" xvfb-run -a -s "$screen" sh -c '
  ./target/release/windows --seconds 5 2>"$1/windows-shared-gfx.log" &
  pid=$!
  sleep 2.5
  shot=0
  if command -v import >/dev/null 2>&1; then
    import -window root "$1/three-windows.png" || shot=$?
  else
    echo "import not found: no screenshot" >&2
  fi
  wait "$pid"
  status=$?
  cat "$1/windows-shared-gfx.log"
  if [ "$status" -ne 0 ]; then exit "$status"; fi
  if [ "$shot" -ne 0 ]; then echo "screenshot failed (exit $shot)" >&2; exit "$shot"; fi
' sh "$out"
step windows-gfx-per-window "$out/windows-gfx-per-window.log" \
  xvfb-run -a -s "$screen" ./target/release/windows --seconds 5 --gfx-per-window

if [ -n "$failed" ]; then
  echo "run.sh: FAILED:$failed" >&2
  exit 1
fi
echo "run.sh: all steps passed"
