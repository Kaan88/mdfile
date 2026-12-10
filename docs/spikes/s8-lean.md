# S8 lean baseline: result page (prepared, Windows run pending)

Plan: `docs/PLAN.md` section 9, row S8. Code and steps: `spikes/s8-lean/` (`README.md`).
**Status: harness built and dry-run on Linux. No Windows number exists yet. The "Done when" of S8
(section 1 filled with measured Windows numbers, targets restated) is not met.**

## What ran, and what did not

| | Ran? | Where |
|---|---|---|
| Harness: `app_skeleton` copy + `dirlist` rows view, trace marks with frame numbers, memory at 3 s and after the list, scripted scroll through file rows, one JSON line per run with a status | Built and run | Linux (this container) |
| Generator for 1,000 and 100,000 entries (zero-size files, about 5% folders, 1% dot files, mixed names incl. non-Latin), built in `<dir>.partial` and renamed when complete | Run | Linux |
| Rejection paths: missing folder (`read_error`, exit 1), wrong count (`count_mismatch`, exit 2), `--timeout-secs 1` (`timeout`, exit 3), generator killed midway (only `.partial` left) | Run once each | Linux |
| Five starts per size under Xvfb, page cache dropped before each (root) | Run | Linux/Xvfb, **dry run, not the target platform** |
| `cfg(windows)` code: process creation time, private bytes, working set | **Written, never compiled** | nowhere |
| `run-windows.ps1` (Warm, Flushed, AfterReboot) | **Run on Linux only**, with PowerShell 7.4 for Linux, a stub for the boot time and a wrapper for the exe: Warm, AfterReboot's one-value and once-per-boot refusals, a 999-entry folder rejected in both modes. Never run on Windows; Flushed (RAMMap) not run at all | Linux |
| Any Windows measurement; cold start after reboot; the grid view with thumbnails; 24 MB thumbnail cap | **Not run / not built** | owner's PC |

The app shows its first frame, then lists the folder with `FolderRead` (worker thread) and
`Listing` (sorted by name, hidden shown), draws plain text rows (22 px, 900 x 600 window, no icons,
no thumbnails), and scrolls three rows per frame through the file rows with the next frame asked
for as soon as the last is presented (uncapped). A run is valid only with `"status":"ok"`.

## Changes after the review of `d48fa38`

| Review finding | Change |
|---|---|
| P1: the 3 s timer ended the run, so a listing slower than 3 s exited "successfully" with no list and no scroll | Memory is sampled by its own timer and no longer ends anything. The scroll starts only when the list is shown and both memory samples (3 s, and 1 s after the list) are in. A separate `--timeout-secs` (default 60) ends the run with `status: timeout` and exit code 3 |
| P1: a partial generated folder was accepted; an unreadable folder became an empty list | `s8-gen` builds in `<dir>.partial`, checks each create and the final count, and renames only then; it refuses an existing folder. The app uses `take_checked()` (`read_error`) and `--expect N` (`count_mismatch`). Both runners check the generator's exit code, count an existing folder, pass `--expect`, and set aside any run that is not `ok` |
| P2: `read` included message delivery; `set_entries` included a second rebuild | The worker's wake stamps the time on the worker: `read` is the worker alone, `deliver` the hop to the UI thread. `set_show_hidden(true)` is set on the empty list in `main`, so `set_entries` is the only rebuild |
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
| Frames between first frame and list frame (by number) | 2 / 2 | 2 / 2 |
| Folder read, worker only | 4.1 / 5.4 ms | 387 / 415 ms (cold page cache) |
| Worker to UI thread | 0.0 / 0.1 ms | 0.1 / 0.1 ms |
| `Listing::set_entries`, UI thread, alone | 0.7 / 0.8 ms | 197 / 201 ms |
| Private memory at 3 s (and 1 s after the list) | 13.3 / 13.4 MiB | 48.6 / 48.7 MiB |
| RSS at 3 s | 18.4 / 18.5 MiB | 53.8 / 53.9 MiB |
| Scroll frame cost p95 / p99 / max, file rows | 1.2 / 1.6 / 3.8 ms | 1.5 / 2.0 / 6.4 ms (worst run max 10.4) |
| Frames at 8 ms or less | 100% | 100% (worst run 99.9%) |
| Exe (Linux release, stripped, thin LTO) | 6.86 MB | same |

