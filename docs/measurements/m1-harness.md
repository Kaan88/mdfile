# M1 Windows measurement protocol

**Opt-in Windows instrumentation.** Build with
`cargo build --locked --release -p mdfile --features measure-m1`. Keep default
features, including accessibility. The normal build rejects `--measure-m1`;
older builds may silently ignore it. Only use the dedicated binary with this
runner. There are no M1 performance results here.

The harness reports the instrumented image's size and digest. The feature adds
JSON parsing and serialization, validation, draw hooks and counters. It uses
the production listing, Details paint, wheel and host present paths. The
first-frame interval includes request parsing; row times include post-present
directory checks. To evaluate the shipping 6 MB target, record the ordinary
release size separately at the same revision and feature defaults. Building
again can replace `target/release/mdfile.exe`: keep the campaign binary in its
own fixed location before `prepare`. **The default `disabled` series excludes
session and column persistence. It is a diagnostic baseline, not shipping
startup acceptance.** The `empty` comparison includes these production workers
but measures a fresh profile, not restoration of a returning user's session.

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

PowerShell from the repo root (example paths; adapt to the prepared inputs).
Run `prepare` once **before any measured reboot**, using a new output directory
under an existing parent. It checks the two existing fixture directories,
image and output location on direct fixed volumes, rejects reparse points,
aliases and overlapping roots, then records canonical paths, a campaign UUID,
image file identity, size, SHA-256 and preparation boot GUID in `campaign.json`.
Preparation reads the executable, so that boot is ineligible for cold starts. It does not count
the fixtures. Keep the volume mappings, directory tree and inputs unchanged
throughout; start a new campaign if anything moves or the build changes.
Reuse the exact `--out` spelling, including case. Collection checks it before
reserving a boot and rejects reparse points in series, run and profile paths,
including pending directories encountered during recovery.

```powershell
$tool = 'tools\measure-m1\measure.py'
$exe = 'D:\lab\release\mdfile.exe'
$out = 'D:\lab\m1-series'
$small = 'D:\lab\e1000'
$big = 'D:\lab\e100000'
python -B $tool prepare --small $small --big $big --exe $exe --out $out
python -B $tool collect warm --expected 1000 --out $out
python -B $tool collect warm --expected 100000 --out $out
python -B $tool collect scroll --expected 100000 --out $out
```

Warm: one excluded warm-up then exactly 30 fresh processes **per size**.
Background scripted scroll: separate warm-up and five separate 100k processes.
Neither series resumes or overwrites an existing directory. A rejection stops
collection. Retain incomplete series and start a new campaign rather than
selecting fast samples.

### Paired state comparison

For the PLAN series, **instead** prepare a single new output root on
the Windows system drive with `--with-state`, even when collecting only
the enabled series. Use the same executable,
fixtures and conditions. `--with-state` adds a separate campaign UUID for
`empty`; omitting `--state` still selects `disabled`. Examples:

```powershell
$out = 'C:\lab\m1-paired'
python -B $tool prepare --with-state --small $small --big $big --exe $exe --out $out
python -B $tool collect warm --expected 1000 --out $out
python -B $tool collect warm --state empty --expected 1000 --out $out
python -B $tool report warm --state empty --expected 1000 --out $out
```

Repeat for 100,000 and for the separate 100,000 scroll series. Comparison
directories start with `empty-`. Both campaigns share the lock, boot ledger,
preparation boot and pinned image. Keep `MDFILE_NO_STATE` unset for `empty`.
Every process gets a new, empty `profile` inside its run. Only this profile
may receive `mdfile/settings.ini` and its lock. The normal Details worker
looks for `details.ini`; scrolling alone does not resize a column or save it.
No profile is reused. Retain the run directories as local evidence.

