# S8 lean baseline

Plan: `docs/PLAN.md` section 9, row S8. Code and steps: `spikes/s8-lean/` (`README.md`).
**Status (2026-12-14)** — Desktop warm runs and the mdview comparison are complete.
The laptop completed Warm, AfterReboot and Flushed at both folder sizes. This supplies
the ten cold starts called for by PLAN §9. The thumbnail grid remains unmeasured.
[Former headless page](s8-lean-baseline.md)

Owner's PC with Windows 11 Pro 26H2, 100% system display scale (96 DPI), Intel Core
i7-14700KF and local NTFS. The build read back immediately after Phase 2 was **26300.10251**.
Phase 1 recorded **26300.10248** and ran while other spikes were compiling.

## What ran, and what did not

| | Ran? | Where |
|---|---|---|
| Harness: `app_skeleton` copy + `dirlist` rows view, trace marks with frame numbers, memory at 3 s and after the list, scripted scroll through file rows, one JSON line per run with a status | Built and run | Linux (this container) |
| Generator for 1,000 and 100,000 entries (zero-size files, about 5% folders, 1% dot files, mixed names incl. non-Latin), built in `<dir>.partial` and renamed when complete | Run | Linux |
| Rejection paths: missing folder (`read_error`, exit 1), wrong count (`count_mismatch`, exit 2), `--timeout-secs 1` (`timeout`, exit 3), generator killed midway (only `.partial` left) | Run once each | Linux |
| Five starts per size under Xvfb, page cache dropped before each (root) | Run | Linux/Xvfb, **dry run, not the target platform** |
| Both release builds, using Cargo defaults | Passed on the first attempt. Zero compile fixes | Windows / MSVC |
| Headless dirlist at both sizes and generation of both window fixtures | Ran, as detailed below | Windows / NTFS |
| Original Phase 1 window smoke (1,000 entries, direct executable launch) | Exit 0, one valid JSON line | Windows |
| Review smoke (one 1,000-entry start via `run-windows.ps1 -Smoke`) | Exit 0, one accepted JSON line, no warm-up | Windows PowerShell 5.1 |
| Re-review rebuild and one 1,000-entry `-Smoke` | Release build passed. Exit 0, one accepted BOM-free JSON line | Windows / MSVC and PowerShell 5.1 |
| Re-review fixture recovery and process cleanup | Verified marked resume, refusal of foreign contents, and adoption after marker removal. A stand-in viewer and child exited with the job verified empty. A simulated kill exception and failed wait were recorded before the series aborted | Windows |
| Review builds and Cargo test targets | Both release builds passed. `cargo test --release` passed with zero tests in both harness binaries | Windows / MSVC |
| Review checks without a window | Both persistent fixtures counted. Protected `-Data` paths refused, unmarked partial preserved, marked partial recovered after interrupt. Even and odd medians checked. Stand-in processes verified timeout, missing or malformed JSON, missing measurement, series shortfall and a nonzero flush exit | Windows |
| mdview comparison script preflight | Resolved mdview 1.3.0, its sibling engine, and the showcase fixture. Preflight records the child `MDV_ENGINE` policy | Windows PowerShell 5.1 |
| Phase 2 Windows Warm and installed mdview comparison | Five accepted starts per size, five mdview starts and five separate mdview scroll runs. Both commands exited 0 | Quiet owner PC, 2026-12-14 |
| Laptop Warm, AfterReboot and Flushed | Five starts per size in each mode. AfterReboot used ten separate boots | Windows 11 laptop, 2026-12-14 |
| Grid view with thumbnails, 24 MB thumbnail cap, and launcher hand-over | Outside this harness | — |

The app shows its first frame, then lists the folder with `FolderRead` (worker thread) and
`Listing` (sorted by name, hidden shown), draws plain text rows (22 px, 900 x 600 window, no icons,
no thumbnails), and scrolls three rows per frame through the file rows with the next frame asked
for as soon as the last is presented (uncapped). A run is valid only with `"status":"ok"`.

