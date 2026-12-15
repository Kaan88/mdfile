# M1 Windows measurement protocol

**Tooling only.** At `8081670` the app has `StartupTrace`, but no M1 measurement
mode. Do not run `collect` against that build: unknown switches are ignored.
Implement and verify the contract below first. The synthetic tests exercise the
runner and arithmetic only. There are no M1 performance results here.

## Operator procedure

Use Python 3.11+ and one instrumented release `mdfile.exe`. Prepare two stable
generated local folders **before** the series, with exactly 1,000 and 100,000
visible entries, normal files and folders, no links. Use fixed local disks,
absolute paths, no mapped drives, junctions, cloud sync or personal folders.
Keep one dedicated output root outside the fixtures across **all** boots and
sizes on this machine. Run one command at a time. No fixture management, reboot,
task scheduling, cache flushing, global input injection or installed viewer.

Record revision, release features, CPU, disk, Windows build, scale, client
dimensions, theme, fixture mix/path lengths, antivirus and power conditions.
Stay plugged in, logged in and unlocked with a quiet desktop, no builds or
updates. Keep the window visible and don't interact. Quiet is an operator
condition, not inferred from timings.

PowerShell from the repo root (example paths; adapt to the prepared inputs):

```powershell
$tool = 'tools\measure-m1\measure.py'
$exe = 'D:\lab\release\mdfile.exe'
$out = 'D:\lab\m1-series'
$small = 'D:\lab\e1000'
$big = 'D:\lab\e100000'
python -B $tool collect warm --expected 1000 --fixture $small --exe $exe --out $out
python -B $tool collect warm --expected 100000 --fixture $big --exe $exe --out $out
python -B $tool collect scroll --expected 100000 --fixture $big --exe $exe --out $out
```

Warm: one excluded warm-up then exactly 30 fresh processes **per size**.
Background scripted scroll: separate warm-up and five separate 100k processes.
Neither series resumes or overwrites an existing directory. A rejection stops
collection. Retain incomplete series and start a new campaign rather than
selecting fast samples.

After a full restart, log in, wait two quiet minutes, restore the variables
above and run **one** of these commands, once. Use five boots for the first,
then five additional boots for the second:

```powershell
python -B $tool collect after-reboot --expected 1000 --fixture $small --exe $exe --out $out
python -B $tool collect after-reboot --expected 100000 --fixture $big --exe $exe --out $out
```

No warm-up, fixture stat/count or exe hash before the cold launch. The runner
reserves the Windows boot GUID exclusively in the shared output root before
starting, including on failures. Warm and scroll also mark a boot used. A
failed cold attempt needs another boot. Keep the same binary and root; this
guard cannot detect launches outside the harness or in other output roots.

`report` reads saved samples only; choose `warm`, `after-reboot` or `scroll`
and the explicit size. Each run keeps `request.json`, child log, scratch
profile, app `result.json` if written, and `accepted.json` (raw app data plus
external observations) or `rejected.json`. Keep raw paths and logs local.

```powershell
python -B $tool report after-reboot --expected 100000 --out $out
python -B tools\measure-m1\test_measure.py -v
```

## Required app contract (v1)

`measure.py` directly starts `mdfile.exe --measure-m1 -- ABSOLUTE_FOLDER`
in a fresh run directory. `MDFILE_M1_REQUEST` contains the JSON object
`{id, mode, expected, fixture}` (UUID string, CLI mode, integer count,
absolute path). Require matching flag, request and positional path. Parse in
memory; don't open the fixture or write a trace before first presentation.
`APPDATA` and `LOCALAPPDATA` point at `cwd/profile`. Explicitly route **all**
settings, caches, widths, session and history there, including known-folder
API users. Skip real pins, drive/network probes, handoff and session restore.
Use one normal visible Look A Details pane, Name ascending, no filter. Measure
the production listing, drawing and input paths. Label the isolated empty
profile and excluded services in the report.

Write exactly one UTF-8 JSON object to `cwd/result.json` at the end and exit
zero only on success. Keep startup mode alive and idle until both complete
presentation and at least 3.5 seconds from creation; don't scroll. Fail on
read errors, wrong generation/count, early close or timeout. The parent
enforces a 60 s child deadline and kills only its direct child; launch no
helpers. Example **invented schema data**, with the request ID echoed:

```json
{
  "schema": "mdfile-m1-v1", "status": "ok", "mode": "warm",
  "id": "00000000-0000-4000-8000-000000000001",
  "startup": {"origin":"process_start","marks":[
    {"stage":"main","ms":5},{"stage":"window","ms":20},
    {"stage":"first_draw","ms":30},{"stage":"first_frame","ms":40}]},
  "first_frame": 1,
  "usable": {"kind":"streamed","frame":2,"ms":65,"rows":512},
  "complete": {"frame":4,"ms":210,"rows":100000}
}
```

- Embed `StartupTrace::format_json()` from `crates/mdfile-core/src/trace.rs`.
  Use `mdfile_win::process_start()` throughout; reject the `main` fallback.
  Review the analyzer allowlist alongside any new permitted startup stages.
  Use the same 0.01 ms precision for row marks. `first_frame` is a **frame
  number**, not elapsed time.
- At toolkit `cd17c64e`, `App::draw` gets damage, not a presentation report.
  Capture the actual painted Details state for the requested frame
  (`Cx::next_frame()` when requesting redraw). Match it by `Presented.frame`
  in `App::presented`; retain the snapshot for repeats. Require `report.ok &&
  report.on_screen`, timestamp `report.at`. The hidden first draw normally
  becomes visible on a **repeat** of that same number. Count it once. These
  are host-reported presents, not compositor/monitor timestamps; softbuffer
  on Windows can miss a failed BitBlt.
- Start initial navigation after the first visible frame as today. `usable`
  requires actual nonempty, interactive, painted rows of that navigation,
  not placeholders, a worker batch, model install or redraw request. Record
  total reachable view rows, not just viewport height. `streamed` means a
  provisional view was really presented before completion. `complete` needs
  the final sorted Ready view, no pending remap/view/error, exact expected
  count and every row reachable through Details layout and scrolling. Never
  infer completion from count alone. If presentation coalesces the updates,
  copy the complete mark to `usable` with `kind: "complete"`. Do not invent a
  streamed frame. `streamed_ms` stays null unless all samples streamed.
- Only `scroll` adds `scroll: {start_ms, end_ms, moved_frames, attempts_ms}`.
  After complete, position on file rows. Drive wheel events internally over
  the Details body through normal `Event::Wheel` handling (pointer in body,
  three row heights per step, reverse at file bounds). Schedule the next step
  after each report for at least 3 seconds. No foreground focus dependency.
  Record one cost per scripted frame from draw entry through matching
  `report.at` in ms with microsecond precision; ignore expose repeats, count
  failed/empty/hidden attempts as JSON `null`. Require actual changed scroll
  offsets on successful frames, count them in `moved_frames`. Keep all costs,
  including stalls. Require at least 100 attempts for a report; preserve
  shorter runs as failures. This measures draw-through-present cost, not
  wheel latency or refresh rate.

## Reading the report

The parent timestamps launch externally, aligns its 3 s probe to Windows
`GetProcessTimes` creation via precise FILETIME, and reads
`K32GetProcessMemoryInfo` → `PROCESS_MEMORY_COUNTERS_EX.PrivateUsage` on the
live process. Reject probes outside 3000–3100 ms. Report slow lists even if
still loading; only call memory at rest when `complete_by_3s == samples`.
Report bytes (decimal MB for the 30 MB small-folder and 6 MB exe limits).
100k Details is not the M2 thumbnail grid.

Check [PLAN §1](../PLAN.md): warm 1k first frame ≤100 ms and complete by
the next frame; warm 100k usable streamed median ≤150 ms and complete worst
≤300 ms. Show median and worst independently for each size and temperature.
Cold first frame: count under 150 ms and ≤300 ms separately. Scroll uses
nearest-rank p95 among successful frames, but the **95% ≤8 ms** gate divides
hits by *all* attempts per run, including failures. Report lowest share and
passing runs. Record any rejected attempts and reasons alongside the results.
Offline, denied and empty pages need separate checks for the future `m1.md`.