What the dry run tells us, whatever Windows says:

- **`set_entries` on 100,000 entries is about 200 ms on the UI thread** (sort, lower-cased keys,
  index), measured alone now. PLAN section 5.3 already moves sorting off the UI thread above about
  20,000 entries (M1, toolkit F1b), so this confirms a planned change rather than asking for one.
- **"Listed in that frame or the next" is checked by time, not by frame number (open default,
  2026-12-10; revisit with the Windows numbers).** The list must be on screen within one refresh
  interval, 16.7 ms at 60 Hz, of the first frame presented: `list_after_first_ms` and
  `list_within_refresh` in each JSON line. Frame numbers stay recorded as data. At 1,000 entries
  the gap is 9.8 to 12.0 ms in all five runs, so it passes here. By frame number it would not: the
  first frame is frame 1 and the list frame is frame 3 in all ten runs, one frame between,
  probably the redraw that `Event::Focus` asks for (not checked).
- With the read after the first frame (the start rule), the 1,000-entry list is shown at about
  55 ms, inside the 100 ms first-frame target here.
- Scroll cost through file rows is far below 8 ms, but this is Xvfb with software rendering of text
  rows and a CPU `softbuffer` present: Windows' `BitBlt` present is the open question.
- 100,000 rows in a plain list use about 49 MiB private on Linux, just under the 50 MB row, before
  any thumbnails. The compact entry of PLAN section 5.3 should lower it a good deal.
- Without streaming (F1b), "first usable rows" and "complete listing" are the same moment, so the
  new 100,000-entry row in PLAN section 1 gets one number from S8 (list shown) until streaming
  exists.

## Section 1 table, for the owner's run

Linux column is the dry run above; the Windows columns are empty on purpose.

| Target | Number | Measured by | Linux dry run | Windows warm | Windows cold |
|---|---|---|---|---|---|
| First frame, warm, quiet machine | <= 100 ms, 1,000 entries listed in that frame or the next | trace, 5 starts (30 later, from M1) | 44.5 ms first frame, 55.5 ms list shown; list 9.8–12.0 ms after the first frame, within 16.7 ms in 5 of 5 (frame 3) | | n/a |
| Hand-over | <= 30 ms | launcher path, M1 | not in S8 | not in S8 | n/a |
| First frame, cold (after reboot) | measured; aim <= 300 ms | 5 reboots | page cache dropped, not a reboot: 44.5 ms | n/a | |
| Listing a 100,000-entry folder (new row) | measured: first usable rows, and complete | trace marks | 630 ms list shown (both, no streaming yet) | | |
| Memory at rest, small folder | <= 30 MB private | 3 s sample | 13.3 MiB | | |
| Memory, 100,000 entries, with thumbnails | <= 50 MB private | generated folder, grid | 48.6 MiB, rows view, no thumbnails | | |
| Scrolling 100,000-entry details list | 95% of frames <= 8 ms | frame timer, scripted wheel, file rows | 100% (p95 1.5 ms) | | |
| Exe size | <= 6 MB | release build | 6.86 MB (Linux) | | |
| Search, index service, helper process | not S8 | | | | |

Targets: the 50 MB and 6 MB rows stay as they are until the Windows release numbers exist (the
compact entry of section 5.3 should lower memory). One row was added to PLAN section 1: listing a
100,000-entry folder, measured as first usable rows and complete listing, its aim to be set from
the Windows run.

## Steps for the owner

Full steps in `spikes/s8-lean/README.md`. In short, on the PC (quiet, on power): `cd
spikes\s8-lean`, `cargo build --release`; `.\run-windows.ps1 -Mode Warm` (generates the folders,
five starts per size); then five times: reboot, wait 2 minutes, `.\run-windows.ps1 -Mode
AfterReboot -Entries 1000` (one size per boot; a second run in the same boot is refused); optionally `-Mode Flushed -RamMap <RAMMap64.exe>` in an
administrator shell. Send back `results\windows-*.jsonl` and the machine's details (CPU, disk,
display scale, Windows build, antivirus), and the `*.rejected.jsonl` files if any appear. The
Windows code may need a small fix on first build.