Both modes use the light palette instead of reading the Windows user's
theme preference. They draw the normal sidebar with default preferences, its seven
static known-folder labels and icons, and no drive rows. Details uses the
space returned by the live sidebar layout. The accessibility tree includes
the sidebar. Neither mode starts sidebar preferences or drive-cache I/O,
known-folder resolution, volume enumeration, space or identity probes,
the drive watcher or live mapping updates. This is enforced by the app;
the runner also sets `MDFILE_SKIP_DISCOVERY=1`. The address bar and listing
share an in-memory classifier: only the runner-verified fixed fixture
letter is local. Ordinary startup initially treats an unknown drive as
potentially remote. Preclassification bypasses that remote admission and
cancellation path and excludes concurrent discovery work. No simulated
arrival or reconnect runs. Report these exclusions with either series:
this measures a verified local fixture, not complete default startup.

Require the actual Details reservation of 240 logical pixels and seven
fully painted pin rows inside both viewport and damage bounds. Hidden,
narrow, collapsed and clipped sidebars invalidate the sample. Host repeats
reuse the last draw's evidence. At final validation only, require an active
folder watch admitted as local on the current generation. Reject pending,
failed, inactive or remote registrations without waiting or moving the
first-frame, usable-row or complete-list timestamps. `final_watch` records
the final state, not the time of registration or continuous coverage.

**Before comparing campaigns**, verify matching SHA-256 and executable size,
fixture paths and contents, series type and entry count, client dimensions,
theme, display scale, background and accessibility flags. Check the recorded
machine, OS, power, antivirus, assistive clients and quiet conditions as well.
Do not compare if any differ or are unknown. Reports validate each series
independently; they do not establish comparability across series.

Each sample records `preflight` from request decoding through profile checks
before the window, plus `post_present_checks` from the first visible callback's
frame check through fixture validation. The `empty` preflight includes run
directory, manifest and reservation checks; `disabled` does those after
presentation. Both intervals give process-relative `start_ms`, `end_ms` and
elapsed `duration_ms`. Reports retain each sample in order and summarize
duration by median and worst. **Never subtract these costs** from process,
external launch or row timings. Compare the whole
launch and `window_to_settings_ms` (window mark to completion of the session
open attempt); the difference between launches does not isolate worker CPU
time. The widths worker starts after first presentation. Session open (10 ms),
session shutdown (200 ms) and widths shutdown (300 ms) keep production
budgets. Open errors, missing workers, rejected visit or placement updates
(even with clean worker shutdown), and unconfirmed saves reject the run;
retain timeout diagnostics, including failed cold boots, alongside results.

### Manual cold schedule

After a full restart, log in, wait two quiet minutes, restore the variables
above and run **one** of these commands, once. The PLAN cold goal is five
accepted boots per size with state enabled (ten total, plus rejected attempts):

```powershell
python -B $tool collect after-reboot --state empty --expected 1000 --out $out
python -B $tool collect after-reboot --state empty --expected 100000 --out $out
```

Disabled cold starts are optional diagnostics on separate boots. Only the
instrumented fresh-profile series includes startup persistence, and it does
not test parsing returning settings, restoring placement or reopening tabs.
Never run another series, prepare, build or inspect fixtures first.

No warm-up, fixture stat/count or exe content read by the runner before the
cold launch. For every launch the runner opens the executable with read
sharing only, checks its file ID, holds that handle through child exit and
hashes that same handle afterward. All series require the prepared digest.

An exclusive Windows handle on `collection.lock` prevents overlapping
collection in this campaign through the last result write. The file stays;
the handle releases automatically. Separate permanent `boot-<GUID>.json`
markers reserve the boot before launching, even for failed attempts.
Warm and scroll may share a boot with one another only. Cold requires a
fresh boot for each attempt, including retries. Never remove markers or edit
results. The guard cannot detect launches outside this output root.

Cold reservations start `pending`. Flushed files are published by same-directory
rename; the terminal marker records `accepted` or `rejected`. A report refuses
pending attempts. The next `collect after-reboot` for that size reconciles them
under the lock, announces recovery on stderr and preserves a published acceptance;
otherwise it records rejection, including an interruption before directory creation.
Markers and directories must agree in both directions. Missing terminal records
stop collection rather than freeing a sample slot.

