# S8 lean baseline (throwaway)

`app_skeleton` of markdown-shared-rs (pinned commit `745a073`) with a folder listed by `dirlist`
in a plain rows view. Measures: trace marks to the first frame, memory at 3 s, and the cost of
every frame in a scripted scroll. Write-up and the section 1 table: `docs/spikes/s8-lean.md`.

Files: `src/main.rs` (the app), `src/bin/gen.rs` (folder generator), `run-windows.ps1` (the
owner's runs), `run-linux.sh` (dry run), `results/` (one JSON line per run).

## What a run prints

One line of JSON on stdout when it ends (about 6.5 s after start: 3 s to the memory sample, then
3 s of scrolling):

- `marks_ms`: milliseconds since the process was created: `main`, `window` (App::start, window
  exists, hidden), `first_draw`, `first_present` (first frame the host reports as ok and on
  screen), `list_ready` (entries are in the Listing), `list_present` (first frame shown after that).
- `list_ms`: `read` (worker thread, `FolderRead`, until its wake) and `set_entries` (sort and
  index, on the UI thread).
- `mem`: at 3 s after `main`. Windows: `private_bytes` (`PrivateUsage`, mdview's "private") and
  `working_set_bytes`. Linux: `private_kb` (smaps_rollup Private_Clean + Private_Dirty), `rss_kb`.
  `peak` is the process peak.
- `scroll`: per frame, `cost_ms` = draw start to the end of the present, and `interval_ms` between
  presents; `frac_cost_le_8ms` is the share of frames at 8 ms or less. The script scrolls three
  rows per frame, the next frame asked for as soon as the last one is shown (uncapped: it is the
  cost of a frame, not the display's rate), reversing at the ends. The window is 900 x 600.

## Steps on the owner's Windows PC

Needs Rust (the toolchain you already use) and a quiet machine: close other programs, plug in
power, no updates running.

1. In `spikes\s8-lean`: `cargo build --release` (default target, no options). This also builds the
   generator. The `cfg(windows)` code (process creation time, memory counters) has never been
   compiled: if it fails, paste the error back, it is a small fix.
2. Warm runs: `powershell -ExecutionPolicy Bypass -File .\run-windows.ps1 -Mode Warm`. The first
   call generates `data\e1000` and `data\e100000` (several minutes for 100,000 entries, mostly
   antivirus), starts each size once and discards it, then five starts per size. Hands off the
   mouse and keyboard while a window is open (about 7 s each).
3. Cold, the real one: five times, reboot, log in, leave the desktop alone for 2 minutes, then
   `.\run-windows.ps1 -Mode AfterReboot -Entries 1000`. Run it once per boot, never twice. If you
   want the 100,000 case cold as well, five more reboots with `-Entries 100000`.
4. Cold-ish without a reboot (optional, for more points): as administrator,
   `.\run-windows.ps1 -Mode Flushed -RamMap C:\path\RAMMap64.exe`. RAMMap empties the standby
   list, the modified list and the working sets before each start.
5. Send back the `results\windows-*.jsonl` files and the printed summary, and the machine (CPU,
   disk type, display scale, Windows build, antivirus). Do not commit the 100,000-entry folder.

Also useful: run once with `--no-scroll` and watch Task Manager to see that the 3 s sample agrees
(`s8-lean.exe --dir data\e1000 --no-scroll`; it exits at 3 s).

## Linux dry run

`./run-linux.sh` (needs the X11 and xkbcommon development packages to build, and Xvfb; the page
cache is dropped before each start when run as root). Not the target platform.
