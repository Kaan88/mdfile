# S8 lean baseline: result page (prepared, Windows run pending)

Plan: `docs/PLAN.md` section 9, row S8. Code and steps: `spikes/s8-lean/` (`README.md`).
**Status: harness built and dry-run on Linux. No Windows number exists yet. The "Done when" of S8
(section 1 filled with measured Windows numbers, targets restated) is not met.**

## What ran, and what did not

| | Ran? | Where |
|---|---|---|
| Harness: `app_skeleton` copy + `dirlist` rows view, trace marks, memory at 3 s, scripted scroll, one JSON line per run | Built and run | Linux (this container) |
| Generator for 1,000 and 100,000 entries (zero-size files, about 5% folders, 1% dot files, mixed names incl. non-Latin) | Run | Linux |
| Five starts per size under Xvfb, page cache dropped before each (root) | Run | Linux/Xvfb, **dry run, not the target platform** |
| `cfg(windows)` code: process creation time, private bytes, working set | **Written, never compiled** | nowhere |
| `run-windows.ps1` (Warm, Flushed, AfterReboot) | **Written, never executed** (no PowerShell here) | nowhere |
| Any Windows measurement; cold start after reboot; the grid view with thumbnails; 24 MB thumbnail cap | **Not run / not built** | owner's PC |

The app lists the folder with `FolderRead` (worker thread) and `Listing` (sorted by name, hidden
shown), draws plain text rows (22 px, 900 x 600 window, no icons, no thumbnails), and scrolls three
rows per frame with the next frame asked for as soon as the last is presented (uncapped).

## Linux numbers (Linux/Xvfb dry run, not the target platform)

Five starts per size, release build, median and worst of five. Times are from process creation
(10 ms clock resolution on Linux, so "process start to main" is coarse).

| Metric | 1,000 entries | 100,000 entries |
|---|---|---|
| Process start to `main` | 11.9 / 13.9 ms | 12.3 / 15.5 ms |
| Window created (App::start) | 43.1 / 52.6 ms | 53.2 / 66.3 ms |
| First frame presented (empty list) | 52.5 / 64.7 ms | 67.4 / 83.9 ms |
| List shown (first frame after entries arrive) | 61.7 / 76.0 ms | 946.9 / 968.1 ms |
| Folder read, worker thread | 11.3 / 14.1 ms | 597 / 642 ms (cold page cache) |
| `Listing::set_entries`, UI thread | 1.0 / 1.1 ms | 269 / 274 ms |
| Private memory at 3 s | 13.3 / 13.4 MiB | 53.9 MiB |
| RSS at 3 s | 18.4 / 18.5 MiB | 59.0 / 59.1 MiB |
| Scroll frame cost p95 / p99 / max | 1.7 / 2.2 / 3.8 ms | 1.8 / 2.6 / 7.4 ms (worst run 11.3) |
| Frames at 8 ms or less | 100% | 100% |
| Exe (Linux release, stripped, thin LTO) | 6.85 MB | same |

What the dry run does tell us, whatever Windows says:

- **`set_entries` on 100,000 entries is about 270 ms on the UI thread** (sort, lower-cased keys,
  index). It is the one stall in the run: the window cannot react for
  that long when a big folder opens. Plan section 5.3 (the listing model) should say whether the
  sort moves to the worker. Check it on Windows first.
- The first frame does not wait for the listing, and the 1,000-entry list follows it by about 10 ms.
  The target "list in that frame or the next" holds here; at 100,000 it does not (about 0.9 s).
- Scroll cost is far below 8 ms, but this is Xvfb with software rendering of text rows and a CPU
  `softbuffer` present: Windows' `BitBlt` present is the open question.
- 100,000 rows in a plain list use about 54 MiB private on Linux: above the 50 MB target before any
  thumbnails. Windows may differ; the target may need restating.

## Section 1 table, for the owner's run

Linux column is the dry run above; the Windows columns are empty on purpose.

| Target | Number | Measured by | Linux dry run | Windows warm | Windows cold |
|---|---|---|---|---|---|
| First frame, warm, quiet machine | <= 100 ms, 1,000 entries listed in that frame or the next | trace, 5 starts (30 later, from M1) | 52.5 ms first frame, 61.7 ms list shown (median) | | n/a |
| Hand-over | <= 30 ms | launcher path, M1 | not in S8 | not in S8 | n/a |
| First frame, cold (after reboot) | measured; aim <= 300 ms | 5 reboots | page cache dropped, not a reboot: 52.5 ms | n/a | |
| Memory at rest, small folder | <= 30 MB private | 3 s sample | 13.3 MiB | | |
| Memory, 100,000 entries, with thumbnails | <= 50 MB private | generated folder, grid | 53.9 MiB, rows view, no thumbnails | | |
| Scrolling 100,000-entry details list | 95% of frames <= 8 ms | frame timer, scripted wheel | 100% (p95 1.8 ms) | | |
| Exe size | <= 6 MB | release build | 6.85 MB (Linux) | | |
| Search, index service, helper process | not S8 | | | | |

Targets restated: **none yet.** Candidates to decide after the Windows run: the 50 MB row (it
asks for thumbnails, which S8 does not draw), and an added row for the time to show a 100,000
entry list.

## Steps for the owner

Full steps in `spikes/s8-lean/README.md`. In short, on the PC (quiet, on power): `cd
spikes\s8-lean`, `cargo build --release`; `.\run-windows.ps1 -Mode Warm` (generates the folders,
five starts per size); then five times: reboot, wait 2 minutes, `.\run-windows.ps1 -Mode
AfterReboot -Entries 1000`; optionally `-Mode Flushed -RamMap <RAMMap64.exe>` in an
administrator shell. Send back `results\windows-*.jsonl` and the machine's details (CPU, disk,
display scale, Windows build, antivirus). The Windows code may need a small fix on first build.
