# mdfile: the two research reports compared

Written 2026-12-10 by the third agent, against `docs/BRIEF.md`, `docs/research/fable.md` (Fable)
and `docs/research/astra.md` (Astra). The decisions below are carried into `docs/PLAN.md`.

**Later the same day** the owner saw the mockups and overrode some rows of section 2 (recorded
in `docs/BRIEF.md`, "Answers after the mockups"): the context menu is the merged, drawn one
(row 4), the search service is optional and started on demand, the default icons are the drawn
set, the compact list is dropped, and several windows in one process are wanted for 1.0 (row 17).
`docs/PLAN.md` holds the current decisions; this file is kept as the record of the comparison.

**Marks.** *Checked* = I read the code or the page today. *Reported* = taken from a report, not
re-read. *Assumed* = nobody has verified it; each of these is a spike in section 4.
Paths are relative to `ref/`. `UI/` = `markdown-shared-rs/crates/mdshared-ui/src/`,
`APP/` = `markdown-shared-rs/crates/mdshared-app/src/`.

## 1. Where they agree

Both reports reach the same shape independently, which is the strongest signal in this exercise.

- **Look and icons:** the mdview family look (A), with system file icons arriving after the first
  paint and a drawn set as the instant fallback.
- **Layout:** one pane; split belongs to a tab, opens and closes with one control, each pane has
  its own history; "copy/move to the other pane" is named after the destination.
- **Explorer's habits are kept:** its selection rules, its keys (F5 stays refresh), type-to-jump
  (not filter-as-you-type), breadcrumbs that become a text field, the palette for everything else.
- **Search:** a shared, machine-installed index service that reads NTFS and follows the USN
  journal, queried by unelevated clients over a local named pipe; installed with one UAC prompt at
  the first whole-drive search, never during browsing; a user-mode walk for shares, non-NTFS
  volumes and machines without the service; Sprawl's query language reused; the service lives
  outside the toolkit and Sprawl becomes its client.
- **Shell extensions run in a helper process**, never in the file manager.
- **File operations:** a journalled engine (F3) in the toolkit, built on a fake file system that
  fails at every step; copy to a temporary name and rename when whole; a queue; undo as a durable
  history; verify by hash optional.
- **Offline shares:** the UI thread never touches the file system; staged "connecting" states;
  abandoned threads rather than joined ones; restored tabs load only when shown.
- **Default handler:** per-user registry keys, offered only in Settings-like places, with a
  recorded revert; "show in folder" is the hard and unproven part; Explorer keeps the desktop.
- **Lean:** warm first frame is feasible (mdview: about 77 ms, 26 MiB private); cold start has
  never been measured; nothing may touch COM, the shell or a user-chosen path before the first
  frame; the index cannot live in mdfile's process.
- **Order of work:** browse, navigate, file operations, search, shell fidelity, replacement; with
  the risky Windows questions tested before anything depends on them.

## 2. Disagreements, and what I chose

