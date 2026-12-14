#!/usr/bin/env bash
# S8 dry run on Linux under Xvfb. NOT the target platform: the numbers only show that the
# harness works. Usage: ./run-linux.sh [runs=5] [data-dir=./data]
# Output: results/linux-<timestamp>.jsonl, one JSON line per valid run, and a summary on stdout.
# A run that does not end with status "ok" (unreadable folder, wrong entry count, timeout) goes
# to results/linux-<timestamp>.rejected.jsonl instead and is left out of the summary.
set -euo pipefail
cd "$(dirname "$0")"
RUNS=${1:-5}
DATA=${2:-./data}
STAMP=$(date +%Y%m%d-%H%M%S)
OUT=results/linux-$STAMP.jsonl
REJ=results/linux-$STAMP.rejected.jsonl
mkdir -p results "$DATA"

cargo build --release
BIN=./target/release/s8-lean
# s8-gen builds in e<n>.partial and renames only when complete; a folder that exists is checked.
for n in 1000 100000; do
  [ -d "$DATA/e$n" ] || ./target/release/s8-gen "$DATA/e$n" "$n"
  got=$(find "$DATA/e$n" -mindepth 1 -maxdepth 1 | wc -l)
  [ "$got" = "$n" ] || { echo "$DATA/e$n has $got entries, expected $n: delete it and run again" >&2; exit 1; }
done

# "Cold" on Linux: the page cache is dropped before each run when we are root (it re-reads the
# executable and the folder from disk); otherwise the runs are warm. Recorded per line.
cold=false
drop() {
  if [ "$(id -u)" = 0 ] && sync && echo 3 >/proc/sys/vm/drop_caches 2>/dev/null; then cold=true; fi
}

for n in 1000 100000; do
  for i in $(seq 1 "$RUNS"); do
    drop
    code=0
    # xvfb-run merges the app's stderr into its stdout: keep only the JSON line.
    all=$(timeout 120 xvfb-run -a -s "-screen 0 1280x800x24" \
      "$BIN" --dir "$DATA/e$n" --expect "$n" \
      --label "linux-xvfb-dry-run entries=$n run=$i cold_cache=$cold") || code=$?
    line=$(printf '%s\n' "$all" | grep '^{' | tail -n 1 || true)
    if [ "$code" = 0 ] && [[ "$line" == *'"status":"ok"'* ]]; then
      echo "$line" >>"$OUT"
    else
      echo "run $i ($n entries) rejected, exit code $code" >&2
      [ -n "$line" ] && echo "$line" >>"$REJ"
    fi
  done
done

python3 - "$OUT" <<'PY'
import json, statistics as st, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
assert all(r["status"] == "ok" and r["read_entries"] == r["expect"] for r in rows)
for n in sorted({r["entries"] for r in rows}):
    rs = [r for r in rows if r["entries"] == n]
    def col(f): return [f(r) for r in rs if f(r) is not None]
    def s(name, v, unit="ms"):
        w = min(v) if unit == "%" else max(v) if v else 0
        if v: print(f"  {name:28s} median {st.median(v):9.1f}  worst {w:9.1f} {unit}  (n={len(v)})")
    print(f"entries={n}  (Linux/Xvfb dry run, not the target platform)")
    s("process start -> main", col(lambda r: r["marks_ms"]["main"]))
    s("first frame presented", col(lambda r: r["marks_ms"]["first_present"]))
    s("list shown", col(lambda r: r["marks_ms"]["list_present"]))
    s("list after first frame", col(lambda r: r["list_after_first_ms"]))
    s("list frames after first", col(lambda r: r["frames"]["list_frames_after_first"]), "frames")
    print(f"  list in first two frames    {sum(r['frames']['list_in_first_two_frames'] for r in rs)} of {len(rs)}")
    s("read incl. worker launch", col(lambda r: r["list_ms"]["read"]))
    s("worker -> UI message", col(lambda r: r["list_ms"]["deliver"]))
    s("set_entries", col(lambda r: r["list_ms"]["set_entries"]))
    on_time = [r for r in rs if r["mem"]["timing"] == "on_time"]
    print(f"  memory samples accepted      {len(on_time)} of {len(rs)}")
    s("resident private at 3 s", [r["mem"]["private_kb"] / 1024 for r in on_time], "MiB")
    s("rss at 3 s", [r["mem"]["rss_kb"] / 1024 for r in on_time], "MiB")
    s("private 1 s after list", col(lambda r: r["mem_after_list"]["private_kb"] / 1024), "MiB")
    s("scroll file-row share", col(lambda r: r["scroll"]["file_row_share"] * 100), "%")
    s("scroll cost p95", col(lambda r: r["scroll"]["cost_ms"]["p95"]))
    s("scroll cost p99", col(lambda r: r["scroll"]["cost_ms"]["p99"]))
    s("scroll cost max", col(lambda r: r["scroll"]["cost_ms"]["max"]))
    s("attempted frames <= 8 ms", col(lambda r: r["scroll"]["frac_cost_le_8ms"] * 100), "%")
PY
echo "raw lines: $OUT"
[ -s "$REJ" ] && echo "rejected: $REJ"
true
