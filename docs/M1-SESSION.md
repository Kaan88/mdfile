# M1 session storage

`crates/mdfile/src/session.rs` connects `mdfile_core::session` to `MdfileApp`.
The process owns one `Store` and `Preferences` (Win+E and the pinned Explorer
button share `NewTab` by default). Assign `WindowSession` to the initial
`WindowKey`: placement and one committed tab belong to that window. Do not
serialize process-local IDs. M2 adds tabs and lazy restore; W1b adds more
windows. Neither routing nor shell registration happens here.

## Host contract

1. If `MDFILE_NO_STATE` is present or no absolute app data path exists,
   skip both the store and the Details width worker. Otherwise `App::start` injects
   `mdshared_app::settings::default_settings_path("mdfile")` into
   `Store::open(path, |s| WindowState::from_setting(s).is_some(), budget)`,
   using `mdshared_ui::window_state::WindowState`. The placement predicate
   must be pure. Allow 10 ms for the worker reply; timeout means
   use `Snapshot::default()` in memory for the entire run. Treat all other
   open errors the same way. Only a missing file enables first-run saves.
   Opening for restore neither creates a file nor takes a writer lock. The
   `settings` trace mark follows that wait, before placement and first draw.
   An invalid session does not disable the independent `details.ini` worker.
   On Windows, before either worker can start, require `LOCALAPPDATA` to
   use an ordinary drive-absolute path on the drive named by `SystemRoot`.
   This lexical check assumes a trusted system environment; it makes no
   drive or network probes. UNC, device and verbatim paths, missing drive
   information and other letters disable both stores. This also excludes
   redirected profiles on other local disks because those letters could be
   mapped drives. This restriction applies to state storage, not tab folders.
2. Apply valid saved placement via `Cx::restore_place`. Give `set_placement`
   the toolkit Saver's normal-bounds/maximize setting on change. Skip absent
   captures. Toolkit restore handles monitor and DPI changes. Movement and
   resize restart the Saver's 500 ms timer. Start that timer after the
   first presented frame even if no move arrives, so initial placement can
   be saved while the window is open. Capture once more on close after
   presentation. First-frame-only exits never start listing or save state.
3. Call `window.start(opts.start_folder.as_deref())`. `Explicit` wins even
   when unrepresentable: use `navigation::start_folder` and its error path.
   An empty positional folder (also after `--`) is a usage error before startup.
   `Default` uses the existing address base until Home lands. `Restore`
   supplies a **folder only** and the saved Details sort; set `pane.set_sort`
   before requesting the listing. Start navigation **after presentation**,
   unless exiting, via the regular pane and network admission path. Never
   resolve a saved value as a file, link, shell command or address submission.
   If the folder became a file, show the listing error. No automatic launch.
4. After reconciling the current visit and on installed sort changes, call
   `set_committed(Tab::committed(pane))`. Only Ready contributes a folder and
   `displayed_view().sort`; pending requests, failures and disconnects leave
   the last good snapshot intact. If History commits a disconnected folder,
   remember its pane generation until that same visit becomes Ready. A later
   navigation supersedes it; cancellation that restores disconnected rows
   records the restored generation. No filter, temporary hidden reveal,
   selection, history or scroll is saved. With one M1 tab a successful CLI
   visit replaces the saved visit; M2 should keep the restored tabs and add
   a separate CLI tab (PLAN §3).
5. Caption close, system close and `--seconds` share one close path. Allow
   200 ms for session shutdown, separately from the existing 300 ms bound
   for Details. Setters acknowledge queueing,
   not durability. Shutdown reports the worker error or timeout. Drop alone
   signals exit without waiting. A timed-out worker may finish outstanding
   work; never start a replacement writer in the same run.

## File and failure rules

One `settings.ini` fits the startup allowlist. It is UTF-8 with LF, in fixed
order: `[mdfile-v1]`, `open=tab|window`, `[window]`, `placement=` (empty or a
toolkit value), `view=none` or `view=details` followed by `sort=` (name, size
or modified, colon, asc or desc) and `folder=`, then `[end]` and final LF.
Type sorting is unavailable in M1. Bump the version for incompatible changes.
Reject the entire file on unknown, duplicate, missing or invalid records.
Read at most 64 KiB plus one overflow byte. Placement is limited to 8192
bytes. Folders are canonical absolute `FolderPath` strings (32 KiB, 256
segments to bound breadcrumb expansion); literal `%` survives parsing with
`NoEnv`. On Windows both restore and save require drive-absolute or UNC
roots: `/Users/example` would resolve against the current drive. Parsing
never looks up the target's existence, metadata, drive or network status.