`report` reads saved samples only; choose `warm`, `after-reboot` or `scroll`
and the explicit size. Each run keeps `request.json`, child log, scratch
profile, app `result.json` if written, and `accepted.json` (raw app data plus
external observations) or `rejected.json`. Nonfinite JSON, including float
overflow, fails parsing; rejection metadata is written separately from the
original invalid result. Keep raw paths and logs local.

Reports require exactly `warmup` and `run-01` through `run-30` (scroll:
`run-05` last), or five accepted `run-<boot GUID>` directories for cold,
with any rejected cold attempts retained separately under their own GUIDs.
The report checks contiguous accepted indices, boot reservations, campaign,
request and result against the accepted record, including the deterministic
run UUID. A stale directory copied into a different slot is invalid.

```powershell
python -B $tool report after-reboot --state empty --expected 100000 --out $out
python -B tools\measure-m1\test_measure.py -v
cargo test --locked -p mdfile --features measure-m1 --bin mdfile
```

Debug builds with the feature also accept the non-reportable `smoke` mode
only for index zero and exactly 64 entries (`smoke-64/warmup`, normal
reservation and isolated profile). This exercises the scroll path on tiny
disposable data. It is absent from release builds and the runner's series.
The Windows debug smoke used four folders and 60 empty files. It checked
presentation, movement and file-only coverage; it is not an acceptance run.

## Required app contract (v1)

`measure.py` directly starts `mdfile.exe --measure-m1 -- ABSOLUTE_FOLDER`
in a fresh run directory. `MDFILE_M1_REQUEST` contains the JSON object
`{id, campaign, boot, index, mode, expected, fixture, state}` (three UUID strings,
one-based sample index or zero for warm-up, CLI mode, integer count,
absolute path, `disabled` or `empty`). Echo `id`, `mode` and `state` in the result. Require matching flag,
request and positional path. Parse in
memory; don't open the fixture or write a trace before first presentation.
`APPDATA`, `LOCALAPPDATA` and `USERPROFILE` point at `cwd/profile`. Reject startup and
session trace overrides. Skip real pins, drive/network probes and handoff.
Use one normal visible Look A Details pane, Name ascending, no filter. Measure
the production listing, drawing and input paths. Label the isolated empty
profile and excluded services in the report.

Use only the prepared runner. It verifies the fixed drive mapping before
launch without opening the fixture. The child uses host background mode,
ignores external interaction except Close, and requires the isolated profile
before creating the initial address. It checks the exact slot name, fresh
directory (`request.json`, `log.txt`, empty `profile`), matching request,
campaign and boot reservation **before opening settings** for `empty`, or
after first presentation for `disabled`. Both defer fixture checks until
first presentation. Only `empty` enables the normal session and Details
workers. Its trace requires `settings` between `window` and `first_draw`,
and `session_open` and `widths_started` must both be true. Neither installs a system
file dispatcher. Icon painting and wheel input use production Details. The sole result
path is `result.json` in that run directory, opened with `create_new`.

Write exactly one UTF-8 JSON object to `cwd/result.json` at the end and exit
zero only on success. Keep startup mode alive and idle until both complete
presentation and at least 3.5 seconds from creation; don't scroll. Fail on
read errors, wrong generation/count, early close or timeout. The parent
enforces a 60 s child deadline and kills only its direct child; launch no
helpers. Example **invented schema data**, with the request ID echoed:

