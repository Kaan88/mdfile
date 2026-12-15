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
   A successful open alone never creates a file.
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
`NoEnv`. No existence, metadata, drive, environment or network lookup.

The worker keeps one in-flight write and one replaceable pending snapshot.
It rereads the bounded file before replacement and stops on errors or changed
bytes. `mdshared_app::settings::write_atomic` syncs a sibling temporary and
renames it. This is not cross-process locking: simultaneous writers between
the check and rename can still race. Use one writer per file.

`details.ini` remains the Details width store; `sidebar.state` stays with
the sidebar cache. Each keeps its existing timing and writer. No import,
deletion or duplication here. No extra session file before first frame.