The headless harness previously printed 0 for Windows resident memory because it read Linux
`/proc/self/status` only. It now uses the Windows working-set counter via
`GetProcessMemoryInfo` and labels resident memory in MiB. The updated release build also passed.
The original window harness compiled on the first attempt. The review changed its
measurement and validation logic as described below.

## Headless dirlist

Both runs use the toolkit at `745a073`, generated Downloads-style names, 5% directories, 5%
dot-prefixed names, and varied file sizes. A counting allocator measures live heap allocations.
The Linux observations are from two runs on a 4-core Xeon at 2.1 GHz, ext4, 16 GB, on 2026-12-12.
Windows ran once on 2026-12-13, with five post-generation reads per size. Preparation of the
separate 100,000-row window fixture overlapped the headless run. The timed reads use already
generated folders in both environments.

| Metric | Linux 1,000 | Windows 1,000 | Linux 100,000 | Windows 100,000 |
|---|---:|---:|---:|---:|
| Warm read, median of 5 | 1.2 ms | 1.3 ms (1.2–1.5) | 148 ms | 116.0 ms (107.6–132.5) |
| Heap held by `Vec<Entry>` | 0.18 MB (185 B/entry) | 0.41 MB (413 B/entry) | 22.0 MB (220 B/entry) | 44.55 MB (446 B/entry) |
| `Listing::set_entries` (keys, index, name sort and view) | 2.0 ms | 1.6 ms | 424–437 ms | 291.3 ms |
| Additional `Listing` heap | 0.16 MB | 0.16 MB (160 B/entry) | 14.0 MB (139 B/entry) | 13.95 MB (139 B/entry) |
| Descending sort, size / modified / kind / name | 0.2 / 1.4 / 1.8 / 1.7 ms | 0.1 / 0.2 / 1.0 / 1.3 ms | 112–127 / 144–172 / 340–401 / 371–373 ms | 103.3 / 30.6 / 203.9 / 247.6 ms |
| Filter for `report` | <0.1 ms | 0.0 ms (75 shown) | 7–8 ms | 2.0 ms (7,500 shown) |
| Process resident memory after listing | 2.8 MiB | 5.9 MiB | 43.7 MiB | 67.2 MiB |
| Estimated compact entries (names in one arena, integer fields) | 0.05 MB | 0.05 MB | 5.2 MB | 5.17 MB (52 B/entry) |

The Windows `Entry` heap total includes a full path per entry and used a long job-specific
scratch path. Keep the fixture path in mind when comparing it to the Linux allocation. The
additional listing heap was about 14 MB on both systems. The 100,000-entry build and re-sorts
support the planned F1b sort off the UI thread. F1b should account for the lower-case names and
the path index alongside the compact entries. Headless resident memory is the working set on
Windows. PLAN §1 uses private bytes from a window process for its memory targets.

## Latest Windows smoke

One `-Smoke` start with the persistent 1,000-entry fixture and no warm-up. This is a harness
check on a loaded machine. [Latest raw JSON line](../../spikes/s8-lean/results/windows-smoke-20261212-233046-215-ce1ade52.jsonl) ·
[Earlier review smoke](../../spikes/s8-lean/results/windows-smoke-20261212-231537-169-65ec8a6c.jsonl)

| Field | Windows smoke |
|---|---:|
| Status / exit | `ok` / 0 |
| Process creation to first visible present / list visible | 89.3 / 100.2 ms |
| List after first visible frame | 11.0 ms, frame 2 versus first frame 1 |
| Read incl. worker launch / `set_entries` | 1.3 / 1.0 ms |
| At-rest sample time from process creation | 3,000.2 ms |
| Private commit / working set at that sample | 10,428,416 / 26,910,720 bytes (9.95 / 25.66 MiB) |
| Scroll through file rows | 2,147 successes in 2,147 attempts, 100% file rows |
| Failed present attempts, whole run / scroll | 0 / 0 |
| Scroll draw-through-present p95 / p99 / max | 1.544 / 1.903 / 4.139 ms |
| Scroll attempts ≤ 8 ms | 100% |
| Windows stripped release exe | 3,211,776 bytes (3.212 MB) |