```json
{
  "schema": "mdfile-m1-v1", "status": "ok", "mode": "warm",
  "state":"disabled", "session_open":false, "widths_started":false,
  "id": "00000000-0000-4000-8000-000000000001",
  "client": {"logical_size":[1280,800], "scale":1.25, "dark":false,
             "sidebar_width":240.0, "painted_pins":7,
             "background":true, "a11y_compiled":true},
  "final_watch":"active_local",
  "accessibility_tree_calls": 1,
  "preflight": {"start_ms":5.1,"end_ms":5.3,"duration_ms":0.2},
  "post_present_checks": {"start_ms":40.1,"end_ms":41.6,"duration_ms":1.5},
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
  Keep row marks and scroll boundaries unrounded. Only comparisons against
  startup trace marks allow half a 0.01 ms tick. A scroll must start at or
  after completion and last at least 3,000 ms. `first_frame` is a **frame
  number**, not elapsed time.
- At toolkit `cd17c64e`, `App::draw` gets damage, not a presentation report.
  Capture the actual painted Details state for the requested frame
  (`Cx::next_frame()` when requesting redraw; inside `draw`, the host has
  already incremented the counter, so use `next_frame() - 1`). Match it by `Presented.frame`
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
- Reject even recoverable per-entry read errors and any invalidation or
  replacement through the final idle or scroll check. Those observations
  persist in the listing generation, including refreshes that start and
  finish between two presents with the same count. Ready must have no active
  read. Ordinary browsing still publishes the readable entries.
- Only `scroll` adds `scroll: {start_ms, end_ms, moved_frames, attempts_ms,
  drawn_rows, file_rows, min_file_rows, accessibility_tree_calls}`.
  After complete, position on file rows. Drive wheel events internally over
  the Details body through normal `Event::Wheel` handling (pointer in body,
  three row heights per step, reverse at file bounds). Schedule the next step
  after each report for at least 3 seconds. No foreground focus dependency.
  Record one cost per scripted frame from draw entry through matching
  `report.at` in ms with microsecond precision; ignore expose repeats, count
  failed/empty/hidden attempts as JSON `null`. Require actual changed scroll
  offsets on successful frames, count them in `moved_frames`. From the actual
  Details paint loop count visible entry rows drawn on successful scripted
  frames in `drawn_rows`, and those whose entry is a file in `file_rows`.
  Record the minimum file count over successful frames in `min_file_rows`.
  Count repeated draws on different steps, not unique names. Require at
  least one row per success and 100% file rows; don't infer coverage from
  the requested scroll range. Keep all costs, including stalls. Require at
  least 100 attempts and reject more than 1% failed presents (S8 quality
  check), even when ≥95% of attempts met the time budget. A valid run
  below 95% remains in the report. This measures draw entry through the host's
  report timestamp, including post-submit window synchronization and possible
  accessibility tree construction (`host/run.rs` calls `sync_window` and may
  refresh the tree before `report`). It excludes earlier input handling and
  does not measure display refresh or scanout. Record the active assistive
  clients for each series. Each result records logical size, scale, theme,
  background mode, accessibility build flag and actual tree callback count.
  The nested scroll count covers the scripted interval only. Compare runs
  under the same conditions. On Windows the host normally builds an initial
  accessibility tree even without an active client. A callback does not prove
  that a client is attached. Reports require background mode and accessibility
  compiled in, and reject mixed geometry, scale or theme. Under `accessibility`
  they list per-run counts in sample order, sum, median and maximum separately
  for the whole process and the scroll interval. The latter may be smaller.

## Reading the report

For startup runs the parent brackets `Popen` with
`GetSystemTimePreciseAsFileTime` (`launch_ft`, `returned_ft`). The external
`GetProcessTimes` creation timestamp (`created_ft`) must lie in that interval;
all three are integer 100 ns FILETIMEs. `first_frame_ms` remains relative to
process creation. `launch_to_first_host_visible_ms` adds the measured
`launch_to_creation_ms` delay to that host mark per run, then calculates
median and worst. This includes parent launch overhead. The two cold counts
(`external_first_under_150ms`, `external_first_within_300ms`) use that sum.
`rejected_count` and `rejected_boots` report excluded attempts separately,
including boot ID, requested index and reason; five accepted boots are still
required. If the child exits before the memory probe, the reason includes
the exit code, the app's measurement diagnostic when available and the probe
failure. The full child log remains in the run directory.

The parent aligns its 3 s probe to process creation and reads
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
