# M1 session storage

`mdfile_core::session` is a headless API. This phase does not wire it to the host.
The process owns one `Store` and `Preferences` (Win+E and the pinned Explorer
button share `NewTab` by default). Assign `WindowSession` to the initial
`WindowKey`: placement and one committed tab belong to that window. Do not
serialize process-local IDs. M2 adds tabs and lazy restore; W1b adds more
windows. Neither routing nor shell registration happens here.

## Host contract

1. For `MDFILE_NO_STATE`, tests without explicit fixtures, or no absolute
   app data path, skip the store. Otherwise inject
   `mdshared_app::settings::default_settings_path("mdfile")` into
   `Store::open(path, |s| WindowState::from_setting(s).is_some(), budget)`,
   using `mdshared_ui::window_state::WindowState`. The placement predicate
   must be pure. Choose a small startup budget within PLAN §1; timeout means
   use `Snapshot::default()` in memory for the entire run. Treat all other
   open errors the same way. Only a missing file enables first-run saves.
   Opening for restore neither creates a file nor takes a writer lock.
2. Apply valid saved placement via `Cx::restore_place`. Give `set_placement`
   the toolkit Saver's normal-bounds/maximize setting on change. Skip absent
   captures. Toolkit restore handles monitor and DPI changes.
3. Call `window.start(opts.start_folder.as_deref())`. `Explicit` wins even
   when unrepresentable: use `navigation::start_folder` and its error path.
   `Default` uses the existing address base until Home lands. `Restore`
   supplies a **folder only** and the saved Details sort; set `pane.set_sort`
   before requesting the listing. Start navigation **after presentation**,
   unless exiting, via the regular pane and network admission path. Never
   resolve a saved value as a file, link, shell command or address submission.
   If the folder became a file, show the listing error. No automatic launch.
4. After reconciling the current visit and on installed sort changes, call
   `set_committed(Tab::committed(pane))`. Only Ready contributes a folder and
   `displayed_view().sort`; pending requests, failures and disconnects leave
   the last good snapshot intact. No filter, temporary hidden reveal,
   selection, history or scroll is saved. With one M1 tab a successful CLI
   visit replaces the saved visit; M2 should keep the restored tabs and add
   a separate CLI tab (PLAN §3).
5. Call `shutdown(budget)` once at process exit. Setters acknowledge queueing,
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