The revised harness pairs the process-age clock with a monotonic reading, retries if the pair
spans more than 1 ms, and schedules the at-rest sample from the resulting process start.
It rejects missing clock or memory measurements. Both launchers retain early and late
memory samples in the raw output and show 3 s memory figures only within ±100 ms of process
creation plus 3 s. Scroll cost percentiles use successful visible presents. The PLAN
percentage includes all attempted scroll frames, counting failed presents as misses.
The harness rejects a scroll with zero successes or more than 1% misses. The host's
Windows softbuffer path cannot independently confirm that GDI delivered the pixels.

The runner uses a unique series ID per invocation, the arithmetic mean for an even-count
median, and a 75 s launcher timeout. Timeouts, missing or malformed JSON and missing
measurements are rejected in BOM-free JSONL. The runner records termination errors and
aborts if the child remains live or exit cannot be confirmed by the deadline. Flushed
mode checks each RAMMap exit before starting the harness. The mdview launcher starts its
viewer inside a private Windows job and verifies the entire job is empty before continuing.
The generator resumes a marked
partial after checking the exact deterministic names, entry types and empty contents.
It adopts a complete markerless partial left before the final rename. Unexpected entries
cause refusal without changing fixture contents. The runner refuses drive roots, the user
profile, Documents and Desktop as `-Data`.

## Original Phase 1 Windows smoke

One direct start against the generated 1,000-entry folder. It showed all 1,000 entries, sampled
memory and completed three seconds of internal scroll. The trace starts at process creation.
[Raw JSON line](../../spikes/s8-lean/results/windows-phase1-smoke.jsonl)

| Field | Windows smoke |
|---|---:|
| Status / exit | `ok` / 0 |
| Process creation to first visible present / list visible | 312.5 / 345.0 ms |
| List after first visible frame | 32.5 ms, frame 3 versus first frame 1 |
| Read incl. worker launch / `set_entries` | 1.9 / 1.1 ms |
| Private commit / working set at 3 s after `main` | 13,545,472 / 30,134,272 bytes (12.92 / 28.74 MiB) |
| Scroll through file rows | 2,349 frames, 100% file rows |
| Scroll draw-through-present p95 / p99 / max | 1.377 / 2.144 / 20.812 ms |
| Scroll frames ≤ 8 ms | 99.57% |
| Windows stripped release exe | 3,208,704 bytes (3.209 MB) |

## Changes after the review of `d48fa38`

| Review finding | Change |
|---|---|
| P1: the 3 s timer ended the run, so a listing slower than 3 s exited "successfully" with no list and no scroll | Memory is sampled by its own timer and no longer ends anything. The scroll starts only when the list is shown and both memory samples (3 s, and 1 s after the list) are in. A separate `--timeout-secs` (default 60) ends the run with `status: timeout` and exit code 3 |
| P1: a partial generated folder was accepted; an unreadable folder became an empty list | `s8-gen` builds in `<dir>.partial`, checks each create and the final count, and renames only then; it refuses an existing folder. The app uses `take_checked()` (`read_error`) and `--expect N` (`count_mismatch`). Both runners check the generator's exit code, count an existing folder, pass `--expect`, and set aside any run that is not `ok` |
| P2: `read` included message delivery; `set_entries` included a second rebuild | The worker's wake stamps completion. `read` includes launching the worker, and `deliver` measures the hop to the UI thread. `set_show_hidden(true)` is set on the empty list in `main`, so `set_entries` is the only rebuild |
| P2: `AfterReboot` ran both sizes and could repeat in one boot | One `-Entries` value is required; the boot time is written to `results\afterreboot-boots.txt` before the start and a second run in that boot is refused. This mode no longer generates or counts the folder (either would warm the cache); the app's `--expect` still checks it |
| P2: timestamps cannot say which frame showed the list | The frame numbers of the first frame and of the list frame are recorded (`frames`) |
| P3: about 99% of 100,000-entry scroll frames drew only folders | The scroll starts at the first file row and stays in the file rows; `file_row_share` reports it (100% in every run below) |
| PLAN section 1 start rule: the read started before the first frame | The read starts in `presented`, after the first frame is on screen |