The worker keeps one in-flight write and one replaceable pending snapshot.
For each changed snapshot the worker makes one nonblocking `File::try_lock`
attempt on a stable sibling (`settings.ini.lock`). It holds that exclusive
lock across the bounded reread, byte comparison and `settings::write_atomic`
(sync sibling temporary, then rename). Closing the handle releases the lock.
Leave the empty sibling in place so all cooperating processes lock the same
file even as the settings file is replaced. Contention, unsupported locking,
changed bytes or any I/O error stops the writer; shutdown reports the error.
There is no merge or retry. The lock attempt does not wait for another
writer, but filesystem operations can still stall on the worker.

`symlink_metadata` checks the final settings and lock entries. Refuse
non-regular files, including dangling symlinks and Windows reparse points.
This assumes a trusted app-data directory and writers using the same lock.
It does not protect against ancestor redirection, entry swaps between checks
and use, or external editors that ignore the lock.

`details.ini` remains the Details width store; `sidebar.state` stays with
the sidebar cache. Each keeps its existing timing and writer. No import,
deletion or duplication here. No extra session file before first frame.

## Verification

`cargo test --locked -p mdfile --test startup_trace -- --nocapture` uses
background windows, temporary profile and app-data directories and local
fixtures. `MDFILE_SESSION_TRACE=1` prints the presented window's measured
monitor-relative logical bounds when available, then the first committed
folder, installed sort, row count and first visible entry name to stderr.
This is separate from startup JSON. The integration test enables persistence
only for isolated child processes and checks the no-state child separately.
On Windows state-enabled fixtures skip before creating directories if TEMP
is not on the system drive. The no-state trace-error fixture accepts another
ordinary drive path. The placement check uses a monitor-sized restore
to measure the available work area, then insets the test window in physical
pixels while respecting the 640×420 logical minimum. If neither axis can
shrink, only the distinct-bounds assertion is skipped. One physical pixel
of adjustment is allowed. A separate restart checks that the settled state
is byte-identical and the writer never acquires a lock.

In one parallel run at `690c210`, the seeded restore reported
`session disabled: timed out` and listed the disposable profile by name.
The cause was not established. The startup tests now serialize real child
lifetimes within the test process. The 10 ms settings deadline still applies;
the restore assertion fails on fallback without retrying.

During verification of the `d87f1f0` merge the serialized fixture again
failed, this time at the shared log guard (`startup_trace.rs:259`). The
child exited successfully. The filtered output retained neither stderr nor
the launch index. The 2.62 s was the integration suite duration. The cause
is unknown: either open fallback or unconfirmed shutdown could trip that
guard. The isolated test binary and full gate subsequently passed. The
fixture now labels each launch and prints captured stderr before checking
open timeout, other open errors, shutdown and restored values separately.

At `4af8988`, launch 3/6 restored the seeded bounds and size-descending sort.
Launch 4/6 (settled restore) reported `session disabled: timed out (TimedOut)`
and fell back to defaults. The log does not establish why.

With `MDFILE_SESSION_TRACE=1`, a worker reply timeout now reports, for example,
`mdfile: session disabled: timed out; last observed phase: reading (TimedOut)`.
The path-free phase is sampled once after the 10 ms wait expires: `not started`
(no worker marker observed), `reading` (including metadata and open), `decoding`
(including placement validation), or `sending` (reply prepared, success or error).
The worker can advance before the sample. This is neither a phase duration nor
proof of a stall in that operation. There is no retry, join or extra wait.

Windows run, 2026-12-15: the first CLI visit saved `saved %literal%` and a
parseable placement. The two files listed with `a.txt` first by name. After
measuring a 3440×1392 work area, the test seeded a 720×500 rectangle at
(1360, 446) and size descending. Both no-argument restarts reported those
bounds, the same folder and `z.txt` first. On the settled restart settings
bytes stayed identical and no lock was recreated. The no-state run showed `default.txt` from the
disposable profile; an explicit second folder showed `override.txt` and
replaced the saved visit. The host unit test separately changes sort through
the real pane and verifies that pending sort and failed navigation do not
replace the installed view.
