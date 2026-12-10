# S8 lean baseline (throwaway)

`app_skeleton` of markdown-shared-rs (pinned commit `745a073`) with a folder listed by `dirlist`
in a plain rows view. Measures: trace marks to the first frame, memory at 3 s, and the cost of
every frame in a scripted scroll. Write-up and the section 1 table: `docs/spikes/s8-lean.md`.

Files: `src/main.rs` (the app), `src/bin/gen.rs` (folder generator), `run-windows.ps1` (the
owner's runs), `run-linux.sh` (dry run), `results/` (one JSON line per run).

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

Fields:

- `marks_ms`: milliseconds since the process was created: `main`, `window` (App::start, window
  exists, hidden), `first_draw`, `first_present` (first frame the host reports as ok and on
  screen), `read_start` (the folder read starts: **after** the first frame, as PLAN section 1's
  start rule asks), `read_done` (the worker finished), `list_ready` (entries are in the Listing),
  `list_present` (first frame shown after that).
- `frames`: the frame numbers of `first_present` and `list_present`, and
  `list_frames_after_first` (1 = the list is in the next frame drawn after the first; more means
  another frame, a focus redraw for example, came between).
- `list_after_first_ms` and `list_within_refresh`: the startup target's check, by time (an open
  default, see the result page): the list on screen within 16.7 ms of the first frame.
- `list_ms`: `read` (on the worker: its start to the moment the worker finished, stamped on the
  worker itself), `deliver` (the worker finishing to the UI thread getting the message) and
  `set_entries` (sort and index on the UI thread, alone: hidden entries are switched on before any
  entry arrives, so there is no second rebuild).
- `read_entries` (what the read gave), `entries` (in the list), `folders`, `expect`.
- `mem`: at 3 s after `main` (PLAN's "at rest" sample); `mem_after_list`: 1 s after the list was
  first shown, so a slow big folder still has a sample with its rows loaded. Windows:
  `private_bytes` (`PrivateUsage`, mdview's "private") and `working_set_bytes`. Linux:
  `private_kb` (smaps_rollup Private_Clean + Private_Dirty), `rss_kb`. `peak` is the process peak.
- `scroll`: per frame, `cost_ms` = draw start to the end of the present, and `interval_ms` between
  presents; `frac_cost_le_8ms` is the share of frames at 8 ms or less. The script starts at the
  first file row (`start_row`: folders sort first, about 5% of the generated entries) and scrolls
  three rows per frame through the file rows, reversing at the ends; `file_row_share` is the share
  of drawn rows that were files. The next frame is asked for as soon as the last one is shown
  (uncapped: it is the cost of a frame, not the display's rate). The window is 900 x 600.

## Steps on the owner's Windows PC

Needs Rust (the toolchain you already use) and a quiet machine: close other programs, plug in
power, no updates running.

1. In `spikes\s8-lean`: `cargo build --release` (default target, no options). This also builds the
   generator. The `cfg(windows)` code (process creation time, memory counters) has never been
   compiled: if it fails, paste the error back, it is a small fix.
2. Warm runs: `powershell -ExecutionPolicy Bypass -File .\run-windows.ps1 -Mode Warm`. The first
   call generates `data\e1000` and `data\e100000` (several minutes for 100,000 entries, mostly
   antivirus), starts each size once and discards it, then five starts per size. The generator
   builds in `e<n>.partial` and renames it only when complete, and the script counts an existing
   folder, so an interrupted generation is never measured: delete the folder it names and rerun.
   A start that fails (status not `ok`) is set aside in `results\windows-<mode>.rejected.jsonl`. Hands off the
   mouse and keyboard while a window is open (about 7 s each).
3. Cold, the real one: five times, reboot, log in, leave the desktop alone for 2 minutes, then
   `.\run-windows.ps1 -Mode AfterReboot -Entries 1000`. One `-Entries` value is required, and the
   script refuses a second run in the same boot (it keeps the boot times in
   `results\afterreboot-boots.txt`). Run step 2 first: this mode does not generate the folders. If you
   want the 100,000 case cold as well, five more reboots with `-Entries 100000`.
4. Cold-ish without a reboot (optional, for more points): as administrator,
   `.\run-windows.ps1 -Mode Flushed -RamMap C:\path\RAMMap64.exe`. RAMMap empties the standby
   list, the modified list and the working sets before each start.
5. Send back the `results\windows-*.jsonl` files and the printed summary, and the machine (CPU,
   disk type, display scale, Windows build, antivirus). Do not commit the 100,000-entry folder.

Also useful: run once with `--no-scroll` and watch Task Manager to see that the 3 s sample agrees
(`s8-lean.exe --dir data\e1000 --expect 1000 --no-scroll`; it exits at about 3 s).

## Linux dry run

`./run-linux.sh` (needs the X11 and xkbcommon development packages to build, and Xvfb; the page
cache is dropped before each start when run as root). Not the target platform.