## Linux numbers (Linux/Xvfb dry run, not the target platform)

Five starts per size, release build, page cache dropped before each, median and worst of five, all
ten `ok` (`spikes/s8-lean/results/linux-20261210-224135.jsonl`). Times are from process creation
(10 ms clock resolution on Linux, so "process start to main" is coarse). This container is not the
one the first dry run used, so the change from those numbers is not the harness's alone; the
earlier file (`linux-20261210-221926.jsonl`, the pre-review harness) is kept only for the record.

| Metric | 1,000 entries | 100,000 entries |
|---|---|---|
| Process start to `main` | 10.0 / 14.0 ms | 7.1 / 12.6 ms |
| First frame presented (empty list; the read starts here) | 44.5 / 50.3 ms | 43.1 / 44.0 ms |
| List shown | 55.5 / 62.3 ms | 630 / 661 ms |
| List frame minus first frame | 2 / 2 | 2 / 2 |
| Folder read incl. worker launch | 4.1 / 5.4 ms | 387 / 415 ms (cold page cache) |
| Worker to UI thread | 0.0 / 0.1 ms | 0.1 / 0.1 ms |
| `Listing::set_entries`, UI thread, alone | 0.7 / 0.8 ms | 197 / 201 ms |
| Resident private memory at 3 s after `main` (and 1 s after the list) | 13.3 / 13.4 MiB | 48.6 / 48.7 MiB |
| RSS at 3 s after `main` | 18.4 / 18.5 MiB | 53.8 / 53.9 MiB |
| Scroll frame cost, medians of per-run p95 / p99 / maxima, file rows | 1.2 / 1.6 / 3.8 ms | 1.5 / 2.0 / 6.4 ms |
| Worst per-run scroll maximum (slowest frame across all five runs) | 7.3 ms | 10.4 ms |
| Frames at 8 ms or less | 100% | 100% (worst run 99.9%) |
| Exe (Linux release, stripped, thin LTO) | 6.86 MB | same |

What the dry run tells us, whatever Windows says:

- **`set_entries` on 100,000 entries is about 200 ms on the UI thread** (sort, lower-cased keys,
  index), measured alone now. PLAN section 5.3 already moves sorting off the UI thread above about
  20,000 entries (M1, toolkit F1b), so this confirms a planned change rather than asking for one.
- **The Linux dry run missed the PLAN §1 frame requirement in all five 1,000-entry starts.**
  It presented frame 1 first and listed rows in frame 3 in all ten archived runs across both
  sizes. At 1,000 entries, the timestamp gap was 9.8–12.0 ms, inside the separate
  16.7 ms diagnostic in all five. The 1,000-entry median first frame was 44.5 ms and the median
  list time was 55.5 ms.
- Scroll cost through file rows is far below 8 ms, but this is Xvfb with software rendering of text
  rows and a CPU `softbuffer` present: Windows' `BitBlt` present is the open question.
- The Linux plain 100,000-row list used **48.6 MiB (about 51.0 MB) of resident private memory**
  from `smaps_rollup`. Phase 2 measured Windows private commit separately. The grid with
  thumbnails still needs its own measurement.
- Without streaming (F1b), "first usable rows" and "complete listing" are the same moment, so the
  new 100,000-entry row in PLAN section 1 gets one number from S8 (list shown) until streaming
  exists.

## Phase 2 on Windows

The owner ran these commands from `spikes\s8-lean` on **2026-12-14, 11:52–11:54 TRT (UTC+3)**.
No Cargo or rustc process had run for at least 60 s before the series, and the owner stayed
off the PC. Both commands exited 0.

```powershell
.\run-windows.ps1 -Mode Warm -Runs 5 -Data $env:LOCALAPPDATA\mdfile-spikes\s8-data
.\run-mdview.ps1 -Runs 5 -ScrollSteps 300
```