| # | Topic | Fable | Astra | Chosen, and why |
|---|---|---|---|---|
| 1 | Rows of chrome | Two (title, bar); actions always in the bar | Three (title, navigation, a 40 px action row with selection-dependent commands) | **Two rows, actions always present and dimmed when they cannot run.** mdview itself has two rows (checked: `chrome.rs` `TITLE_H` 40, `BAR_H` 44, and its screenshot). At 1280 px everything fits (mocked). Commands that pop in and out move the address bar; dimming does not. Only the two "to other pane" buttons appear and disappear, with the split |
| 2 | First window | Home page (pins, drives) | The user's Documents folder | **Home.** It is what Explorer shows, it needs no file-system read to paint (cached pins and drives), and Documents may be redirected to a dead server. Astra's rule is kept: Home never enumerates its targets to draw |
| 3 | Search box default scope | This folder, filtered as typed; chips widen it | This PC (the index) by default | **This folder first, with the scope always labelled** (Astra's labelling). Filtering needs no service, so the box works from day one; "Everywhere" is one click, Enter-then-chip, or `Ctrl+P`. Put to the owner as a question because the brief's must-have is the whole-drive search |
| 4 | Context menu | Read the shell's menu and draw it with the toolkit, merged under mdfile's verbs; native popup as fallback | Show the real native popup, from a broker process | **The real popup in v1, hosted in the helper.** The brief says "the native Windows shell context menu". It is exact for owner-drawn entries, and Sprawl's `shellmenu.rs` already works this way (checked: `TrackPopupMenuEx` with `TPM_RETURNCMD`, returns the verb). Because the choice comes back to us before it is invoked, Cut/Copy/Paste/Delete/Rename can be routed to our engine and stay undoable (Astra's idea). The merged drawn menu is a later upgrade if spike S4 finds few owner-drawn entries. Both are mocked (page 13) |
| 5 | Recycle Bin | Write `$Recycle.Bin` records ourselves, lifted from Sprawl | Use the shell (`IFileOperation`, `PostDeleteItem`) | **Our own writer.** Checked: the toolkit's `recycle` takes one regular file on a local fixed drive (`UI/platform/recycle.rs:44-58`), and Sprawl's `sprawl-advisor/src/recycle.rs:1-10` writes the `$I` record itself precisely because "with no confirmations, the shell deletes for good what doesn't fit". It gives an exact ticket for undo and no shell extension in the path. Astra's test stays: two same-named deletions must restore to the right files after a restart |
| 6 | Delete where there is no bin (most shares) | Permanent, and the confirmation says so | Never fall through; disable, or an opt-in stash on the share | **Permanent, behind an explicit confirmation that says "cannot be undone"**; never silently. A hidden stash on someone else's server is a new thing to explain, secure and clean up. Listed as a question |
| 7 | Undo of "replace" | The replaced file goes to the Recycle Bin first | A protected private backup store with 7-day retention and a space budget | **The Recycle Bin.** It is visible, already has a quota and a UI, and adds no retention policy. Where there is no bin, Replace warns "cannot be undone" and Keep both is offered beside it |
| 8 | When conflicts are asked | Once, in a planning pass before the copy; safe files start meanwhile; "Replace only older" preselected when all are newer | Per conflict as met; "use for remaining" unchecked; Skip has the focus; never call files identical from size and date | **Fable's timing with Astra's caution.** The brief says "answer once for all". But nothing destructive is preselected, Skip has the focus, and "same size and date" is shown as that fact; "identical" only when hashes were compared |
| 9 | Who may query the index | Accounts enrolled at install (pipe DACL); per-user filtering later | Every result filtered by what the caller could enumerate, under impersonation, before v1 | **Enrolled accounts in v1.** It is exact on a one-person PC, which is the owner's case, and it is what keeps "Everything-speed" (Astra itself notes the checks can dominate latency). Astra's hard rules are adopted now: local pipe only, read-only, no client-supplied paths, no share traversal as SYSTEM. The consent text says that enrolled users can see every file name on the indexed drives. Per-user filtering is designed in (keep the security id per record) and required before the service is offered on shared PCs |
| 10 | Hard links in the index | Not mentioned; reuses Sprawl's reader as is | Sprawl's reader keeps one name per file; a search index needs every name | **Astra is right.** Checked: `sprawl-core/src/mft.rs:11` ("the file counts once, under its first name") and the fixture at `:1494` ("second hard link: ignored"). The shared index keeps name edges, not files |
| 11 | Queue concurrency | One running job per physical device | One writer per conflicting source/destination set | **Both:** per device for throughput, plus Astra's dependency rule (two jobs with overlapping paths keep their order) |
| 12 | Split key | `Ctrl+\` | `Alt+Shift+S` | **`Ctrl+Shift+S`.** `\` needs AltGr on a Turkish Q keyboard (assumed to be the owner's), and Alt+Shift is Windows' input-language switch. Neither clashes with Explorer. Rebindable |
| 13 | `Shift+Delete` | Permanent delete with a confirmation | Disabled or opt-in in v1 | **Works, with the confirmation.** The brief says Explorer's keys work |
| 14 | `Ctrl+T` | Duplicates the current folder | (follows Explorer) | **Opens Home, as Explorer.** Duplicate is on the tab menu and in the palette |
| 15 | Text in the address bar that is not a path | Offered as a search; `>` turns the field into the palette | Inline error; never run it as a command | **Inline error plus one explicit "Search for …" row.** No `>` mode: the palette has its key, and one more hidden mode is what the brief asks to avoid |
| 16 | Offering to become the default | An infobar after seven days of use | Only in Settings | **Settings and the palette only.** The owner asked for no nagging, and this is the one switch that can make Windows feel broken |
| 17 | A second window | Decide by spike between W1b and a process per window | A second process per window | **One window per process in v1; `Ctrl+N` starts a second process;** W1b later. The cost is stated: two processes do not share one queue or one undo list. Win+E with a window open adds a tab instead (question for the owner) |
| 18 | Handler keys | `Folder`, `Directory`, `Drive` and the CLSID | "Per-user Folder verbs and a separate shell CLSID route" | **`Folder\shell\open` and `explore`, and `CLSID\{52205fd8-…}\shell\opennewwindow`, each with an empty `DelegateExecute`.** Checked today against Files' own `SetFilesAsDefault.reg`: it writes exactly these three and no `Directory` or `Drive` key. Spike S1 confirms on a test account |
| 19 | Result counts in search | Show the count; rows fetched by window | No totals that could leak; page of 100 | **Counts shown** (follows from row 9: enrolled callers may see everything). Rows by window from a result handle |
| 20 | Sidebar width, window size, small metrics | 240 px sidebar, 1180×760 | 208 px sidebar, 1200×800 | **240 px (the toolkit's pane default), mocked at 1280×800** as the synthesis task asks. Details are in the mockup CSS |

Smaller points where one report was simply wrong and the other silent:

- Fable lists the split and other-pane glyphs as "to draw". Checked: `glyph::SPLIT` and
  `glyph::OTHER_PANE` exist (`UI/glyph.rs:94-95`). Still to draw: up-arrow, home, new folder, USB
  drive, grid, terminal (marked NEW in `docs/mockups/kit.js`).
- Astra's three-row layout puts the list at y=124; with the toolkit's real constants (40 + 44)
  the list starts at y=84. The mockups use the real constants.

## 3. What each caught that the other missed

**Fable caught**

- The index does not fit in mdfile at all: Sprawl's `CompactIndex` is "about 26 bytes an item
  plus the name" (checked, `compact.rs:1-6`), so roughly 50 MB per million files against a
  30–50 MB budget.
- `rows::Rows` scrolls on an `f32`; a million result rows need the `f64` viewport.
- `tree::FileTree` reads the disk on the calling thread and stops at 4,000 rows (checked,
  `UI/tree.rs:9-13`): unusable for the sidebar tree, use `outline` fed by workers.
- `DoDragDrop` runs its own message loop on the UI thread, so the host must be able to draw from
  inside it: the real content of the OLE spike.
- The handler receives virtual folders too (Control Panel, Recycle Bin, phones), and handing them
  back to Explorer must not loop through the verb we replaced.
- An icon atlas saved per scale so that system icons are present at the first frame without COM.
- A measured check of mdview today (memory confirmed to the megabyte; start time not confirmed on
  a busy machine).
- A complete command list for the palette, a load-stage table for slow locations, and M0 as a
  named set of spikes.

**Astra caught**

- Hard links (row 10 above).
- The watcher's 30-second reconciliation re-reads the folder (checked: `APP/dirwatch.rs:683`),
  which is expensive on SMB: suspend or slow it on remote folders, reconcile on focus and
  reconnect.
- Never tell an external drag source "moved" when the move was only queued; one owner for
  removing the source.
- The index needs a freshness invariant (journal id, covered USN, generation) and must say which
  volumes and how fresh with each answer; a returning removable drive with the same letter is a
  new volume.
- Volumes are identified by volume GUID, not by drive letter.
- Journal records need checksums and durable flush ordering; a file ID survives in-place edits, so
  undo must check change evidence, not only identity.
- UI Automation must not build 100,000 nodes; virtualise.
- Restore of the handler must be compare-and-restore (only where the value is still ours), must
  survive a moved or deleted exe, and must be reachable when folder opening is broken.
- Per-volume case sensitivity, case-only renames, names that are not valid Unicode kept lossless.
- An acceptance demo with the mouse only: open a folder, find a photo, split, move, meet a
  conflict, undo.
- `FSCTL_ENUM_USN_DATA` as an alternative to parsing the raw MFT in a SYSTEM process.

**Neither covered**

- What exactly happens to Explorer's own clipboard "cut" state when mdfile pastes (who deletes the
  source). Covered in PLAN under clipboard.
- Dark mode for the native popup menu (the mockup notes it; spike S4).
- Keyboard layout: both chose a split key that is awkward on a Turkish keyboard.

## 4. Still unverified, and the spike that settles each

| # | Claim | Who relies on it | How to verify (spike) |
|---|---|---|---|
| S1 | The three per-user keys make Win+E and folder opens start mdfile on current Windows 11; virtual folders can be passed to Explorer (`ShellBrowserWindow` automation) without looping; deleting the keys restores Explorer | Both | Test account or VM: write the keys, press Win+E, open a folder from the Run box, a browser and a desktop shortcut, open `shell:ControlPanelFolder`, sign out and in, delete the keys. Record each route separately |
| S2 | A program's "show in folder" can reach mdfile with the selection, by registering a window in the shell-windows table | Both (Fable gives the mechanism from Files' launcher; Microsoft documents the call as "Opens a Windows Explorer window", checked) | A minimal caller of `SHOpenFolderAndSelectItems`, plus Edge, Firefox, VS Code and `explorer /select,`. First see what arrives with only the S1 keys; then add the registered window |
| S3 | A hand-written `IDropTarget` and `DoDragDrop` work inside the toolkit's `host` loop, and the window can repaint during the drag | Both | winit's own drop target off (`with_drag_and_drop(false)` exists; winit's events carry only a path, no position: checked on docs.rs for 0.30.13), `OleInitialize`, drag a file both ways with Explorer, highlight a row under the pointer during the drag |
| S4 | The shell menu can be built and shown from a helper process over our window with correct focus, keyboard and dismissal; the chosen verb can be read before invoking; several items work; how many entries on the owner's PC are owner-drawn; whether the helper can opt in to dark menus | Both | Sprawl's `shellmenu.rs` moved into a second process and extended to several child PIDLs; kill and stall the helper while the menu is being built |
| S5 | A service can follow the USN journal and keep an index current; memory per million names; whether `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` gives an unelevated process anything useful (its documentation page returned 404 today: unverified); `FSCTL_ENUM_USN_DATA` against the raw MFT read; every hard-link name present | Both | A throwaway service on the owner's C: and D:, compared with a fresh walk after an hour of normal use |
| S6 | A second window in one process on `host`, or how much of W1b that needs | Fable | Try it in a copy of `app_skeleton`; otherwise confirm the second-process route for `Ctrl+N` |
| S7 | Sprawl's bin writer works for folders and gives a ticket that restores the exact item after a restart; Quick access can be read by enumerating its shell folder and changed with the `pintohome` / `unpinfromhome` verbs | Fable (both assumed) | Delete two same-named folders, restart, restore each; pin and unpin from both programs and re-read |
| S8 | The lean numbers hold for a file list: first frame, memory and scroll time with a 100,000-entry folder; cold start after a reboot | Both | `app_skeleton` plus `dirlist` on a generated folder, with the startup trace mdview uses |
| — | `SHGetFileInfo` with `SHGFI_USEFILEATTRIBUTES` loads no handler and touches no file | Fable | Part of the F5 work: Process Monitor during 500 icon requests on a share |
| — | Fluent metrics in look B | Both | Not needed unless the owner picks B; then measure Explorer |
| — | mdview's 77 ms on a quiet machine | Both (from mdview's own measurement file; Fable could not reproduce under load) | Part of S8 |
