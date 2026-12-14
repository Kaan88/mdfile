# S8 lean baseline (throwaway)

`app_skeleton` of markdown-shared-rs (pinned commit `745a073`) with a folder listed by `dirlist`
in a plain rows view. It records the first-frame trace, memory at 3 s and the cost of successful
scripted scroll presents. The result page and PLAN §1 table are in `docs/spikes/s8-lean.md`.

Files: `src/main.rs` (the app), `src/bin/gen.rs` (folder generator), `run-windows.ps1` (Windows
measurements), `run-mdview.ps1` (installed mdview comparison), `run-linux.sh` (dry run),
and `results/` (raw results).

## What a run prints

One line of JSON on stdout when it ends (about 6.5 s after start: 3 s to the memory sample, then
3 s of scrolling).

**A run counts only with `"status":"ok"` and exit code 0.** It is complete when the listing
arrived and was shown, memory was sampled at 3 s and again 1 s after the list was shown, and the
scroll ran; the scroll waits for all of that, however long the folder takes. Otherwise:

| status | exit | meaning |
|---|---|---|
| `read_error` | 1 | the folder could not be opened (`take_checked`), or the read could not start |
| `count_mismatch` | 2 | the read gave another number of entries than `--expect N` |
| `timeout` | 3 | `--timeout-secs` (default 60) passed first; `error` names the stage it waited for |
| `closed` | 4 | the window was closed during the run |
| (no line) | 5 | the loop ended without a result |
| `clock_error` | 6 | the process creation clock could not be aligned |
| `memory_error` | 7 | a required memory counter was unavailable |
| `present_error` | 8 | the scroll had zero successful visible presents or more than 1% misses |

Fields:

- `marks_ms`: milliseconds since the process was created: `main`, `window` (App::start, window
  exists, hidden), `first_draw`, `first_present` (first frame the host reports as ok and on
  screen), `read_start` (the folder read starts: **after** the first frame, as PLAN section 1's
  start rule asks), `read_done` (the worker finished), `list_ready` (entries are in the Listing),
  `list_present` (first frame shown after that).
- `frames` gives `first_present`, `list_present` and `list_frames_after_first`. PLAN §1 uses
  `list_in_first_two_frames`, true when the frame-number gap is 0 or 1. The time gap
  `list_after_first_ms` and `list_within_refresh` (one 60 Hz refresh interval) are diagnostics.
- In `list_ms`, `read` includes launching the worker and ends at the worker's completion stamp.
  `deliver` covers the time from completion to the UI thread taking the result, and
  `set_entries` (sort and index on the UI thread, alone: hidden entries are switched on before any
  entry arrives, so there is no second rebuild).
- `read_entries` (what the read gave), `entries` (in the list), `folders`, `expect`.
- `mem` is scheduled for 3 s after process creation. `mem_after_list` is scheduled 1 s after the list was
  first shown, so a slow big folder still has a sample with its rows loaded. Windows:
  `private_bytes` (`PrivateUsage`, mdview's "private") and `working_set_bytes`. Linux:
  `private_kb` (smaps_rollup Private_Clean + Private_Dirty, in KiB) and `rss_kb` in KiB.
  `peak` is the process peak. A missing required sample invalidates the run.
  The 3 s summaries use only samples within ±100 ms of the target. Other samples keep their
  values and `timing` flag in the raw row.
- `scroll` covers successful visible frames. `cost_ms` runs from draw start to present completion,
  `interval_ms` is between successful presents, and `frac_cost_le_8ms` divides successful frames
  within 8 ms by all attempted scroll frames. `present_failures` and `scroll_present_failures`
  count misses. The script starts at the
  first file row (`start_row`: folders sort first, about 5% of the generated entries) and scrolls
  three rows per frame through the file rows, reversing at the ends; `file_row_share` is the share
  of drawn rows that were files. The next frame is asked for as soon as the last one is shown
  (uncapped: it is the cost of a frame, not the display's rate). The window is 900 x 600.

## Steps on the owner's Windows PC

The 2026-12-14 [desktop warm and mdview series](../../docs/spikes/s8-lean.md#phase-2-on-windows)
and [laptop Warm, AfterReboot and Flushed series](../../docs/spikes/s8-lean.md#laptop-follow-up)
are complete. The laptop supplied five after-reboot starts per size. Its Flushed series
used RAMMap64 in an elevated scheduled task. The first attempt failed the admin check
with `IsInRole('Administrator')`. The coordinating session (Claude) fixed both runner copies to use
`IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)` and reran it.

Needs Rust (the toolchain you already use) and a quiet machine: close other programs, plug in
power, no updates running.

1. In `spikes\s8-lean`: `cargo build --release` (default target, no options). This also builds the
   generator. The Phase 1 Windows build and one direct smoke run are recorded on the result page.
2. The default fixture directory is `%LOCALAPPDATA%\mdfile-spikes\s8-data`. For one harness
   check use `.\run-windows.ps1 -Smoke`. For warm measurements use
   `.\run-windows.ps1 -Mode Warm -Runs 5`. Warm counts or generates the fixtures, then runs
   one discarded warm-up and five measured starts per size. The generator stages each fixture
   in `e<n>.partial`. It validates existing entries before resuming a marked partial and
   adopts an unmarked partial only if the exact fixture is complete.
   Use `-Data` to choose a different dedicated fixture directory if needed.
   Keep the desktop idle during each window (about 6 s). The runner kills a test process that
   exceeds its 75 s deadline, writes rejected runs separately, and fails an incomplete series.
3. Cold, the real one: five times, reboot, log in, leave the desktop alone for 2 minutes, then
   `.\run-windows.ps1 -Mode AfterReboot -Entries 1000`. One `-Entries` value is required, and the
   script refuses a second run in the same boot (it keeps the boot times in
   `results\afterreboot-boots.txt`). Prepare the fixtures before rebooting. If you
   want the 100,000 case cold as well, five more reboots with `-Entries 100000`.
4. Cold-ish without a reboot (optional, for more points): as administrator,
   `.\run-windows.ps1 -Mode Flushed -RamMap C:\path\RAMMap64.exe`. RAMMap empties the standby
   list, the modified list and the working sets before each start.
5. Run `.\run-mdview.ps1 -Preflight` to check the installed exe and the showcase fixture without
   opening mdview. On the same quiet desktop, `.\run-mdview.ps1 -Runs 5 -ScrollSteps 300` records
   mdview's visible and hidden frame marks, memory at 3 s, exe sizes and internal scroll trace.
6. Each series writes a timestamped `results\windows-<mode>-<series>.jsonl` and, when needed,
   a separate `.rejected.jsonl`. Send back the raw results, printed summary, and machine details
   (CPU, disk type, display scale, Windows build, antivirus).

To inspect memory in Task Manager, run the exe directly with `--no-scroll` and pass the
1,000-entry fixture as `--dir`. This exits after both memory samples.

## Linux dry run

`./run-linux.sh` (needs the X11 and xkbcommon development packages to build, and Xvfb; the page
cache is dropped before each start when run as root). Not the target platform.