S8 recorded five measured starts per size after one discarded warm-up per size. Each run
listed the expected entry count and then scrolled file rows for three seconds in a 900 × 600
text-only window. mdview recorded five startup/memory runs and five separate 300-frame
scroll runs, with a warm-up for each. The desktop series measured warm starts. RAMMap was
unavailable on the desktop. The grid, hand-over, search and service/helper
targets were outside the measured workload.

| S8 metric (median / worst of five, unless noted) | 1,000 entries | 100,000 entries |
|---|---:|---:|
| Process creation → first visible present | 55.7 / 66.2 ms | 54.8 / 78.4 ms |
| Process creation → first usable rows and complete sorted listing | 70.9 / 75.4 ms | 247.3 / 289.0 ms |
| First visible present → rows visible | 15.3 / 20.7 ms | 192.6 / 210.7 ms |
| First frame / rows frame | 1 / 2 in all five | 1 / 3 in all five |
| List in first frame or next | 5/5 | 0/5 (diagnostic at this size) |
| List gap within 16.7 ms (60 Hz diagnostic) | 3/5 | 0/5 |
| Read incl. worker launch | 1.0 / 1.2 ms | 73.4 / 77.6 ms |
| Worker → UI delivery | 1.1 / 1.5 ms | 0.1 / 0.1 ms |
| `Listing::set_entries` on UI thread | 0.6 / 0.6 ms | 115.8 / 129.5 ms |
| Listing ready → visible present (derived from trace marks) | 12.6 / 18.1 ms | 3.1 / 3.1 ms |
| Private commit at 3 s | 10.0 / 10.1 MiB | 54.9 / 55.0 MiB |
| Working set at 3 s | 25.2 / 25.2 MiB | 65.5 / 65.6 MiB |
| Scroll draw-through-present p95 | 0.8 / 2.3 ms | 2.3 / 2.6 ms |
| Scroll draw-through-present p99 | 1.4 / 4.6 ms | 4.7 / 4.8 ms |
| Scroll draw-through-present max | 2.5 / 12.2 ms | 11.1 / 13.6 ms |
| Scroll attempts ≤ 8 ms (lowest of five) | 99.874% | 99.802% |
| Reported present failures (all five) | 0 | 0 |
| Stripped release exe | 3,211,776 bytes (3.212 MB) | same exe |

At 100,000 entries, `set_entries` takes about 60% of the median post-first-frame gap, and
reading takes about 38%. The trace reports `set_entries` as one UI-thread stage covering
sort, lower-case keys, the index and the view rebuild. It cannot isolate sort cost.
The UI presents rows once the entire sorted listing is ready, so the first-usable and
complete-list timestamps coincide. Frame 3 missed the two-frame diagnostic in all five
100,000-entry runs. PLAN §1 applies its two-frame requirement to 1,000 entries only.

### mdview comparison

| mdview 1.4.0, five measured runs | Median | Range |
|---|---:|---:|
| First hidden present, app trace | 127.7 ms | 122.8–130.2 ms |
| First visible present, app trace | 132.7 ms | 127.8–134.4 ms |
| Viewer private commit at 3 s | 25.90 MiB | 25.68–26.11 MiB |
| Viewer working set at 3 s | 44.71 MiB | 44.60–44.90 MiB |
| Scroll own-work p90 | 2.92 ms | 2.53–3.03 ms |
| Scroll own-work max | 43.77 ms | 34.89–44.93 ms |
| Scroll OS-present mean | 0.36 ms | 0.32–0.41 ms |

The installed viewer opened the showcase Markdown document with `--no-session --behind`
and scratch settings. The scroll trace reports a 1280 × 800 surface. It exercised Markdown
layout, painting and compositing, while S8 enumerated a directory and drew plain text rows
without icons or thumbnails. S8 traces from Windows process creation through a host-reported
visible present. mdview traces from early in `app::run` and logs its visible mark after an
unchecked present. Both memory samples use process creation, with mdview reporting the
viewer process only. mdview's scroll percentiles cover its own work and report OS present
separately as a mean. S8's percentiles include present. The results describe the measured
workloads and do not establish an equivalent-workload speed or scroll ranking.

### Raw-data checks

The saved logs contain ten accepted S8 starts, five mdview starts and five mdview scroll
records of 300 frames each, with no rejection files for either series. S8 entry counts,
frame order and attempted-frame accounting reconcile. All 15 startup memory samples were
within the ±100 ms window. S8 was sampled at 3,000.1–3,000.7 ms and mdview at
3,002.6–3,011.3 ms. Some timestamp differences vary by 0.1 ms when recomputed from the
printed marks because each field is rounded independently.

The comparison metadata identifies the installed mdview as **1.4.0**, while Phase 1
preflight saw **1.3.0**. The Phase 2 viewer is 11,784,192 bytes and its sibling engine is
26,531,840 bytes. The logs show zero engine jobs at first frame and zero through the
page-refined marks. The run establishes the installed package sizes and viewer-process
measurements, with engine rendering and memory costs unmeasured. The older 76.9 ms
figure cited in PLAN §1 belongs to a separate mdview measurement. At 1,000 entries,
two starts crossed the 16.7 ms diagnostic while still showing the list in frame 2.

[Warm S8 JSONL](../../spikes/s8-lean/results/windows-warm-20261214-085237-545-4b38817e.jsonl) ·
[mdview install metadata](../../spikes/s8-lean/results/mdview-20261214-085352-108/install.json) ·
[mdview startup JSONL](../../spikes/s8-lean/results/mdview-20261214-085352-108/start.jsonl) ·
[mdview scroll JSONL](../../spikes/s8-lean/results/mdview-20261214-085352-108/scroll.jsonl)

## Laptop follow-up

On 2026-12-14 the owner ran S8 from `C:\mdfile-s8` on a Windows 11 laptop identified by
the owner as an Intel Core i7-6700HQ. The artifacts establish the 3,211,776-byte executable
size but do not verify the CPU model or binary identity beyond that size. AC power is
logged for all ten AfterReboot starts. The Warm and Flushed logs do not record AC
status. Exact Windows version/build and display scale were not recorded. Each mode
had five measured starts per size. Warm also ran one discarded warm-up per size.
AfterReboot alternated sizes with one start per boot. Boots 1–6 ran at 13:02–13:18 UTC.
After one bootloader hang and an owner restart, boots 7–10
ran at 16:33–16:43 UTC using automatic logon and a two-minute logon-task delay.

Flushed ran in an elevated scheduled task and ran RAMMap64 with `-Ew -Es -Em -Et -E0`
before each start. The first attempt stopped before launching a benchmark because the
runner's `IsInRole('Administrator')` check rejected the elevated task. The coordinating
session (Claude) changed it to
`IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)` in the laptop kit
and repository runner, then completed the series.

Each pair is **median / worst of five**, except where marked. Timings are in milliseconds.

| Mode | Entries | First frame | List shown | List after first frame | Read incl. worker launch | `set_entries` | Private commit at 3 s (MiB) | Rows in first two frames |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Warm | 1,000 | 99.8 / 101.5 | 123.4 / 125.9 | 22.1 / 26.0 | 3.5 / 4.3 | 1.7 / 2.0 | 8.36 / 8.40 | 1/5 |
| Warm | 100,000 | 98.5 / 104.5 | 649.7 / 674.4 | 545.2 / 579.3 | 190.2 / 217.8 | 331.5 / 353.0 | 53.34 / 53.37 | 0/5 |
| AfterReboot | 1,000 | 122.3 / 169.7 | 228.3 / 248.1 | 82.1 / 118.2 | 39.0 / 61.5 | 1.9 / 2.6 | 8.36 / 8.37 | 0/5 |
| AfterReboot | 100,000 | 119.5 / 123.5 | 2,222.2 / 2,534.4 | 2,121.8 / 2,411.3 | 1,701.6 / 1,944.5 | 403.6 / 457.7 | 53.34 / 53.45 | 0/5 |
| Flushed | 1,000 | 1,142.7 / 1,753.6 | 1,263.0 / 1,954.5 | 120.3 / 200.9 | 30.3 / 47.6 | 1.5 / 1.6 | 8.35 / 8.37 | 0/5 |
| Flushed | 100,000 | 984.6 / 1,303.6 | 3,554.3 / 4,120.8 | 2,598.1 / 2,965.1 | 2,270.8 / 2,685.6 | 290.9 / 376.3 | 32.04 / 34.56 (n=4, before rows) | 0/5 |

- **1,000 entries.** The laptop met both warm startup conditions in 1/5 starts versus
  5/5 on the desktop. After reboot every list appeared in frame 3. All ten laptop
  after-reboot first frames met the ≤ 300 ms aim. Nine were under 150 ms. The first
  1,000-entry start took 169.7 ms.
- **100,000 entries.** Warm complete-list worst was 674.4 ms on the laptop versus
  289.0 ms on the desktop, missing the current 300 ms warm target on every laptop
  run. S8 displays the first usable rows when the complete sorted list is ready,
  so the 150 ms streamed-row target needs an M1 measurement. After reboot the
  median read rose from 190.2 ms warm to 1,701.6 ms, about 80% of the post-first-frame
  gap. Flushed raised the median read further to 2,270.8 ms. The cache-sensitive
  read stage dominated the cold wait. The trace has no disk counters to partition
  enumeration time further. Flushed median first frame was 1,142.7 ms at 1,000 entries
  and 984.6 ms at 100,000, versus 122.3 ms and 119.5 ms after reboot. The series did
  not isolate RAMMap's own effect.
- **Memory and scroll.** Warm and after-reboot small-folder private commit stayed under
  30 MB. The large plain list used about 53.3 MiB (55.9 MB) once loaded, versus
  54.9 MiB on the desktop. After-reboot working set at 3 s was 25.08 / 25.08 MiB
  at 1,000 entries and 64.48 / 64.53 MiB at 100,000 (median / worst).
  For large Flushed runs, one 3 s memory sample was late
  (3,339.3 ms) and was excluded from the 3 s column. The other four were taken
  before the list appeared. One second after the list appeared, large Flushed
  private commit was 53.34 / 53.36 MiB median / worst (n=5). In all three modes
  at least 99.5% of attempts in every 100,000-entry run took ≤ 8 ms, despite a
  slowest after-reboot frame of 86.3 ms.

All 30 measured laptop starts reported `ok`, the expected entry count and zero present
failures. The ten laptop boot keys match `afterreboot-boots.txt` in order. The
`afterboot-state.txt` sizes and statuses also match. Cold starts were recorded
at 2.3–2.5 minutes of uptime. The separate desktop JSONL at the results root
was labelled `cold=reboot` and reported `ok` at 908.6 minutes of uptime, so it
was excluded. Laptop mdview, thumbnail-grid memory and an independent external
first-frame timestamp were not measured.

[Warm JSONL](../../spikes/s8-lean/results/laptop/windows-warm-20261214-125811-914-9c914989.jsonl) ·
[AfterReboot log](../../spikes/s8-lean/results/laptop/afterboot.log) ·
[Laptop boot ledger](../../spikes/s8-lean/results/laptop/afterreboot-boots.txt) ·
[Flushed JSONL](../../spikes/s8-lean/results/laptop/windows-flushed-20261214-164459-479-595b81ca.jsonl) ·
[Flushed log](../../spikes/s8-lean/results/laptop/flushed.log)

## PLAN §1 measurements

Windows results cover the desktop warm series and laptop runs above. The size and
memory budgets use decimal MB.

| PLAN §1 target | Measured Windows result | Verdict |
|---|---|---|
| Warm first frame ≤ 100 ms, with 1,000 entries in that frame or the next | Desktop 55.7 / 66.2 ms median / worst, rows in frame 2 in all five. Laptop 99.8 / 101.5 ms, rows in frame 2 once | Desktop 5/5, laptop 1/5. PLAN calls for 30 from M1 |
| Hand-over ≤ 30 ms | No running-instance hand-over in the harness | Unmeasured |
| Cold first frame, initial aim ≤ 300 ms, owner goal ~150 ms | Laptop AfterReboot first frame 122.3 / 169.7 ms at 1,000, 119.5 / 123.5 ms at 100,000 (median / worst) | 10/10 within 300 ms, 9/10 under 150 ms. Desktop cold and independent external timestamp unmeasured |
| 100,000 entries, quiet warm ≤ 150 ms median to first streamed rows and ≤ 300 ms worst to complete list | Warm list shown 247.3 / 289.0 ms desktop, 649.7 / 674.4 ms laptop (median / worst). Laptop AfterReboot 2,222.2 / 2,534.4 ms | Warm complete-list target met on desktop, missed on laptop. Streaming unmeasured |
| Small-folder memory at 3 s ≤ 30 MB private commit | Desktop warm 10.0 MiB median (10.52 MB). Laptop 8.36 MiB warm and after-reboot | Met in all measured starts |
| 100,000-entry grid with thumbnails ≤ 50 MB private commit | Plain details list used 54.9 MiB median (57.56 MB) desktop warm and 53.34 MiB (55.9 MB) laptop warm and after reboot | Plain details exceeded 50 MB once loaded. Thumbnail grid unmeasured |
| 100,000-entry details scroll, at least 95% of attempts ≤ 8 ms | Lowest desktop warm 99.802%. Lowest laptop warm 99.907%, after reboot 99.794%, Flushed 99.526% | Met in all measured runs |
| Single release exe ≤ 6 MB, no runtime | One 3.212 MB release exe ran on the owner's PC | Size met. Clean-machine runtime check unrun |
| Warm search first rows ≤ 50 ms | No index queries in S8 | Unmeasured |
| Index service idle exit, separate active memory, first saved-index query ≤ 2 s | No index service in S8 | Unmeasured |
| Shell helper launch on first right-click, idle exit at 5 min | No shell helper in S8 | Unmeasured |

## Proposed PLAN follow-ups

- Keep the 1,000-entry warm rule, the 95% scroll rule and the 6 MB exe cap. Retain the
  300 ms cold aim for the five after-reboot measurements.
- For 100,000 local entries on a quiet warm machine, PLAN now specifies **≤ 150 ms
  median to first usable streamed rows** and **≤ 300 ms worst to the complete sorted listing**.
  Desktop Warm medians were 127.5 ms to read completion from process creation,
  115.8 ms in UI-thread `Listing::set_entries` and 247.3 ms to the list shown. Laptop
  Warm medians were 291.5 ms, 331.5 ms and 649.7 ms, respectively. The desktop read
  timing supports 150 ms as an engineering objective if usable rows can be shown
  before full listing preparation finishes. The harness measured both row milestones
  together, so streaming needs its own measurement. The 300 ms limit rounds up the
  desktop's 289.0 ms worst of five. The laptop's 674.4 ms warm worst shows how much
  this baseline depends on the machine. Track both milestones separately from the
  1,000-entry two-frame rule.
- Keep the 50 MB grid budget pending a grid measurement. Move listing preparation off the
  UI thread in F1b, compact entries along with normalized-name keys and the path index,
  then remeasure plain details and the grid with its 24 MB thumbnail cap. The 100,000-entry
  plain baseline already needs about 7.6 MB less private commit just to reach 50 MB.

## Remaining cold runs

The laptop supplied five cold starts per size. A desktop cold series remains unmeasured.
To repeat on a machine with prepared fixtures, log in after each reboot, wait two minutes
and run this once from `spikes\s8-lean`:

```powershell
$data = Join-Path $env:LOCALAPPDATA 'mdfile-spikes\s8-data'
.\run-windows.ps1 -Mode AfterReboot -Entries 1000 -Data $data
```

Measuring 100,000 entries after reboot takes five additional boots with `-Entries 100000`.
Flushed mode needs RAMMap and an administrator shell.
