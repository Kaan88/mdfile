# mdfile — the plan

Written 2026-12-10; revised the same day after the owner saw the mockups and answered the
questions (recorded in `docs/BRIEF.md`, "Answers after the mockups"). The build starts from this document. It rests on `docs/BRIEF.md` (the owner's
decisions, which win), the two research reports, and `docs/research/COMPARISON.md` (how their
disagreements were settled and what I checked). The mockups are in `docs/mockups/` (open
`index.html`).

**Marks.** *Checked* = read in the code or on the page today. *Assumed* = not verified; each
assumption that the design leans on has a spike in section 9. `UI/` means
`markdown-shared-rs/crates/mdshared-ui/src/`, `APP/` means `…/crates/mdshared-app/src/`, both at
toolkit commit `745a073`. Roadmap rows (F1–F7, L4–L9, W1b, CS…) are those of the toolkit's
`docs/ROADMAP.md`.

## 0. The plan in one page

- **What it is:** a one-pane, tabbed folder browser that looks like a quieter Explorer and behaves
  like one, with a commander's power behind three things: split on demand, a queue with undo, and
  instant search. Mouse first; every action also in a command palette.
- **Look (decided):** the mdview family (look A) with the own drawn icons. Look B and system
  icons are possible theme options, costed in section 4a.
- **Search:** whole-drive search works out of the box by walking. The optional `mdindex` service,
  shared with Sprawl, accelerates it. Installation is opt-in. By default the service starts on
  demand for whole-drive search and exits after 10 idle minutes; after it exits, SCM reports PID 0
  until the next search needs it. The saved index stays on disk by default. An Advanced switch,
  off by default, keeps it running for owners who accept a resident process.
- **Shell:** the context menu (one menu drawn by mdfile, with the shell's entries merged in),
  per-file icons, Properties and Quick access run in a helper process
  (`mdfile.exe --shell-host`), so third-party extensions cannot crash, hang or bloat the window.
- **File operations:** the toolkit's F3 engine with a write-ahead journal; every operation is
  undoable from a toast and from a history that survives restarts. Windows' `CopyFile2` copies
  the bytes, several files at once; Windows' own engine (`IFileOperation`) does the Recycle Bin.
  [Copy speed results](spikes/copy-speed.md)
- **Never hangs:** the UI thread never calls the file system or the shell.
- **Order:** eight spikes (M0), a browsing window (M1), a pleasant browser with tabs and views
  (M2), file operations and split (M3), search (M4), the shell (M5), Explorer replacement (M6 =
  1.0).
- **Biggest risks:** the default-handler role is unsupported by Windows, and the operation engine
  can destroy data. The registry spikes ran in a disposable VM, with acceptance checks still
  open for M6. The engine gets fake-file-system tests.
  OLE drag-in and deferred drag-out worked on Windows. The toolkit still needs the modal host
  changes and repaint recovery in section 6. [S1 results](spikes/s1-handler-keys.md) ·
  [S2 results](spikes/s2-show-in-folder.md) · [S3 Windows result](spikes/s3-ole.md#5-windows-result)

---

## 1. Goals, non-goals and lean targets

### Goals (from the brief)

1. Replace Explorer as the everyday folder browser: Win+E, folders opened by other programs and
   "show in folder" open mdfile. Explorer stays the desktop and taskbar.
2. Powerful yet not intimidating: a familiar first run, progressive disclosure, Explorer's keys.
3. v1 must-haves: tabs restored on restart, and instant whole-drive search.
4. Lean like mdview.

### Non-goals for v1

Preview pane, archives as folders, built-in terminal, folder sizes, compare/sync, batch rename
(all "later": section 2.2). MTP phones, cloud placeholders and WSL get no special work but must
not break: they are listed like any folder where Windows gives a path, and otherwise handed to
Explorer. Operations that need administrator rights (copying into `Program Files`) give a clear
error with "Open in Explorer". The Recycle Bin, Control Panel and other virtual folders open in
Explorer. No commander key set by default, no single-click mode, no plug-ins, no scripting.

### Lean targets, and how each is measured

The earlier mdview measurement recorded 76.9 ms median to first frame, 26 MiB private and
44.6 MiB working set. In S8's five quiet warm starts, installed mdview 1.4.0 reported 132.7 ms
median to first visible present, 25.90 MiB viewer private commit and 44.71 MiB working set at 3 s.
Its trace starts early in `app::run` and its workload is Markdown. S8 times from process
creation and draws file rows.
[S8 mdview comparison](spikes/s8-lean.md#mdview-comparison)

| Target | Number | Measured by |
|---|---|---|
| First frame, warm, quiet machine | ≤ 100 ms from process start, with a 1,000-entry local folder listed in that frame or the next | A startup trace like mdview's `MDVIEW_STARTUP_TRACE`, 30 runs, median and worst, on the owner's PC. Kept from M1 |
| Hand-over (a folder opened while mdfile runs) | ≤ 30 ms from the second process's start to its exit | Same trace, in the launcher path |
| First frame, cold (after reboot) | Owner's product goal: under about 150 ms. Initial after-reboot aim: ≤ 300 ms. | Five reboots, external timestamp. [S8 cold runs](spikes/s8-lean.md#remaining-cold-runs) |
| Listing a 100,000-entry local folder | ≤ 150 ms median to first usable streamed rows and ≤ 300 ms worst to the complete sorted list with every row reachable | Trace both marks separately from process creation. Apply the 150 ms median and 300 ms worst limits to quiet warm runs. Record after-reboot timings separately. [S8 Windows result](spikes/s8-lean.md#phase-2-on-windows) |
| Memory at rest, one tab, small folder | ≤ 30 MB private | Read at 3 s after start, as mdview's file does |
| Memory, 100,000-entry folder with thumbnails | ≤ 50 MB private | Generated folder; grid view; 24 MB thumbnail cap |
| Scrolling a 100,000-entry details list | 95% of frames ≤ 8 ms | Frame timer in the host, wheel script |
| Exe size | ≤ 8 MB, one file, no runtime (raised from 6 MB by the owner on 2026-12-21; the M2 preview was 5.68 MB) | Release build; reported with each milestone, with the largest contributors listed |
| Search, warm index | First rows ≤ 50 ms after a keystroke for name, `ext:`, `size:` and `dm:` queries on the owner's drives | Time from keystroke to first displayed rows, record pipe time separately and run the same queries in Everything. [S5 search measurements](spikes/s5-index.md#windows-and-linux-at-3504228-entries) |
| Index service | In default mode, SCM reports PID 0 after idle exit. Report active memory separately from mdfile. First reply ≤ 2 s with a saved index | Time raw MFT startup, saved-index restart and recovery separately through first reply. Record private commit and peak pagefile usage, and check SCM after idle exit. [S5 run 3](spikes/s5-index.md#third-phase-b-run-on-2026-12-14) |
| Copying files | No slower than `robocopy /MT:16` on the owner's NVMe drives, for 10,000 small files and for files of 1 GB | The production engine (§5.4 "Measuring"), with completion, flush and confirmation times recorded separately. Wall time from start to the last file, five quiet warm rounds, same and other drive, every copy compared with its source. In the first comparison Explorer's engine took 20–27 s for 10,000 files of 4 KB where `CopyFile2` with 16 copies at once took 0.8–1.0 s. [Copy speed results](spikes/copy-speed.md) |
| Helper process | Starts on first need (first right-click for menu work). Idle exit after 5 minutes, once helper-owned command windows have closed | Process and command-window lifetime in the test script. [S4 command windows](spikes/s4-menu.md#open-questions-and-plan-proposals) |

S8 Windows baseline, quiet and warm, five starts per size. Times are median / worst of five
unless stated. The fixture used plain Details rows with no icons or thumbnails.
[S8 Windows results](spikes/s8-lean.md#phase-2-on-windows)

| Measurement | 1,000 entries | 100,000 entries |
|---|---|---|
| First visible frame from process creation | 55.7 / 66.2 ms | 54.8 / 78.4 ms |
| First usable rows and complete sorted list from process creation | 70.9 / 75.4 ms, frame 2 in all five | 247.3 / 289.0 ms, frame 3 in all five |
| Folder read incl. worker launch | 1.0 / 1.2 ms | 73.4 / 77.6 ms |
| Listing preparation on the UI thread | 0.6 / 0.6 ms | 115.8 / 129.5 ms |
| Private commit at 3 s | 10.0 / 10.1 MiB | 54.9 / 55.0 MiB (57.6 MB median) |
| Working set at 3 s | 25.2 / 25.2 MiB | 65.5 / 65.6 MiB |
| Scroll draw-through-present p95 | 0.8 / 2.3 ms | 2.3 / 2.6 ms |
| Scroll attempts ≤ 8 ms, lowest run | 99.874% | 99.802% |
| Stripped release exe | 3.212 MB | same exe |

S8 displayed the entire list at once. With 100,000 entries, the read finished at 127.5 ms median
from process creation. F1b must measure its streamed first rows separately. Plain Details
already used 57.6 MB median private commit. Keep the 50 MB grid budget and 24 MB thumbnail cap
and measure both views after F1b. The laptop completed five measured starts per size in
Warm, AfterReboot (ten distinct boots) and Flushed. A valid desktop cold series, an external
first-frame timestamp, the thumbnail grid, hand-over and the clean-machine runtime check
remain unmeasured.
[S8 target checks and follow-ups](spikes/s8-lean.md#plan-1-measurements)

S5's installed C: service returned all ten warm name replies within 50 ms, with medians of
31.05 ms after raw MFT startup and 31.03 ms after saved-index restart. Raw MFT startup took
5.59 s and the first reply took 7.06 s. The saved-index first reply took 2.70 s against the
2 s target. Synthetic expired-cursor recovery took 8.89 s to first reply. M4 still measures
the full query set. [S5 run 3](spikes/s5-index.md#third-phase-b-run-on-2026-12-14)

One rule makes the start targets checkable: **before the first frame the process reads its
settings file, its cached sidebar and its icon cache, and nothing else.** No OLE and no drop
target registration, no shell, no network, no file-system call on a path the user chose. A test
fails when a new stage appears in the trace before "first frame". One exception, accepted by the
owner on 2026-12-14: winit 0.30.13 calls `CoInitializeEx` (STA) for the taskbar button on every
window it creates, and nothing outside winit can turn that off. That plain COM start is allowed;
it is inside the measured first-frame time. mdfile itself starts no COM before the first frame.

What the brief's "one small exe" means: mdfile is one exe and needs nothing else. The search
service is a second, optional binary that the owner chose to keep optional and on demand.

---

## 2. Features

### 2.1 Version 1

| # | Feature | Brief row | How it stays out of the way |
|---|---|---|---|
| 1 | Details list: sort, column widths, live updates | Views | It is the window |
| 2 | Three view modes: Details, Grid (thumbnails, 4 sizes) and Tree (the folder as an indented tree with the same columns); remembered per folder. The compact list was dropped by the owner | Views | One View button; three toggles in the status bar; Ctrl+wheel |
| 3 | Back, forward, up, refresh, history on long press | Input | Four buttons, as Explorer |
| 4 | Address bar: breadcrumbs with sibling menus; a click or Ctrl+L makes it a text field; paths, `%env%`, `shell:`, UNC, `file://`; folder completion | Keep from Explorer | Breadcrumbs until clicked |
| 5 | Tabs: new, close, reorder, duplicate, reopen, restored at start (lazily) | Must-have | One tab looks like a title with "+" |
| 6 | Split on demand, per tab | Layout | One button, one key; nothing else changes until used |
| 7 | Sidebar: Pinned, Drives, Network, Recent, Folders (tree); each collapsible; Ctrl+B hides it | Sidebar | Tree, Network and Recent start collapsed |
| 8 | Selection as Explorer, rubber band, type-to-jump, optional check boxes | Input | Check boxes only when switched on |
| 9 | This folder filters the current listing. Subfolders and Everywhere stream results by walking by default. The optional service accelerates whole-drive search. | Must-have, Search | A plain box; chips appear with focus |
| 10 | Command palette (Ctrl+Shift+P) and go-to-anything (Ctrl+P) | Input | Invisible until called |
| 11 | Copy, move, rename, new folder/file, delete to the bin, permanent delete; clipboard shared with Explorer | File ops | Explorer's verbs and keys |
| 12 | Undo and redo for all of them; history that survives restart | File ops | A toast after each operation; Ctrl+Z |
| 13 | Queue: pause, reorder, cancel; one job per device at a time | File ops | A pill in the status bar only while something runs |
| 14 | Conflicts: asked once, both files side by side, rules | File ops | Never shown when there is no conflict |
| 15 | Verify by hash (SHA-256) | File ops | A check box in the panel; off by default |
| 16 | The context menu: mdfile's verbs plus the shell's entries (third-party included), in one menu drawn by mdfile; the raw Windows popup as fallback | Right-click | It is the right-click |
| 17 | OLE drag and drop with other programs and between panes, tabs, sidebar, breadcrumbs | Keep from Explorer | It is how dragging works |
| 18 | Quick access pins in step with Explorer's | Keep from Explorer | The Pinned section shows them |
| 19 | Drives and network shares; arrival and removal; offline never blocks | Locations | An offline location is a page with Retry |
| 20 | Home page: pins, drives with free space, recent | Not intimidating | It is the first window |
| 21 | Default folder handler with test and one-click restore | Role | A switch in Settings; never offered unasked |
| 22 | Open, Open with, Properties, Copy path, Open terminal here, Open in Explorer | Explorer parity | Context menu and palette |
| 23 | Hidden items toggle; extensions always shown | Explorer parity | View menu |
| 24 | Settings (seven short pages), key editor, light/dark/system | Family | "⋯" menu |
| 25 | Status bar: counts, selection size, free space, view toggles, queue pill | (added by both researchers) | 26 px; can be hidden |
| 26 | Accessibility through UI Automation, virtualised | Family | — |
| 27 | Markdown handed to mdview (`sister::open`) | Preview row | "Open in mdview" appears only when mdview is installed |

### 2.2 Later, in order (designed for, not planned in detail)

1. Preview pane (Alt+P), Markdown through mdview's renderer. 2. Folder sizes as a column (nearly
free with the index). 3. Batch rename. 4. Operations that need elevation. 5. Archives as folders
(zip, read-only first). 6. The Recycle Bin as a location. 7. Terminal panel that follows the
folder (`mdshared-term`, `mdshared-pty`). 8. Compare and sync of the two panes. 9. Look B as a
theme (section 4a). 10. Linux.

The seams that keep these possible: `Location` is an enum (Folder, Home, Search; later Archive,
Bin); the operation engine talks to a file-system trait; each later feature arrives as one palette
command and one menu entry, never a new bar.

---

## 3. UX specification

### 3.1 Layout

```
┌──────────────────────────────────────────────────────────────────────┐
│ Title row 40: logo · tabs · +                           ─  □  ✕     │
├──────────────────────────────────────────────────────────────────────┤
│ Bar 44: ← → ↑ ⟳ │ breadcrumbs …… │ search │ New · Cut Copy Paste Rename Delete │ View · Split · ⋯ │
├─────────────┬────────────────────────────────────────────────────────┤
│ Sidebar 240 │ [chips row, only while searching]                      │
│  Pinned     │ [pane strips, only while split]                        │
│  Drives     │ Column header 30                                       │
│  Network ▸  │ Rows 28 …                                              │
│  Recent ▸   │                                                        │
│  Folders ▸  │                                                        │
├─────────────┴────────────────────────────────────────────────────────┤
│ Status 26: 23 items · 3 selected · 123 KB        612 GB free · ▤ ▦ ☰│
└──────────────────────────────────────────────────────────────────────┘
```

Two rows of chrome (Explorer has three). Default window 1280×800, minimum 640×420. As the window
narrows: the action buttons fold into "⋯" one by one (New last) below 900; the search box becomes
an icon below 760; the sidebar hides below 700. Exact sizes for both looks are the constants in
`docs/mockups/kit.css`, which for look A are the toolkit's own (checked: `chrome.rs` `TITLE_H`
40, `BAR_H` 44, tabs 90–220 from x=50; `pane.rs` rows 30/28; `menu.rs` rows 32; `palette.rs`
640-wide card; `theme.rs` LIGHT and DARK; fonts `Segoe UI Variable Text, Segoe UI` from `gfx.rs`).

Cut, Copy, Paste, Rename and Delete are always in the bar and dimmed when they cannot run, so the
bar never changes width. The only buttons that come and go are "Copy to <other pane>" and "Move",
with the split. Mockups: 03 (details), 19 (what appears when).

### 3.2 First run (mockup 02)

The window opens on **Home**: Explorer's own Quick access pins, the drives with free-space bars,
remembered network locations with their last known state. Nothing is asked: no tour, no wizard,
no UAC, no "make me the default". Recent is not drawn while empty. Home is drawn from a cache and
never touches its targets. On later starts the last session's tabs come back; a folder passed on
the command line opens as a new tab without disturbing them.

Two offers exist, each shown once and only at its occasion: the optional search service at a search
with scope "Everywhere" while it is not installed (mockup 11), and "A copy was interrupted: Resume · Undo what was done ·
Dismiss" after a crash. Becoming the default is never offered; it is a switch in Settings.

### 3.3 Navigation

**Address bar (mockup 09).** At rest: breadcrumbs. Each segment is a button and a drop target;
the chevron after it lists its sibling folders. Too long: the middle collapses into "…", a menu
of the hidden segments. A click on the empty part, Ctrl+L, Alt+D or F4 turns it into a text field
with the path selected. In the field:

- quotes, forward slashes and `file:///` are cleaned up; a path to a file opens its folder and
  selects the file; relative paths resolve against the current folder;
- `%USERPROFILE%\Downloads` expands once; `shell:Downloads` resolves through the known-folder
  table; a virtual target opens in Explorer and a toast says so;
- completion lists matching folders, read on a worker (on a slow share the list stays empty and
  typing is never blocked); Tab accepts, Down walks the list;
- text that is not a path stays in the field with "No such folder" under it and one explicit row,
  "Search for '…'". The address bar never runs programs;
- Esc or a click away restores the breadcrumbs.

**Back, forward, up.** Per pane. Up selects the folder you came from; Back restores scroll
position and selection. Mouse buttons 4 and 5, Alt+←/→/↑ and Backspace. Long press or right-click
on Back lists the history. A search is a place in history.

**Tabs (mockup 07).** In the title row. Ctrl+T opens Home (as Explorer); middle-click on a folder
or Ctrl+Enter opens it in a background tab; middle-click on a tab closes it; Ctrl+Shift+T reopens.
Tabs reorder by drag; files can be dropped on a tab (it switches after 500 ms of hovering). Tab
menu: Duplicate, Move to new window, Close, Close others, Close to the right, Reopen closed.
Crowded: tabs shrink evenly to 36 px (icon only), then a ⌄ menu lists them all. Restored at
start; only the active tab loads, the rest when shown. A tab not shown for 60 s drops its listing
and keeps path, scroll and selection.

**Split (mockup 08).** Ctrl+Shift+S or the Split button divides the current tab 50:50. The new
pane opens on the folder that pane last had in this tab (the first time: the same folder). The
active pane has a 2 px accent line on its strip; Tab or F6 moves between regions; a click
activates. Each pane has a 28 px strip with its own breadcrumbs and a ✕, and its own history,
sort and selection. The bar's address follows the active pane. The same key, the button or a ✕
ends the split; a running transfer continues. The divider drags; double-click resets it.

**Sidebar (mockup 03).** Sections with a collapsible head: Pinned, Drives, Network (only when
there is something to show), Recent (last eight folders), Folders (the tree, synced to the
current folder while open). Click navigates, middle-click opens a tab, everything is a drop
target, pins reorder by drag. A drive row shows label, letter and a free-space bar that turns red
under 10%. A network row shows its last known state and asks the server nothing until clicked.

### 3.4 Selection and type-to-jump

Explorer's rules exactly, from the toolkit's `select::Selection`: click, Ctrl+click, Shift+click,
Ctrl+A, arrows with Shift, Ctrl+Space, rubber band from empty space. In details view a drag
starts a rubber band unless it begins on the icon or name. Right-click inside the selection keeps
it; outside, it selects the target. Focused row, range anchor, selected set and scroll anchor are
separate things, and a re-sort or a watcher event keeps the same item in view.

Typing letters jumps to the first name that starts with them (`select::TypeAhead`: one-second
pause, a repeated letter cycles). This is never replaced by filtering; filtering is Ctrl+F.

### 3.5 Keys

Explorer's, unchanged: Alt+←/→/↑, Backspace, Alt+D / Ctrl+L / F4, Ctrl+E / Ctrl+F / F3, Ctrl+N,
Ctrl+T, Ctrl+W, Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+Shift+N (new folder), F2 (Tab renames the next
file), Delete, Shift+Delete (permanent, with a confirmation that says "cannot be undone"),
Ctrl+C/X/V/Z/Y/A, Ctrl+Shift+C (copy path), Alt+Enter, F5 (refresh), F6 / Shift+F6, F11,
Shift+F10 and the Menu key, Enter, Ctrl+Shift+1..3 (Details, Grid, Tree), Ctrl+wheel, Ctrl+Shift+E (reveal in
tree), Home/End/PgUp/PgDn, Alt+P reserved for the preview.

Added:

| Key | Does |
|---|---|
| Ctrl+Shift+P, F1 | Command palette |
| Ctrl+P | Go to a file or folder (the index) |
| Ctrl+Shift+S | Split / unsplit |
| Ctrl+Shift+→ / Ctrl+Shift+← (split only) | Copy / move the selection to the other pane |
| Ctrl+Shift+T | Reopen closed tab |
| Ctrl+Enter | Open in a new tab; on a search result, open its folder |
| Ctrl+B | Sidebar |
| Ctrl+H | Hidden items |
| Ctrl+J | Operations panel |
| → / ← on a folder in Tree view | Open / close it in place |
| Ctrl+1..9 | Go to pin 1..9 |

All keys go through one command table (`commands::Keymap`) and can be changed in Settings. A
"Commander keys" preset (F5 copy, F6 move, F7 new folder, F8 delete, Insert selects) is under
Advanced, off by default. In a text field, editing keys win over file keys.

### 3.6 Command palette (mockup 12)

One card, the toolkit's `palette::Palette`. Empty: recent commands, then what applies now. Each
row: name, key, and a muted reason when it cannot run. It matches ordinary words ("trash", "other
pane"). A palette command never skips a confirmation or a conflict.

| Group | Commands |
|---|---|
| Go | Back, Forward, Up, Home, Go to folder…, Go to pinned ›, Go to drive ›, Recent folders ›, Reveal in tree, Open in Explorer, Open terminal here |
| Tabs and panes | New tab, Duplicate tab, Close tab, Close other tabs, Reopen closed tab, Next/Previous tab, New window, Split/unsplit, Switch pane, Swap panes, Same folder in other pane |
| View | Details, Grid (small/medium/large/huge), Tree, Expand all and Collapse all (Tree view), Sort by ›, Group by ›, Show hidden items, Show check boxes, Toggle sidebar, Toggle folder tree, Toggle status bar, Density |
| Select | All, None, Invert, By pattern…, Same extension, Same day |
| File | Open, Open with…, Open in new tab, New folder, New file ›, Rename, Cut, Copy, Paste, Paste shortcut, Copy to other pane, Move to other pane, Copy to…, Move to…, Delete, Delete permanently, Properties, Copy path, Copy name, Pin/unpin |
| Queue | Undo, Redo, Show operations, Pause all, Resume all, Verify copies on/off |
| Search | Search this folder, Search subfolders, Search everywhere, Index this share |
| App | Settings, Keyboard shortcuts, Theme, Open folders with mdfile, Restore Explorer, About |

### 3.7 Mouse and drag

Double-click opens. Middle-click opens a folder in a tab. Right-click on empty space gives the
folder's menu. **Dragging files is always an OLE drag**, also between mdfile's own panes and
tabs: the data object carries `CF_HDROP`, the shell ID list, the preferred effect, and a private
format by which mdfile recognises its own drags and hands them straight to its engine.

| Situation | Result |
|---|---|
| Drop on the same volume | Move (the cursor says "Move to X") |
| Drop on another volume, or the volume is unknown | Copy ("Copy to X") |
| Ctrl / Shift / Alt held | Copy / move / shortcut |
| Right-button drag | Menu at the drop: Copy here, Move here, Create shortcut, Cancel |
| Hover over a folder row, tab, breadcrumb or sidebar item | It lights up; after 700 ms a folder springs open or the tab switches |
| Near the top or bottom edge | The list scrolls |
| Drop on the item's own folder, or into its own descendant (also through a junction) | Refused, and the cursor says so |
| Esc | Cancels |

Every drop that changes files goes through the queue and is undoable. A move dragged out to
another program is reported to it as a copy unless the move has really completed (never "moved"
at enqueue time; one owner removes the source). Non-file data (text, a mail attachment, a browser
image) is refused clearly in v1.

### 3.8 File operations

M2 ships Rename and New folder as single journalled operations. Delete to Recycle Bin ships in M3
after F3's durable ticket, volume policy, quota and interruption-recovery checks pass.
[S7 bin follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes)

**Queue (mockup 14).** Operations under about 400 ms show nothing. Longer ones show a pill in the
status bar ("Copying 38 of 120 · 1 min"); a click or Ctrl+J opens the Operations panel. Jobs on
the same physical device run one at a time, jobs on different devices together; two jobs with
overlapping paths keep their order. Waiting jobs reorder by drag; "Start now" overrides. Pause is
per job and for all. A job that loses its share pauses itself and can resume. Closing a window while another window in the same
process stays open leaves that process's queue running. Closing the last window of a
process, or quitting that process while its jobs are active, offers Finish in the background, Cancel them or Stay.

**Conflicts (mockup 15).** Found in a planning pass before anything conflicting is touched, and
asked once in a sheet over the window: Skip these · Replace only where newer · Replace all · Keep
both · Let me decide. Skip has the focus and nothing destructive is preselected. "Let me decide"
shows both files side by side with thumbnail, size and date, the newer date and larger size
marked, a tick on each side (both ticks keep both). "Same size and date" is stated as that;
"identical" only when Verify compared hashes. Files without a conflict copy while the sheet is
open. Folders merge without a question unless a file and a folder share a name. A conflict that
arises during the copy is collected and asked at the end, once. The destination is checked again
at the moment a decision is carried out.

**Undo (mockup 16).** A toast after every operation names it and offers Undo for eight seconds;
with failures it stays ("118 copied, 2 failed · Show · Retry failed"). Ctrl+Z undoes the newest
operation and says which. The history is in the Operations panel, kept 30 days or 100 entries,
across restarts.

| Operation | Undo | When it cannot be complete |
|---|---|---|
| Rename | Rename back | The old name is taken again: ask |
| Move | Move back | A source folder is gone: recreate it |
| Copy | Delete the copies that are still unchanged since we wrote them | Changed copies are kept and listed. So are copies whose original is gone (2026-12-23, the safer reading): each may be the last one. An original counts as there only when it is the file that was copied, edited or not, or another with the same content; a link back to the copy is neither. Many programs save by putting a new file in the old one's place: that cannot be told from a stranger, so the copy stays, and the reason says that the original was replaced or saved anew, not that it is gone |
| Replace | The new file goes (or goes back, after a move) and the replaced one returns from the Recycle Bin. A new file that was changed since is kept; then the old one stays in the bin or beside it, and the report says where | No bin on that volume, or it refused: until permanent delete exists (M3 task 7) the replaced file stays beside the new one as `name (replaced 1a2b3c).ext` and is reported, so undo still works. After that, the question says "cannot be undone" and offers Keep both |
| Delete to the bin | Restore the exact journalled ticket. If the destination is occupied, use the conflict sheet before restoring. [S7 bin results](spikes/s7-bin-pins.md#deletion-and-restore) | The bin was emptied: say so |
| New folder / file | Delete it if still empty / unchanged | — |
| Delete permanently; delete where there is no bin | Not undoable; confirmed beforehand in those words | — |

What the shell's entries in the context menu do (7-Zip, "Send to", a vendor's command) is the
shell's doing and is not in mdfile's history; the panel never claims otherwise. Cut, Copy,
Paste, Delete and Rename in that menu are mdfile's own and are.

### 3.9 Search (mockups 10 and 11)

One box, right of the address bar; Ctrl+F focuses it.

- **Typing filters the current folder at once** (scope "This folder"): no index, no delay, the
  view mode stays.
- While the box has focus or text, a chips row shows the scope, always labelled: **This folder ·
  Subfolders · Everywhere**, then **Kind, Size, Modified** menus that write query text. Enter or
  a scope chip widens the search; the last scope used with Enter is remembered.
- **Subfolders** and **Everywhere** show a results list: Name, Folder, Date modified, Size;
  sortable; the status bar says the count and what the answer covers ("6 results · C: and D: ·
  index live", or "as of 19:42", or "walking… 4 found so far").
- Results are real rows: open, drag, rename, delete, context menu. Ctrl+Enter opens the
  containing folder in a new tab with the file selected. Esc or Back returns to the folder as it
  was. The tab shows the query with a search glyph.
- Without the service (the default), Subfolders and Everywhere stream results from a walk, and
  Everywhere shows the offer to install it. On a whole-drive search, call `StartService` if the installed service is stopped.
  Show walk results until the service is ready. Network shares are walked unless the user chose
  "Index this share" (a per-user walked index, refreshed when the share is used, labelled with
  its age).

**Query language: Sprawl's** (checked: `sprawl-core/src/query.rs:47-80`, the `HELP` table).
Supported in v1: words (AND), `"quoted phrase"`, `*` `?`, `a|b` and `a;b`, `!not`, `<groups>`, a
word with `\` or `path:` against the full path, `ext:`, `size:` and bare `>1gb`, `dm:` in all its
forms, `folder:` / `file:`, `regex:`, `case:`, `exact:`, `parent:`, `attrib:`, `len:`, the kind
macros `pic:` `video:` `audio:` `doc:` `exe:` `zip:`. `dc:` and `da:` are read per match. Not in
v1, and reported as "not supported here yet" rather than treated as text: `child:`,
`childcount:`, `childfilecount:`, `compressed:`, `dupe:`, `sizedupe:`, `depth:`, and `size:` on
folders (folder totals come with the folder-size feature). A bad value in a known predicate is
underlined with the parser's message. A "?" chip opens the syntax table.

### 3.10 Errors, and slow or offline locations (mockup 17)

**The UI thread never calls the file system or the shell**: not `exists`, not `metadata`, not a
drive label, not an icon for a UNC path. Every path question is a request to a worker with a
deadline and a message back.

Keep the previous content until the first usable batch arrives or 150 ms elapses. Show streamed
rows as soon as they are usable. If no rows are ready at 150 ms, show the thin progress line.
[S8 streaming follow-up](spikes/s8-lean.md#proposed-plan-follow-ups)

| After | The pane shows |
|---|---|
| 2 s | "Connecting to \\\\nas\\media… · Cancel" |
| failure or 15 s | An error page: a plain sentence, the system's message in small type, Retry, Go back, Open Network settings |

A stuck read is abandoned (and cancelled with `CancelSynchronousIo` where possible), never
joined; blocked work is capped per server so retries cannot pile up threads. A host that timed
out is unreachable for 30 s for everyone (tabs, sidebar, completion). A share that drops while
shown keeps its last listing, dimmed and dated, with "Connection lost · Retry"; destructive
actions wait for a fresh connection. On remote folders the watcher's periodic re-read is off
(the toolkit's default is every 30 s on Windows: checked, `APP/dirwatch.rs:683`); they refresh on
focus, on reconnect and on F5.

Ordinary errors are sentences with a way out, where the thing happened: a taken name under the
rename field; access denied as a page with "Open in Explorer"; a file in use as a failed row
with Retry. mdfile never restarts itself as administrator.

### 3.11 Settings (mockup 18)

A tab with seven short pages: General, Appearance, File operations, Search, Windows integration,
Keyboard, About. Each page ends in one folded "Advanced" group. No setting is needed to make the
program look right. The default-file-manager switch is on General with a Test button and the
sentence "You can switch back here at any time". General holds one New tab / New window setting
for Win+E and the pinned taskbar Explorer button when mdfile already has a window
open. New tab is the default. The matching launch fields were observed only on build 26100.1742,
with the inputs attributed by the worker. Explicit New window, `--open` and
`--select` keep their own routing. Until M6, New window uses a second process with its own queue
and undo history. [S1 launch evidence](spikes/s1-handler-keys.md) ·
[S6 routing and sizing](spikes/s6-windows.md#size-and-implementation-order)

Search holds the service settings for install, remove, idle time and "keep no index on disk".
Its Advanced switch "Keep the search service running" is off by default.

---

## 4. The look (decided)

**Look A, the mdview family, with the own drawn icon set, is the default.** The owner chose it
after the mockups (`00-look-compare.html`, `01-icons-compare.html`). Sizes and colours are the
toolkit's own (section 3.1); the drawn set is one warm filled folder and a page outline with a
small coloured mark per family (document, sheet, slides, PDF, image, video, audio, archive, code,
text, program).

**Programs, shortcuts and `.ico` files show their own embedded icon even with the drawn set.** A
drawn set cannot know an application's icon, and a column of identical "program" pages would hide
exactly the information people look for in a Downloads or Start-menu folder. So:

- every row is drawn at once with its drawn family icon;
- for `.exe`, `.lnk`, `.ico`, `.cur`, `.msi` and types whose registered icon is "the file itself",
  the real icon is fetched **in the shell host**, for visible rows only, a few at a time, keyed by
  path, size and change time, and replaces the drawn one when it arrives (cached on disk, so a
  folder seen before is complete in its first frame);
- never on a share that is marked slow, and never overlay icons in v1;
- until the shell host exists (M5), those files show the drawn "program" and "shortcut" icons.

## 4a. Theme options: look B and system icons, costed

The owner wants both as options **only if they are cheap**. Estimates are in agent-days with
review; they are estimates, not measurements.

| Option | What has to be designed in from day one | Cost of the design-in | Cost of the option itself | Running cost | Verdict |
|---|---|---|---|---|---|
| **Look B** (Fluent-like) | Every metric, radius and style choice comes from one `Skin` struct instead of constants: title and bar height, tab shape (curved / flat), row and header height, sidebar width and inset, font size, corner radius, selection style (fill / fill + pill), "content on a rounded layer" yes/no, backdrop on/off. mdfile's own layout code reads only the struct. The toolkit's `chrome.rs` and `pane.rs` keep `TITLE_H`, `BAR_H`, `TAB_MIN`, `ROW`, `ROW_H` as `pub const` today (checked), so their draw functions need variants that take the sizes from the caller: roadmap CS5 already asks for a tab "that can be placed and styled" | 2–3 days, in M1 (toolkit item 6 and `skin.rs`) | About 5–7 days: the flat tab, 4 px radii, the layer card, the two selection styles, a second set of palette values, and checking every screen. **Real Mica is not the expensive part:** the toolkit already has a system backdrop under softbuffer (checked: `frost.rs` marks chrome pixels and keys them out to transparency; `platform.rs` sets the DWM backdrop type), off by default as in mdview. The static gradient fake is not needed on Windows 11; on Windows 10 and Linux look B simply has a flat frame. No icon font: B keeps the drawn glyphs at a thinner stroke, as the mockups do | Every new screen is checked in two looks × two themes, for good. This is the real cost | **Design it in now, build it after 1.0.** The struct is cheap and also gives the "Roomy / Dense" density setting for free. The look itself adds nothing a user needs for 1.0 and doubles visual review during the months when every screen is new |
| **System icons** for all file types | One icon-source interface from M1: `icon_for(entry) → drawn icon now, maybe pixels later`, with a cache keyed by (extension *or* path + change time, size, scale) and a "replace when it arrives" path in the list and grid. Nothing in the views knows where an icon came from | 1 day, in M1 (task 12) | About 3–4 days **on top of** the embedded-icon pipeline that section 4 needs anyway: ask the shell host by extension as well (one request per extension, not per file), an atlas file per scale so they are present at the next start without the helper, and dropping the atlas when Windows says associations changed | Small: one more switch to test in the list and grid | **Keep it, as an Appearance switch "Use Windows icons for file types", off by default, shipped in M5** with the shell host. It is cheap precisely because programs and shortcuts need the same pipeline. Folders, drives, the sidebar and all chrome stay drawn in either setting |

What is deliberately not offered: a per-user icon theme format, mixing looks per region, or
system icons in the sidebar. Each would turn two cheap switches into a theming system.

---

## 5. Architecture

### 5.1 Repository `Kaan88/mdfile`

```
mdfile/
  Cargo.toml              workspace; pins markdown-shared-rs by commit from M1. Add commit pins for mdindex-ipc and mdindex-query when those crates are extracted in M4.
  crates/
    mdfile-core/          portable, no unsafe, no window: everything testable headless
      location.rs         Location { Folder(path), Home, Search(query, scope) }
      address.rs          parsing: env, shell:, UNC, file://, quotes; completion requests
      session.rs          tabs → panes; history; closed-tab stack; save and restore
      listing.rs          a pane's listing: dirlist + dirwatch + load stages + reachability
      treelist.rs         the Tree view: one flat row list over several listings
      viewprefs.rs        per-folder view, sort, column widths (a small LRU file)
      commands.rs         the command table: ids, names, default keys, enable rules
      search.rs           index client, local filter, walk fallback, walked share indexes
      ops.rs              what the UI asks of the operation engine; the history view
      net.rs              host reachability cache, deadlines, per-server caps
    mdfile-win/           Windows only: every unsafe line and all COM of the application
      helper.rs           the --shell-host process: its loop and its pipe
      menu.rs             context menu through the toolkit's F7 piece: read the shell's menu
                          as a tree, invoke by id, the native popup as fallback
      quick.rs            Quick access: read, pin, unpin
      known.rs            known folders, shell: names
      register.rs         default-handler keys: write, test, compare-and-restore
      shellwin.rs         the shell-window registration for "show in folder"
      props.rs            Properties, Open with
    mdfile/               the exe
      main.rs             arguments; single-instance hand-over before anything else; mode switch
      app.rs              host::App: events, layout, draw
      skin.rs             every metric, radius and style choice of the look in one struct (4a)
      icons.rs            icon source: drawn at once, replaced by embedded/system pixels
      chrome.rs sidebar.rs listview.rs gridview.rs treeview.rs split.rs statusbar.rs
      palette.rs queue_ui.rs conflict_ui.rs search_ui.rs settings.rs home.rs
  docs/                   BRIEF, PLAN, research, mockups
  spikes/                 M0 throwaway code
  tests/                  headless tests, UIA scripts, the measurement scripts
```

One exe, four modes: the file manager; `--shell-host` (the helper); `--open <path>` /
`--select <path>…` (the launcher path: hand over to the running instance and exit, before fonts,
winit or settings are touched); `--restore-explorer`. Linux later replaces `mdfile-win` with an
XDG crate; nothing in `mdfile-core` knows Windows types.

### 5.2 Threads and processes

| Thread or process | Work | Starts |
|---|---|---|
| UI thread | winit loop, drawing, OLE drop target and drag source | at launch |
| Listing pool, 4 workers (`pool`) | folder reads, completion, stat; generation numbers drop stale work; separate lanes for local and remote | first listing |
| Watchers (`dirwatch`) | one per shown folder and per expanded branch, not per restored tab | with a listing |
| Icon thread | decoding and the icon cache only; every shell icon call is made in the helper | after the first frame |
| Thumbnail workers, 2, low priority | `thumbs` | first grid view |
| Operation coordinator; per physical device, a bounded set of copy workers (§5.4) | the F3 engine | first operation |
| Index client | pipe I/O | first search |
| Volumes | a hidden window for shell change notifications | after the first frame |
| **Helper process** (`mdfile.exe --shell-host`) | shell menu, per-file icons, shell thumbnails, Quick access, Properties, Open with | first need. Exits after 5 idle minutes once its command windows have closed. [S4 lifetime check](spikes/s4-menu.md#open-questions-and-plan-proposals) |
| **Index service** (`mdindex.exe`, LocalSystem, optional) | MFT read or saved index + USN replay, queries | By default, starts on demand for whole-drive search and exits after 10 idle minutes. The Advanced switch can keep it running. |

At rest with one tab: about 8 threads, the same as mdview.

**Process and window state.** Split them from M1. The process owns the queue, journal, undo
history, settings and shared caches. Each window key owns tabs, panes, selections, focus, popups
and placement. For W1b, one winit loop opens later windows and routes events by window ID,
including accessibility and IME, with per-window surfaces, redraws and timers. Share compatible
drawing caches. A second `host::run` returned `RecreationAttempt`. In the Windows harness, one
loop opened, painted, resized and closed three HWNDs. Client-pixel readbacks confirmed that the
remaining windows still painted after the first two closes. A failed later open must report an
error and release the partial window and its resources. Existing windows must keep running
and the next open must succeed. Keep handover delivery alive when the published window closes.
[S6 Windows run and host blockers](spikes/s6-windows.md)

### 5.3 The listing model (100,000+ entries)

Three additions go into the toolkit as **F1b**.

1. **Streaming.** Deliver batches (first after about 30 ms, then every 100 ms) through the existing
   `apply` path. Present usable rows before the full list is ready and trace both milestones in §1.
2. **Compact entries and indexes.** Store the folder once, names in one arena as lossless OS
   strings, and times as integers. The Windows headless fixture used 44.55 MB for 100,000 entries
   and another 13.95 MB for `Listing`. The compact entry estimate is 5.17 MB for that fixture.
   Budget and compact the normalized-name keys and path index as well. The existing entries
   each hold a full path, so the fixture's long root contributed to the measured entry size.
3. **Off-thread listing preparation and disposal.** Build sort keys, indexes and the visible
   row mapping off the UI thread as well as sorting and dropping large lists. On the quiet warm
   100,000-entry run, `Listing::set_entries` held the UI thread for 115.8 ms median. Remeasure
   plain Details and the grid after the change.

[S8 headless allocations](spikes/s8-lean.md#headless-dirlist) ·
[S8 Windows listing timings](spikes/s8-lean.md#phase-2-on-windows)

Plus per entry: attribute bits (system, read-only, reparse kind, offline/placeholder), so that
junctions and cloud placeholders are marked and never read by accident. The file-type text is a
per-extension lookup cached with the icons, never per entry. Hard links are separate rows.

Drawing is virtualised: only visible rows are shaped; shaped names are cached while in view;
column auto-width uses visible rows only. Search results are not a listing: the service keeps the
result set and the client fetches rows by window, scrolling on the `f64` viewport (a million rows
exceed what `rows::Rows`' `f32` holds exactly). The accessibility tree exposes visible and focused
rows plus the full count, not 100,000 nodes.

### 5.4 The operation engine (F3, in the toolkit)

Built the way the toolkit's `moves` and `runs` are: every disk call behind a trait, the real disk
as one implementation and a fake that can fail at any step as the other. **The rule behind every
step: when mdfile is not sure which version holds the owner's work, it keeps every version and
says what happened.** Revised on 2026-12-20 after an independent review
([Astra's file operations review](research/astra-fileops-review-20261220.md)); the owner accepted
its four trade-offs (BRIEF, "Follow-up: file operation safety").

- **Plan** on a worker: walk the sources once, reusing what the enumeration already returned
  (size, attributes, times, reparse tag) instead of asking again per file. Build the steps, find
  conflicts, check free space, names and path lengths, including a suffix that would push a name
  past 255 characters. Resolve identities, not path strings: volume and 128-bit file ID of each
  source, each destination and the nearest existing destination parent, so a copy onto itself or
  into its own subfolder is refused even through a mapped drive, `subst`, a junction, a hard link
  or a UNC path. Drop a child already covered by a selected parent. Where identities cannot be
  compared (some network paths), refuse destructive steps. Check each source's features against
  the destination's file system (below). Nothing is written.
- **Ask** once (conflicts; "no Recycle Bin on this volume"; "not enough space"; "this destination
  cannot keep some of these files' data").
- **Journal:** `%LOCALAPPDATA%\mdfile\ops\<id>.journal`, append-only, versioned, checksummed lines
  with sequence numbers, lossless UTF-16 names, opened exclusively by one process. It records
  transitions, not just completions: the plan; each destination's identity, taken from the
  destination handle `CopyFile2` passes to its callback when the first stream starts; completed
  copies; verification; backup names; the intent to delete a source; the deletion itself. Batch
  ordinary completion lines (start from 64–256 lines or 100–250 ms and measure). Flush the journal
  before every irreversible step. If a journal write or flush fails, stop destructive work.
  Unfinished journals are kept regardless of the 30-day history limit. Recovery runs after the
  first frame, on a worker, and running it twice changes nothing more.
- **Copy:** `CopyFile2` with `COPY_FILE_FAIL_IF_EXISTS` (keeps alternate streams, extended
  attributes, file attributes and times, not security descriptors; pause and cancel through its
  callback), straight to the real name for new files (owner, 2026-12-20; Yazi's code and
  rustyfiles' do the same). Leave Windows' own optimisations on (ReFS and Dev Drive block cloning,
  ODX and SMB server-side copy); turn on special flags such as `COPY_FILE_NO_BUFFERING` only after
  measuring them. Do not use restartable copies on SMB; restart an interrupted file instead.
  Several files at once, chosen from both ends and the workload, with one budget per physical
  device shared by all jobs:

  | Storage | Many small files | Large files |
  |---|---:|---:|
  | NVMe | 8–16 | 2–4 |
  | SATA SSD | 4–8 | 2 |
  | Known external SSD | 2–4 | 1–2 |
  | Network share | 2, test 4–8 | 1–2 |
  | Spinning disk, USB stick, unknown | 1 | 1 |

  On SSDs, big files start first, then small ones taken from each folder in turn; spinning disks
  keep folder order. Parent folders are created before their children; folder attributes and
  times are applied after their contents. Progress is counted per worker and published 10–20 times
  a second; the chunk callback does no allocation, formatting, journal write or UI message.
- **What a copy must keep.** Ordinary files: data, supported times and attributes. Alternate data
  streams: kept and verified; a move stops if the destination cannot hold them (FAT32, exFAT).
  EFS-encrypted files: never silently become plain text; the source stays if encryption cannot be
  kept. Sparse files: `COPY_FILE_ENABLE_SPARSE_COPY` where supported (Windows 11 22H2+), with the
  expanded size checked otherwise. Hard links: copies are separate files and are never described
  as keeping the link. Symbolic links: copied as links where supported, otherwise reported.
  Junctions and unknown reparse points: never traversed automatically; unsupported kinds are
  skipped and listed. Cloud placeholders (OneDrive): never downloaded by planning, checking or
  recovery; only an intentional copy of their contents does that. Nothing is discarded silently
  during a move: say what would be lost and keep the original. A copy to a place that keeps no
  attributes or dates finishes, and its report names what each file and folder lost.
- **Same-volume move:** a rename that never replaces. A case-only rename is a rename, through a
  unique intermediate name only where needed, with both steps journalled.
- **Cross-volume move:** the source is held against changes and deletion while it is copied (an
  open handle that shares read only), whatever its size. Then the destination is flushed
  (`FlushFileBuffers`, result checked) and confirmed against a source that did not change; a full
  content comparison, including streams, is on by default when either end is a network share or
  removable drive and optional between local drives. The permission to delete is journalled and
  flushed; the source is checked again and removed through a verified handle, so a different file
  that took its name cannot be deleted; the removal is journalled. Many verified files can share
  one flush. Any failed check, lost connection, write error or uncertain device identity keeps
  the source and reports the move as incomplete. Source folders are removed only when every
  planned item left them and they are empty; a child that appeared during the move survives.
- **Replace:** copy the new version to a unique, short, exclusively created temporary name on
  the destination volume, flush it and verify it. Rename the old file to a private backup name on
  the same volume (instant, no second copy), rename the new one in without replacing, and only
  then send the backup to the Recycle Bin. Every transition is journalled first. If another file
  took the name meanwhile, keep all versions and ask. Never force a replace through a sharing
  violation. `ReplaceFileW` with a backup is worth testing for ordinary local files, but it can
  carry over the old file's streams, encryption and security, so it needs its own tests first.
  *As built (2026-12-23):* the temporary name is `~mdfile-xxxxxxxx.tmp`. The backup's name is one
  its owner can recognise, `report (replaced 1a2b3c).docx`, because the bin shows it and because
  it stays where there is no bin. The backups go to the bin together at the end of the job. On one
  volume a move needs no temporary: the source itself takes the name. The old file is checked
  again right before it moves, and an edited or swapped one keeps its place. Only a name that the
  plan asked about is replaced: one that was taken since is reported, with all versions kept.
  Between the two renames the name is free for a moment. The new file gets the folder's access
  rights, not the old file's. A move onto a folder of the same name merges on one volume too.
- **Cancel, pause, crash.** `COPYFILE2_PROGRESS_CANCEL` deletes the partial file;
  `COPYFILE2_PROGRESS_STOP` and `PAUSE` leave it, and `PAUSE` cannot be combined with
  `COPY_FILE_RESTARTABLE`. Each in-flight file ends in one recorded state: cancelled, completed,
  paused or interrupted, including a cancel that arrives on the last callback. After a crash or
  power loss, each unfinished copy is reconciled with the journal:

  | Recovery finds | Action |
  |---|---|
  | Destination absent | Offer to restart |
  | Destination identity matches the recorded one | Copy again over it (mdfile's own file), then continue |
  | Destination matches the complete source content | Offer to accept it as done. It is not recorded as mdfile's own, so undo keeps it |
  | A real-name file whose ownership or contents cannot be established | Keep it and report it |
  | A different file identity | Leave it untouched |
  | Source missing or changed | Keep the destination; ask |

  A file is never deleted only because its completion line is missing, and its full size never
  counts as proof that it is complete. "Keep both" stays answered: the journal has it, and a
  resume asks again only about names nobody answered for. So does an answer for a single name;
  the latest one holds.
- **Finish and undo.** The completed journal is the undo record. Undo runs it backwards through
  the same engine as a job in the same queue. It never removes a file whose current contents
  cannot be matched to what mdfile wrote (size and time are not enough: use a content
  fingerprint where one was recorded, else compare with an unchanged source, else ask), and it
  prefers recoverable removal when unsure. It restores backups and bin tickets without
  overwriting a file that appeared since.
- **The bin: Windows' engine, not our own writer** (2026-12-20). Recycle with `IFileOperation` in
  the helper process (`FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NO_UI | FOFX_EARLYFAILURE`, as
  Yazi does, and `FOF_NO_CONNECTED_ELEMENTS`: without it Windows takes `page_files` along with
  `page.htm` and does not say so, seen on 2026-12-23), in small batches until the callbacks are
  proven at scale. Its progress sink rejects
  an item in `PreDeleteItem` when `TSF_DELETE_RECYCLE_IF_POSSIBLE` is not set (Microsoft documents
  that flag only as "recycle if possible", so this is a guard, not a guarantee: Windows sets it for
  an item larger than its bin, then deletes that for good and reports success, seen on
  2026-12-23), measures the item against the bin there once more, with a margin, and holds a file
  against writers until it has moved. An item
  counts as recycled only when `PostDeleteItem` reports success and returns the new bin item. Also
  check `GetAnyOperationsAborted`, even when `PerformOperations` fails: S7's locked fixture
  returned a per-item failure although the top-level call succeeded. Uncertain, oversized or
  unsupported items are refused before submission and offered the separately confirmed permanent
  delete of §3.8; a failed recycle is never retried as a permanent delete. A helper timeout means
  "outcome unknown": reconcile before any retry. If a test ever shows a silent permanent delete
  despite these checks, that configuration is blocked. Yazi's MIT-licensed Windows bin code
  (`yazi-fs/src/trash/windows`, read at `cc02615`) is the starting point, with its licence notice;
  it also lists, restores and empties the bin through the shell. Journal the original volume,
  UTF-16 path, source identity and the bin item's `$R` name as the ticket. Restore by that ticket
  and resolve destination conflicts through the engine; reconcile an orphan `$I` only after
  verifying its payload was restored. Preserve creation and last-write times and report observed
  directory access-time drift. In S7 the shell path recycled every eligible fixture and its
  undelete verb restored each exact ticket, including the same-basename pairs in reverse order.
  The toolkit's `recycle` feature no longer uses the archived `trash` crate (toolkit #423, at pin
  `480d3c9b`): on Windows it makes the same recycle-only shell call itself. It has no durable
  ticket, helper process or quota check, so F3 still brings its own. [S7 deletion and restore](spikes/s7-bin-pins.md#deletion-and-restore)
- **Bin policy and recovery.** On a worker, resolve policy and estimate occupancy once per
  volume; treat both as estimates. Budget the batch, refresh the quota check before committing
  changes and use the explicit permanent-delete confirmation in §3.8 when there is no bin. Test
  disabled or missing settings, full bins, items too large for the bin, occupancy changing between
  planning and running, concurrent changes, a helper killed before and after `PostDeleteItem`,
  and restore collisions on disposable volumes. Recover from the durable journal in a fresh
  process and test writes through a surviving hard-link name while the deleted name is in the bin.
  [S7 volume policy and follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes)
- **Delete speed.** Measure permanent delete and recycling separately, at 10,000 files, not from
  S7's single items. Reuse the helper and batch shell calls while keeping per-item results and
  tickets. Compare recycling a folder as one item with recycling its children. Permanent delete:
  bounded parallel file deletion, then folders deepest first. Never delete a child that was not in
  the approved plan.
- **Invariants, tested first on the fake file system:** for every operation kind, fail the n-th
  call for every n and assert: no source is gone unless its copy was flushed and confirmed; no
  uncertain file is silently destroyed, and no incomplete copy is reported as complete; no file is
  ever lost in place of one that was there; the journal describes exactly what was done; undo
  after any prefix restores the starting tree or says precisely what it could not; a resumed job
  ends where an uninterrupted one would. Then on real NTFS, SMB, a USB stick and FAT32/exFAT, with
  process kills and, separately, power loss in a disposable VM (killing mdfile leaves Windows'
  cache alive). Each run compares the surviving tree with a saved manifest: names, contents,
  streams, identities where meaningful, and untouched sentinel files. The 34 release gates are in
  [the review's acceptance tests](research/astra-fileops-review-20261220.md#4-concrete-m3-acceptance-tests).
- **Measuring.** The `robocopy /MT:16` target in §1 applies to the production path: planning,
  conflicts, identity recording, journal writes and progress included. Record three times: when
  the copy reports success, when the needed file and journal flushes finished, and when content
  and metadata were confirmed; compare like with like. Cover NVMe, SATA SSD, HDD, USB stick,
  external SSD and SMB; warm, after reboot and larger than RAM; Defender on (with the off
  baseline); 1 to 16 copies at once; empty to 32 GB files; one folder, 100 folders, deep trees and
  100,000 files; empty, partly and fully conflicting and nearly full destinations. Check every
  file of every timed round outside the timed interval. A faster unsafe copy never makes up for a
  failed safety test. [Copy speed results](spikes/copy-speed.md)

### 5.5 Search: the walk by default, an optional on-demand index service

**Decision.** mdfile searches whole drives by walking. The optional `mdindex` service (its own
repository `Kaan88/mdindex`, shared with Sprawl) accelerates that search. Installation is opt-in.
By default the service starts on demand for whole-drive search and exits after 10 idle minutes;
after it exits, SCM reports PID 0 until the next search needs it. The saved index stays on disk
by default. An Advanced switch, off by default, keeps it running for owners who accept a resident
process.

The service keeps whole-drive index memory outside the 30–50 MB file manager budget. It also
has the privilege to enumerate and read the MFT and maintain the index of names. An unelevated
root-directory handle can query the journal and resume
`FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` from a saved cursor, but its sampled V3 records carried file
and parent IDs with zero file names. The unelevated account could not enumerate the MFT.
[S5 NTFS probes](spikes/s5-index.md#unelevated-ntfs-probes)

**UAC, stated plainly.** Installing the service asks for administrator permission **once**. After
that, neither mdfile nor Explorer ever shows a UAC prompt because of it: mdfile starts the
service through the service manager with a right the installer granted, which needs no elevation,
and Explorer has nothing to do with it. Removing the service asks once more.

**How it runs**

1. **Not installed (the default).** "Everywhere" walks the drives as the current user and streams
   results; the results page offers "Install" (mockup 11) and Settings → Search has the same
   switch. Nothing else changes.
2. **Install** (one UAC prompt): copies `mdindex.exe` to `%ProgramFiles%\mdindex\` (never a
   user-writable folder), registers it as a **demand-start** service running as LocalSystem with a
   write-restricted token, and sets the service's security descriptor so that interactive users
   may start it and query its status (and nothing else: not stop, not reconfigure).
3. **Whole-drive search.** On a whole-drive search, call `StartService` if the installed service is stopped.
   Connect to `\\.\pipe\mdindex` and show walk results until the service says it is ready. The service
   either loads its saved index and replays the USN journal from the saved cursor, or, when there
   is no saved index, the journal has wrapped, the journal ID changed or the volume is a different
   one, reads the file table again.
4. **While running** it follows the journal. Use S5's cooperative 250 ms or four-batch replay
   limit across the requested volumes as the M4 starting point. Checkpoint at the first unread
   USN, report catch-up and cursor lag, and verify that replay resumes from the committed cursor.
   Retry quarantined file references in bounded work even when journal lag is zero. S5's offline
   and live fixture results matched fresh walks after catch-up. The synthetic expired cursor
   triggered a successful rebuild. M4 must verify a 24-hour replay and a genuine journal reset or wrap.
   [S5 replay follow-up](spikes/s5-index.md#journal-failure-follow-up) ·
   [S5 run 3](spikes/s5-index.md#third-phase-b-run-on-2026-12-14)
5. **Idle exit.** With the Advanced switch off, the service exits after the configured idle period, which
   defaults to 10 minutes. If snapshot storage is enabled, it first saves the index,
   journal ID and cursor together.
   The idle period is adjustable from 1 to 60 minutes. When "Keep the search service running" is
   on, the service starts automatically and stays running.

**Service start rights and unelevated journal access**

- A service's security descriptor can grant start to ordinary users: Windows' own `wuauserv` is
  demand-start and its descriptor gives Authenticated Users `RP` (SERVICE_START)
  (`sc sdshow wuauserv`: `(A;;CCLCSWRPLORC;;;AU)`). Microsoft's page says `StartService` needs
  exactly that right on the handle, and that by default only LocalSystem and Administrators have
  it, which is why the installer must set the descriptor.
- S5 confirmed an enrolled medium-integrity client can start the demand-start service and
  query its pipe without UAC. SCM denied stop and reconfiguration, and the pipe rejected a
  restricted token. The spike service and its files were gone after reboot.
  [S5 installed run](spikes/s5-index.md#third-phase-b-run-on-2026-12-14) ·
  [S5 after-reboot removal check](spikes/s5-index.md#after-reboot-removal-check)
- Use a one-shot diagnostic in M4 to measure the minimum working privilege set.
  [S5 pre-install checks](spikes/s5-index.md#service-design-and-pre-install-checks)
- `FSCTL_QUERY_USN_JOURNAL` on an unelevated NTFS root-directory handle returns the journal ID
  and cursors. mdfile can use those to check whether a saved cursor is current, behind or
  invalid before starting the service. The same account could not open a raw volume for
  reading or bootstrap the whole-drive name index with `FSCTL_ENUM_USN_DATA`.
  [S5 NTFS probes](spikes/s5-index.md#unelevated-ntfs-probes)

**Access model: enrolled accounts** (settled). The pipe's DACL admits the accounts enrolled at
install (the installing user; more through an elevated command), and they can see the name of
every file on the indexed drives, which the install text says in those words. Anyone interactive
may *start* the service, which reveals nothing. Why not per-user filtering now: on the owner's
one-person PCs it changes nothing, and checking each result against the caller's rights is what
costs the speed (Astra's own caveat). Each record keeps its security ID so that filtering can be
added; it is required before the service is recommended on a shared PC.

**The index file.** Use compact flat arrays in `%ProgramData%\mdindex\`, readable only by SYSTEM
and Administrators and mapped while the service runs. Build the compact mapped snapshot and test whether startup plus replay reaches the ≤ 2 s
first-reply target. The spike's heap-backed snapshot took 2.70 s. The "Keep no index on disk"
option stays off by default. When enabled, the service reads the file table at each start and
keeps no snapshot on disk. [S5 restart timings](spikes/s5-index.md#third-phase-b-run-on-2026-12-14)

**Installed S5 run 3, owner's C: volume, about 6.15 million names.** The client measured full
replies for a name query including its first rows. Walk results show during startup and recovery.
Without the service, whole-drive walks stream as they find results.

| Measurement | Windows result | M4 check |
|---|---|---|
| Raw MFT start | 5.59 s startup, 7.06 s to first reply | Track separately from restart and recovery |
| Saved-index restart | 2.29 s startup with replay, 2.70 s to first reply | ≤ 2 s to first reply, including startup and replay |
| Warm name replies | 31.05 ms median after raw MFT start, 31.03 ms after restart. All ten below 50 ms | Keep the 50 ms first-rows target for the query set in §1 |
| Synthetic expired cursor | 8.89 s to first reply after rebuild | Compare after catch-up and test genuine reset or wrap |
| Idle exit after saving | SCM stopped, PID 0, after 63.8 s with the spike's 60 s idle setting | Keep the product's 10-minute default |
| Saved snapshot | 373.6 MB (60.74 B/name) | Size the compact file-backed format. The earlier estimate was ~50 MB per million names |
| Active service memory | ~309 MB private commit per million names at first reply, 1.771 GiB total after raw start and 1.768 GiB after restart. Peak pagefile usage reached 1.793 GiB during recovery | Measure private commit separately from file-backed size and from mdfile |

[S5 run 3 measurements](spikes/s5-index.md#third-phase-b-run-on-2026-12-14)

Budget aggregate private commit across all volumes. Account for mapped and decoded data
separately, including overlays, packed search views, rebuilds and transient buffers. Test
deliberate admission refusal and verify that the last committed index and cursor remain usable.
Under pressure, drop the packed view and use the ordered map scan so replay can keep working.
The run stayed below the spike's 3 GiB admission ceiling. The refusal path remains for M4.
[S5 memory follow-up](spikes/s5-index.md#what-it-shows)

**Other rules, unchanged.** Keep every name of a file (hard links), unlike Sprawl's reader, which
keeps the first (checked: `mft.rs:11`, `:1494`). Fixed NTFS volumes only by default; removable
drives when the user asks; non-NTFS volumes and network shares are walked by mdfile as the user,
never by the service. The pipe is local only, versioned, size-limited, in the shape of Sprawl's
`sprawl-advisor/src/pipe.rs`; requests are `status`, `open(query, scope, sort)` → handle and
count, `rows(handle, a..b)`, `close`, `subscribe`. The service is read-only: it never opens,
lists or changes a file for a client and accepts no device path. Every answer says which volumes
it covers and how fresh it is. Uninstalling mdfile leaves the service if Sprawl uses it.

**What moves out of Sprawl** into the `mdindex` repository (Sprawl then depends on it). S5 ran
the five query, compact-index and search modules with a roughly 150-line shim for Sprawl's
tree, nodes and path/attribute helpers. Extract them with a small adapter and portable local-time
implementations of `local_midnight` and `local_day`, preserving local calendar dates for
`dm:today` and related queries. Exercise Windows path fixtures on Windows. The synthetic
Windows run had 3.50 million names and saved a 164.93 MB flat-array file (47.1 B/item).
[S5 portability notes](spikes/s5-index.md#what-it-shows) ·
[S5 Windows sizing](spikes/s5-index.md#windows-and-linux-at-3504228-entries)

At 3.50 million items, the four-core Linux runs took 7–28 ms for the name and field-query group,
51 ms for regex and 93 ms for the path query. The synthetic Windows scans took 22.4 ms for
regex and 44.5 ms for the path query. Sorting the Windows path hits by size added 116.6 ms.
In M4, measure keystroke to first displayed rows for the §1 query set, record pipe time
separately, and report regex, path and sort costs alongside the Everything comparison.
[S5 Linux results](spikes/s5-index.md#what-it-shows) ·
[S5 Windows query results](spikes/s5-index.md#windows-and-linux-at-3504228-entries)

| Crate | From Sprawl | Changes |
|---|---|---|
| `mdindex-query` (portable, no unsafe) | `query.rs`, `filter.rs`, `kinds.rs` | Evaluate against a small item trait, with the time passed in and a capability list per provider, so one parser filters a folder listing, the service index and a walk |
| `mdindex-core` (portable) | `compact.rs`, the parallel scan in `search.rs` | Build from records or a walk without Sprawl's `Tree`; name edges for hard links; a file layout that is saved and mapped; change overlay |
| `mdindex-ntfs` (Windows, unsafe) | `mft.rs`, `identity.rs` | Keep all names, the security ID and the sequence number; add the USN reader and cursor (new); fuzz the record parser, since it runs as SYSTEM |
| `mdindex-walk` | `walk.rs`, parts of `local.rs` | Streaming and cancellable; used by mdfile for everything without the service |
| `mdindex-ipc` | the pattern of `pipe.rs` | A binary protocol with result handles; the start-on-demand client |
| `mdindex` (the service) | — | New: demand start, idle exit, save and replay |

Staying in Sprawl: disk accounting, the scan tree, cleanup rules, charts, its search UI, and the
operators that need the whole scan (`dupe:`, folder totals). It does not go into
`markdown-shared-rs`: it ships a privileged binary with its own review and release rhythm.

---

### 5.6 Outside code (2026-12-21)

From an independent whole-app survey ([Astra's reuse review](research/astra-reuse-20261220.md)) and
the owner's answers. Rule: proven code with years of real use, several contributors and no sign of
being AI-written; the toolkit stays ours. Licences allowed in the exe: MIT, Apache-2.0, BSD, Zlib,
CC0, BSL-1.0 and Unicode-3.0; MPL-2.0 only for a separate file; no GPL or LGPL. Build tools whose
code does not end up in the exe (Inno Setup) are fine.

**Use what we already have first.** The toolkit already has the palette and its fuzzy matcher
(`mdshared-ui/src/palette.rs`, `mdshared-app/src/fuzzy.rs`), commands and key overrides, the
outline tree, volumes (F4), window placement (W12), settings with atomic save, single instance and
hand-over, the updater, crash reports and AccessKit. mdfile already has much of the Tree projection
(`mdfile-core/src/treelist.rs`) and the bounded thumbnail workers. Sprawl has the query language,
wildcards, date and size parsing and the MFT reader.

| Need | Use | Where it loads |
|---|---|---|
| Shell context menu, icon cache, Quick access pins | Ideas and translated code from Files (MIT, `df29d75`): `ClassicContextMenuBackend.cs`, `ContextMenuSession.cs`, `IconCache.cs`, `InitializationCache.cs` and `WindowsQuickAccessService.cs`, with its licence notice. Its menu backend is a month old, so take techniques, not its architecture | Helper |
| Quick access pins without English verb text | The shell property `System.Home.IsPinned` on Home items, as Files reads it; a missing property means "unknown", never an automatic unpin | Helper |
| Clipboard files and drag and drop | Microsoft's DragDropVisuals sample (MIT, Windows-classic-samples `434f600`) with `SHCreateDataObject`, plus S3's code; report a move as done only after it is, by the optimised-move protocol | After the first frame |
| WebP, HEIC, AVIF, RAW and video thumbnails | Windows' thumbnail providers (`IShellItemImageFactory`) and installed codecs; a plain note when a codec is missing (owner, 2026-12-21). JPEG and PNG stay on the toolkit's decoders | Helper, visible rows only |
| Copy verification | Windows' SHA-256 (BCrypt) | Operation workers |
| Search index file | `memmap2` | Service only |
| Service bookkeeping | `windows-service` (Mullvad); S5's own code keeps the access rights and install policy | Service only |
| Regular expressions | `regex` through Sprawl's query engine; measure it against `regex-lite` (same authors, built to be small, less Unicode) in a real build before choosing | Search workers |
| Folder walking without the service | The toolkit's `dirlist` worker reader first; `walkdir` (already in the lock file) only if it measures better | Search workers |
| Explorer-compatible sorting | The toolkit's comparison, checked against `StrCmpLogicalW` in fixtures | Listing workers |
| Installer | Inno Setup (owner's choice) as an external build tool | Not in the exe |

**Not used:** `nucleo-matcher` (the toolkit has a matcher), `ignore` (built for source trees),
`clipboard-win` (does not solve the OLE completion work), `blake3` (the plan uses SHA-256),
`image` with default features, `icu_*`, `toml`, `lnk`, `interprocess`, `known-folders`, `dirs`,
`self_update`, Velopack, `crash-handler`, `minidumper` and `fluent-bundle` (size or overlap);
`mft` and `usn-journal-rs` (many recent AI-made commits); `trash` (archived). Explorer++ and
Double Commander are GPL: behaviour reference only.

**Watch:** `png` 0.18.1 still panics on malformed palettes (image-png #721; fix #682 merged, not
released). The grid workers catch decoder panics; move to a fixed release when it ships.
`notify` 9.0.0 stays pinned; 9.0.1 is no reason to move.

## 6. Toolkit work, in the order mdfile needs it

"T" = goes into `markdown-shared-rs` (another application will want it); "A" = stays in mdfile.
Developed on a toolkit branch that mdfile pins, and merged when mdfile has used it, as the
roadmap's rule asks.

**At pin `480d3c9b` (2026-12-23)** the toolkit has none of F3, F5, F7, L8, L9 and several windows
(W1b). Its `docs/ROADMAP.md` leaves them to this plan: mdfile builds them, and a finished piece may
move there as a pull request. Only L8's switch for winit's drop target is built. Item 13's CS3, CS10
and CS11 are still planned in the toolkit.

| # | Item | Row | Where | Needed by |
|---|---|---|---|---|
| 1 | Breadcrumb bar with path completion | L6 (#395 merged; completion in mdfile) | T | M1 |
| 2 | Listing with streamed rows, compact entries and indexes, attribute bits and off-thread preparation. [S8 F1b follow-ups](spikes/s8-lean.md#proposed-plan-follow-ups) | F1b (new) | T | M1 |
| 3 | Volumes: drives, labels, free space, arrival/removal, never blocking; identified by volume GUID | F4 (done in the toolkit, `mdshared_app::volumes`) | T | M1 |
| 4 | Remote folders: watcher re-read off or slowed | F2 addition (new) | T | M1 |
| 5 | Glyphs: up-arrow, home, new folder, USB drive, grid, terminal | new | T | M1 |
| 6 | Chrome and pane drawing that take their metrics and radius from the caller (today `pub const` in `chrome.rs` and `pane.rs`), so a skin struct can drive them | CS5 (open) widened | T | M1 (design-in for 4a) |
| 7 | Tab with a chosen icon; tab overflow menu | CS5 (open) + new | T | M2 |
| 8 | Tree view | new | A first, T when stable | M2 |
| 9 | Shell icons as pixels: per-file (exe, lnk, ico) and, for the option, by extension with an atlas; shell thumbnails. Called in the helper process | F5 (open) | T | M5 |
| 10 | Window place and moves from the host | W12 (done in the toolkit, `window_state`) | T | M2 |
| 11 | File operations with undo: parallel `CopyFile2`, the Recycle Bin through `IFileOperation` (the toolkit's own call has no tickets), exact durable tickets, per-volume policy and recovery. [S7 bin follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes) | F3 (open, XL) | T | M3 |
| 12 | Files on the clipboard (`CF_HDROP`, preferred drop effect) | L9 (open) | T | M3 |
| 13 | Confirm dialog and text prompt models; relative time; Insert key | CS11, CS10, CS3 (open) | T | M3 |
| 14 | Shell context menu core for several items. Bind and query, read the menu as a tree with icons and lazy submenus, invoke by command ID scoped to the menu session, and forward messages for the native fallback. [S4 F7 follow-ups](spikes/s4-menu.md#open-questions-and-plan-proposals) | F7 (deferred → wanted) | T. Helper supervision, pipe and merged presentation are A | M5 |
| 15 | Windows host config to disable winit's drop target, default on for existing callers. Host-managed `Cx::run_modal` for outbound OLE. [S3 host additions](spikes/s3-ole.md#3-proposed-host-additions-a-short-list-for-a-toolkit-branch) | L8 (open) | T | M5 |
| 16 | Several windows in one host loop, sized L (4–5 weeks). Start alongside M4 or M5. [S6 sizing](spikes/s6-windows.md#size-and-implementation-order) | W1b (open) | T | M6 integration requires the Windows host checks |
| 17 | Hidden and reordered columns | L4 (open) | T | after 1.0 |
| 18 | Modal repaint recovery for lost paints, `ModalDropped` and completed work whose wake cannot be reposted. Add the full Win32 queue regression. [S3 modal recovery](spikes/s3-ole.md#modal-redraw-refinements-2026-12-14) | L8 host follow-up | T | M5 |
| 19 | Rubber-band selection over `rows` (`select::Marquee`), started from empty space; in details view a drag on the icon or name starts a drag instead (§3.4) | new | T | M1 (task 6) |

**Shared with Inbound (2026-12-14).** Inbound's Alternative B port study (`Kaan88/inbound`, `docs/plans/mdshared-port-antigravity/plan-alt-b.md`, same toolkit pin) needs several of these items. Build each once to both apps' needs and say so in its toolkit pull request:

- Item 1 (L6) is Inbound's C3 `PathBar`. Also give it an Up button, a star toggle with a flyout, `Ctrl+L` to edit, and room for an inline filter box beside it. Completion stays mdfile's.
- Item 15 and 18 (L8) underlie Inbound's C5 drag-out (`start_file_drag`, `CF_HDROP`, release pressed widgets on return). Start from S3's findings: the modal-loop redraw freeze and its fix.
- Item 9 (F5) is Inbound's C4 by-extension icons, called in-process off the UI thread; mdfile calls it from its helper process. The API must work for both.
- Item 19 is part of Inbound's C7 table polish, which also asks for double-click column-edge reset and `Shift+Left/Right` resizing.
- Item 16 (W1b) is Inbound's optional C9 pop-out windows.
- Items 2 and 3 serve Inbound's This PC pane (`dirlist`) and its free-space bar.

Already there and used as is (checked in the catalogue and code): `host`, `chrome`, `rows`,
`table`, `grid`, `select`, `rename`, `sections`, `pane`, `outline`, `splitter`, `palette`,
`commands`, `menu`, `submenu`, `infobar`, `overlay::Sheet`, toasts, `thumbs` (F6), `dirlist`
(F1), `dirwatch` (F2), `settings`, `single_mutex` + `handover`, `sister`, `notify`, `a11y`,
`updater`, `fmt`. Not usable here: `tree::FileTree` (reads on the calling thread, 4,000-row cap;
use `outline` fed by workers) and `platform::open_file` (an extension allow-list; use
`ShellExecuteEx` on a worker). Several of these have never been used by an application
(`dirlist`, `rename`, `handover`), so expect rework in M1.

---

## 7. Windows integration

**Default folder handler.** Windows has no supported setting. Three per-user keys under
`HKCU\Software\Classes`, each with an empty `REG_SZ DelegateExecute` value to mask the machine default
(checked today against Files' own `SetFilesAsDefault.reg`):

| Key | Default value | Catches |
|---|---|---|
| `Folder\shell\open\command` | `"…\mdfile.exe" --open "%1"` | Folder open verb, including the Run box and shortcuts |
| `Folder\shell\explore\command` | the same | "Explore" callers |
| `CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command` | `"…\mdfile.exe"` | Shared no-argument route for Win+E and the pinned taskbar Explorer button, observed only on build 26100.1742 under worker-reported input attribution. Both follow the existing New tab / New window setting when mdfile has a window open. [S1 launch evidence](spikes/s1-handler-keys.md) |

Before window or font work, `--open` hands a file-system folder to the running instance or
starts mdfile. Namespace targets mdfile does not show (`::{CLSID}`, Control Panel, Recycle Bin,
a phone, `search-ms:`) go through the native Explorer handoff once that path is verified.

**Native Explorer handoff.** S1's desktop new-window automation probe re-entered the stub for
Control Panel and Recycle Bin. The in-place probe logged successful navigation calls with no
matching re-entry in the retained trace. The visual results were worker-reported. In M6, test
in-place navigation in a positively identified native Explorer HWND, including a choice among
several windows. Keep the re-entry guard bounded and tied to the handoff process's lifetime.
Verify a safe way to obtain a native window when none exists and test both Control Panel and
Recycle Bin with the handler keys still installed before promising automatic handoff.
[S1 Explorer handoff](spikes/s1-handler-keys.md#explorer-handoff) ·
[S1 open checks](spikes/s1-handler-keys.md#cleanup-and-open-checks)

**Safe un-registration.**

- Offered only by an installed copy at a stable path (not a portable copy).
- Flush a lossless registry journal before editing. Record the registry view, key, value name,
  original type and exact data or absence, and the intended type and data. Read the journal
  explicitly as UTF-8. Compare values with their types and exact data, using ordinal comparison
  for strings.
- Record which mutations were attempted. On failed install, roll back only those mutations.
  Compare-and-restore changes a value only while it still matches mdfile's write. Leave a
  newer third-party choice in place and report it. Keep the journal until registry read-back
  verifies the resulting state.
  [S1 journal flaws and open checks](spikes/s1-handler-keys.md#cleanup-and-open-checks)
- **Tested at once:** after writing, mdfile opens a test folder through the shell and checks the
  request arrived at itself; if not, it reverts and says so. The Test button repeats this for
  each route and reports them separately.
- At startup, use the saved journal to identify stale paths written by mdfile. Apply the
  same compare-and-restore rules to moved-exe recovery.
- Restore is available from Settings, the palette, `mdfile.exe --restore-explorer` and the
  uninstaller. If the executable is missing, the README describes manual recovery from the
  journal using the same type-and-data checks.
- Explorer remains the desktop and taskbar shell and continues to provide the file dialogs.
  The pinned taskbar Explorer button follows the shared launch setting in §3.11.

**"Show in folder".** Test window registration for both folder identities used by the
`SHOpenFolderAndSelectItems` caller matrix. On build 26100.1742, S2's combined warm run used
two test HWNDs and separate cookies for the same folder. The path-string registration logged
the direct API's matching `SelectItem` call. The raw file-system PIDL registration logged
matching calls for Edge, Firefox and VS Code. With the handler keys alone, the direct API run
logged the folder argument and returned `E_ABORT`. [S2 caller results](spikes/s2-show-in-folder.md)

Determine how a production HWND represents both identities and updates its registration when
the active tab or folder changes. Verify cold and warm delivery, and independently verify that
revocation removes the registrations while the handler keys are still installed. Preserve
native Explorer selection for explicit `explorer.exe /select,` calls. Publish checked app
versions and Windows builds by route in the release notes.
[S2 registration and open checks](spikes/s2-show-in-folder.md#pidl-diagnostics-and-open-checks)

**Context menu (F7): one menu drawn by mdfile, the shell's entries merged in** (decided; mockup
13). All of the shell's part runs in the **helper process**.

1. The menu opens at once with mdfile's commands (Open, Open with, Cut, Copy, Paste, Rename,
   Delete, Copy path and Properties). File changes use mdfile's clipboard and undo engine.
2. Meanwhile the helper binds the parent folder and child ID lists, obtains `IContextMenu`,
   calls `QueryContextMenu` and walks the built menu for text, state, canonical verbs, icon
   pixels and submenu flags. Keep one loading row while the helper builds the tree. Append a
   timely reply under a separator without moving the active item. Drop duplicate verbs
   (`cut`, `copy`, `paste`, `delete`, `rename`, `properties`, `open`) and discard replies
   for closed menus.
3. Fill submenus on demand through `IContextMenu2/3`. Supervise both initial builds and submenu
   fills with a 2 s deadline including pipe delivery. On timeout, keep mdfile's commands
   usable and show "Windows commands unavailable · Retry". Apply watchdog termination to helpers
   that own no live command windows. If the timed-out helper owns a live command window, keep it
   alive, disable its menu commands and route Retry through a fresh helper. Invalidate command IDs
   from a killed helper so a replacement cannot invoke them.
   [S4 command-window lifetime](spikes/s4-menu.md#invoke-by-id-and-recovery)
4. Choosing a Windows command sends its ID to the helper that built the current menu. The
   helper calls `InvokeCommand`, keeps the menu object alive for the session, and tracks any
   command windows it owns. Gate idle exit and recycling on those windows closing. S4's
   Properties dialog closed with the helper. The 7-Zip result survived in its own process.
5. **Fallback.** "Show the Windows menu" and Shift+right-click open the helper's native
   `TrackPopupMenuEx` fallback. Use the 2 s watchdog for the build before native tracking.
   Keep the generic fallback for unreadable entries. Use a program name in "More from …"
   only when its attribution is verified.

Budget successful fresh builds at about 300 ms and warm builds at about 40 ms, and record
deadline failures separately. In S4 the initial medians were 282 ms inside a fresh helper and
37 ms warm round trip. The review rerun returned the drive root in 298 ms end to end. The
other 19 of 20 selections hit the 2 s deadline, and Google Drive was identified in traced
stalls. The native popup appeared in the owner's run with Google Drive quit. Finish the
classic-menu and native popup interaction checks in M5. Measure helper memory after a build
and through reuse. The initial median increase was 11,884 KiB, with one JPEG adding about
66 MiB. [S4 Windows results](spikes/s4-menu.md) ·
[S4 F7 follow-ups](spikes/s4-menu.md#open-questions-and-plan-proposals)

Several selected items are several children of one parent. A selection across folders (search
results) gets the shell's entries only when all share a parent. Shift asks for the extended
verbs; the Menu key and Shift+F10 open the menu at the focused row.

**OLE drag and drop (L8).** Use a host config switch to disable winit's own target with
`with_drag_and_drop(false)`. Call `OleInitialize` on the UI thread after the first frame and
register mdfile's `IDropTarget` for position and effects, which winit's file events lack. It hit-tests rows, breadcrumbs, tabs
and the sidebar. External drops copy paths into owned storage before releasing the data object.
Drag-over performs no folder reads. Dragging out uses `DoDragDrop` with mdfile's data object and
a drag image, queued through `Cx::run_modal` so it runs from the pump outside the host callback.
Return the result through a host message and clear the old press on return. Own-window target
callbacks can arrive during the drag. Use short, non-overlapping state borrows or queued
messages and keep diagnostics at COM boundaries and teardown from panicking.
[S3 host design](spikes/s3-ole.md#3-proposed-host-additions-a-short-list-for-a-toolkit-branch) ·
[S3 Windows result](spikes/s3-ole.md#5-windows-result)

Request pending redraws from the host during modal work, including when entering the closure.
Use Win32 update-region invalidation only while modal work is queued or running. On exit
schedule a full repaint and keep recovery pending until a visible redraw arrives. Retry from
`about_to_wait` if a native loop consumes the paint. Recover on `ModalDropped` as well. A failed
repost can also strand the wake for already-completed work. Fill the Win32 queue to its
10,000-message limit with `ModalStarted` taking the last slot, then return from the closure
without pumping so both native posts for `ModalEnded` fail. The regression must recover a visible repaint without an app redraw
request. The owner verified outbound Explorer copies with ticks on and off and repeated them
with ticks off on the revised patch. The four-second stationary hold over a lit row remains
open. [S3 modal redraw and live retest](spikes/s3-ole.md#modal-redraw-refinements-2026-12-14)

**Clipboard (L9).** `CF_HDROP` plus the preferred drop effect, both directions. Cut rows are
dimmed until pasted or the clipboard changes. When mdfile pastes something Explorer cut, mdfile
moves it and reports the performed effect so Explorer does not also delete the source. mdfile reports completion only after the move really finished, and never tells Explorer to delete a whole selection when it moved only part of it.

**Quick access sync.** Enumerate folder rows in Quick access or Home in the shell helper and
distinguish pins from frequent folders. Bind shell items and invoke the canonical
`pintohome` and `unpinfromhome` verbs. Supervise discovery and invocation with timeouts, then
re-read the shell view to confirm the result. S7 confirmed both changes even though the
handler stalled. The sampled classifier used the English unpin label and found nine pins
among twelve folders. Validate a locale-independent classifier across supported builds.
The sidebar draws from its cache at start. Keep local pins imported once and labelled
"pinned in mdfile only" as the fallback. Keep Jump List parsing out of the product.
[S7 Quick access result](spikes/s7-bin-pins.md#quick-access) ·
[S7 pin follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes)

**Volumes and network shares (F4).** Drive letters and types at once (no network wait); labels,
file system and free space per drive on workers with a deadline, network drives lazily and from
cache. Arrivals and removals from shell change notifications on a hidden window (also mapped
drives, which device broadcasts alone miss; assumed). On removal: affected jobs pause with a
message, open tabs are marked disconnected. UNC paths work in the address bar, as pins and as
tabs; credentials prompts are Windows' own.

---

## 8. Risks, ranked

| # | Risk | Mitigation | Retired by |
|---|---|---|---|
| 1 | **The default-handler role is unsupported.** The keys are convention; "show in folder" needs a registered shell window; a Windows update can change either. Failure looks like "Windows is broken" | Test before building on it; verify-and-revert at the moment of switching; make mdfile good as a non-default first, so the role is the last milestone, not the foundation; publish the route-by-route result | M6 acceptance informed by [S1](spikes/s1-handler-keys.md) and [S2](spikes/s2-show-in-folder.md) |
| 2 | **The operation engine can destroy data,** above all in replace, cancel and cross-volume move | Fake-file-system tests with a failure at every step before any UI; `CopyFile2` for the bytes; flushed and confirmed copies before a move deletes its source; a private backup when replacing; crash recovery that keeps any file it cannot prove is its own; the Recycle Bin through Windows' engine with every uncertain item refused; the owner uses it on real data only after the invariants pass | M3's test suite; S7 for the bin |
| 3 | **OLE drag and drop inside the toolkit's loop.** A nested system loop can lose a pending paint | Build the tested deferred modal path and cover failed repost after completion, including a full Win32 queue. [S3 recovery](spikes/s3-ole.md#modal-redraw-refinements-2026-12-14) | M5 toolkit regression and drag checks |
| 4 | **The merged context menu.** Lazy and owner-drawn items are harder to read. Shell extensions can stall builds and raise helper memory | Keep built-ins usable, supervise builds and submenus, verify attribution before showing an owner name, and keep the native popup as fallback. Measure successful latency, failures and memory through reuse. [S4 follow-ups](spikes/s4-menu.md#open-questions-and-plan-proposals) | S4 and M5 F7 checks |
| 5 | **The service:** a SYSTEM process parsing disk structures; a second binary; file names visible to enrolled users | Opt-in; read-only; restricted token; fuzzing; fixed drives only by default; local pipe with a DACL; plain consent text | S5 |
| 6 | **Scope.** v1 is roughly an mdview of application code, plus eight open toolkit rows (one XL, three high-risk), plus the index repository | Milestones are each usable; cut lines are named (section 9) | — |
| 7 | **Unused toolkit pieces** (`dirlist`, `rename`, `handover`) will need rework | M1 exists to shake them; budgeted | M1 |
| 8 | **A hidden blocking call on a share** undoes "never hangs" | File-system and shell calls are not reachable from the UI modules (the types live behind the worker API); a test opens a tab on a black-holed address | M1 task 9 |
| 9 | **Windows path edge cases:** long paths, trailing dots, reserved names, case-sensitive folders, non-Unicode names, junction loops, placeholders that download when read | OS strings end to end; `\\?\` paths in the engine; never follow links; placeholders never opened for thumbnails or hashes | M1, M3 tests |
| 10 | **Lean numbers under real conditions:** cold start unmeasured; under load the family's start triples | Measure from M1; three separate targets (section 1) | S8 |
| 11 | **Quick access has no documented pin contract** | Verify locale-independent classification and use labelled local pins as the fallback. [S7 pin results](spikes/s7-bin-pins.md#quick-access) | S7 and M5 |
| 12 | **Several windows in one process (W1b).** A second `host::run` returned `RecreationAttempt`. The one-loop probe painted, resized and closed three Windows HWNDs with verified pixels | Split process and window state in M1. Start toolkit W1b (L, 4–5 weeks) alongside M4 or M5, then integrate in M6 (M, about 3 weeks). Isolate later-open failures. Before M6, New window uses a second process. [S6 run and sizing](spikes/s6-windows.md) | S6 and M6 acceptance |

---

## 9. Milestones

Sizes: S about a week of focused agent work with review, M two to three, L more.

| # | Milestone | Contains | Proves | Tested by |
|---|---|---|---|---|
| **M0** | **Spikes** (8 × S, throwaway code in `spikes/`) | S1–S8 Windows runs done as of 2026-12-14. S1 and S2 ran in a disposable Windows VM | The completed runs inform the design and remaining acceptance checks below | [Spike results and open checks](spikes/README.md) |
| **M1** | **A browsing window** (M) | One window, one tab; details view; back, forward, up; breadcrumb bar; sidebar with pins and drives from cache; type-to-jump; open files; drawn icons; load stages for slow and offline locations; settings and session files; startup trace | Browsing startup, first streamed rows, complete listing, Details memory, scroll and exe size. Process and window state are separate from M1 | Headless tests of `mdfile-core`, warm traces and separate after-reboot series, a black-holed share and the 100k scroll script. [S8 baseline](spikes/s8-lean.md#phase-2-on-windows) · [S6 sizing](spikes/s6-windows.md#size-and-implementation-order) |
| **M2** | **A pleasant browser** (M) | Tabs with lazy restore; Grid view with thumbnails; Tree view; folder tree in the sidebar; palette and go-to-folder; key editor; Home; status bar; light and dark. Rename and new folder as single journalled operations. | One pane with tabs beats Explorer for looking at files; the owner can live in it read-mostly | The acceptance walk with the mouse only (open, find, rename, create a folder, go back), a UIA script, 20 restored tabs with two on a dead share and the thumbnail grid memory check |
| **M3** | **File operations and split** (L) | F3 in full on the fake file system, then the real one: copy, move, queue, conflicts, undo, verify, resume after a crash; clipboard files shared with Explorer; split with "to other pane"; Operations panel, conflict sheet, toasts. Ship Delete to Recycle Bin after F3's durable ticket, volume policy, quota and interruption-recovery checks pass. | The engine's invariants; that split plus a queue gives the commander's rhythm without its face | The failure-at-every-step suite, process kills on NTFS and SMB, bin ticket recovery in a fresh process, a surviving hard-link alias, cut/paste both ways with Explorer and the full acceptance demo (split, move 40 photos, meet a conflict, undo). [S7 bin follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes) |
| **M4** | **Search** (L; the `mdindex` work can start alongside M1) | Search box, scopes, chips, results and Ctrl+P on the walk first (no service); then the crates out of Sprawl; the optional demand-start service with MFT, compact mapped snapshots and bounded USN replay, the pipe, install/remove from Settings and Sprawl moved onto the shared crates | Whole-drive search by walking, 50 ms warm and 2 s saved-index first reply targets, no UAC after install and SCM PID 0 after idle exit in default mode | Fresh-walk comparison including 24-hour replay, genuine journal reset or wrap, committed-cursor resume, quarantined-reference retry at zero lag, hard links, removable drive swap, deliberate memory refusal, a one-shot minimum-privilege diagnostic and keystroke-to-first-row timings against Everything. [S5 run 3](spikes/s5-index.md#third-phase-b-run-on-2026-12-14) · [S5 replay follow-up](spikes/s5-index.md#journal-failure-follow-up) |
| **M5** | **The shell** (L) | The helper; the merged context menu with the native popup as fallback; Properties and Open with; embedded icons for programs, shortcuts and .ico files; the "System icons" option; shell thumbnails; OLE drag and drop both ways; Quick access sync; `shell:` paths | mdfile works with other programs as Explorer does and stays lean doing it | Drag matrix (Explorer, desktop, a browser, an editor, a mail client), modal repaint regression, 7-Zip submenu, merge and popup checks, stalled and killed helper, command-window lifetime, helper memory through reuse and pin classification and reread. Repeat builds and submenu fills with real installed extensions. With Properties open, force a build or submenu timeout in the helper that owns the window. Verify that Properties stays open, the old menu commands are disabled, and Retry uses a fresh helper. [S3 modal recovery](spikes/s3-ole.md#modal-redraw-refinements-2026-12-14) · [S4 menu follow-ups](spikes/s4-menu.md#open-questions-and-plan-proposals) · [S7 pin follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes) |
| **M6** | **Explorer replacement = 1.0** (M→L overall, including M or about 3 weeks for mdfile's window integration) | Integrate W1b after the L (4–5 weeks) toolkit branch and its Windows checks, started alongside M4 or M5. One shared queue and history, the shared Win+E and pinned taskbar Explorer button setting (new tab / new window), default-handler switch with test and restore, shell-window registration, installer and updater, accessibility pass and two weeks as the owner's default with a log of misrouted opens | The role in the brief | Cross-window queue and undo, handover after closing the receiving window, and later-open failure and recovery. With mdfile open, exercise Win+E and the pinned taskbar Explorer button separately under both choices of their shared setting. Their matching launch fields were observed only on build 26100.1742 under worker-reported input attribution. Keep explicit New window, `--open` and `--select` as separate cases. The M6 acceptance rows below cover the other Windows builds, automatic handoff with zero native Explorer windows, cold selection, revocation, uninstall and moved-exe recovery. [S1 results](spikes/s1-handler-keys.md) · [S2 results](spikes/s2-show-in-folder.md) · [S6 sizing and acceptance](spikes/s6-windows.md#size-and-implementation-order) |

**M2 on 2026-12-23.** In `main`: tabs with lazy restore, Grid with thumbnails for local folders, the
Tree view, the palette, Home on a new tab, the status bar and both themes. Open: the folder tree in
the sidebar, the key editor, rename and new folder (they need M3's engine wired to the window), and
the milestone's acceptance walk.

**Where to cut if it runs long:** optional verify-by-hash for ordinary copies (never the checks before a move deletes its source) and the per-file conflict table can follow M3;
indexed network shares can follow M4; Quick access sync can fall back to imported pins;
"show in folder" selection can ship after 1.0 with the folder merely opening. Keep the merged
menu for 1.0, with mdfile's commands available through shell timeouts and the native popup as
the fallback. Keep the journal and its tests, the helper process and the rule that the UI
thread never waits. [S4 menu follow-ups](spikes/s4-menu.md#open-questions-and-plan-proposals)

### M0 broken into tasks

Each spike has a throwaway program and a written result. S1 and S2 ran in a disposable Windows
11 VM on build 26100.1742. S5 ran on the owner's PC with approval, and removal was verified after
reboot. S1–S8 completed their Windows spike runs by 2026-12-14. The table records outstanding
checks. [Spike status](spikes/README.md) ·
[S5 after-reboot removal check](spikes/s5-index.md#after-reboot-removal-check)

| Task | Do | Done when | Windows status (2026-12-14) |
|---|---|---|---|
| S1 handler keys | Write the three keys for a stub exe that logs its arguments. Test Win+E and the pinned taskbar Explorer button separately on a clean VM. Exercise the Run box, a browser, a desktop shortcut, Control Panel and Recycle Bin. Remove the keys and check that Explorer is restored. | Record each route, the captured intent, re-entry and restoration evidence. Launch fields for Win+E and the pinned button matched on build 26100.1742 only, under worker-reported attribution. The owner decided on 2026-12-14 that both follow the existing New tab / New window setting when mdfile is open. | Done in a VM (2026-12-14). Some cells are worker-reported. Harness not for reuse. [S1 result](spikes/s1-handler-keys.md) |
| S2 show in folder | Exercise the direct API, Edge, Firefox, VS Code and explicit `explorer /select,` with S1's keys alone, path-string and raw folder PIDL registrations, and recovery after key removal. | Record per-caller folder routing and selection, COM interfaces and the evidence limits. Carry cold activation and independent revocation into M6. | Done in a VM (2026-12-14). Some cells are worker-reported. Harness not for reuse. [S2 result](spikes/s2-show-in-folder.md) |
| S3 OLE in the host | In a copy of `app_skeleton`: winit drop off, `OleInitialize`, own `IDropTarget` with position, `DoDragDrop` of two files to and from Explorer, a row highlighted under the pointer during the drag | Both directions work; the window repaints during the drag; what the host had to expose | Windows run complete. Deferred drag-in and drag-out and patched outbound Explorer Copy passed, including the revised ticks-off retest. Full Risk 3 acceptance still needs a logged four-second hold over a lit row and the completed-work full-queue repaint regression in M5. Further owner checks include inline and patched drag-in, modifiers, Esc and non-Copy outbound effects. [S3 results](spikes/s3-ole.md#5-windows-result) |
| S4 merged menu | Sprawl's `shellmenu.rs` in a second process, extended to several items. Walk the built `HMENU` into a tree (text, state, verb, icon bitmap → pixels, submenus filled on demand) and print it for 20 real files on the owner's PC; invoke by id from the tree; count owner-drawn and late-filled entries; time it. Then the fallback: the native popup shown by the helper over the main window; stall and kill the helper mid-build | A table per file type: entries read / owner-drawn / wrong; median time to the tree; invoke works; the fallback's focus, keyboard and dismissal behave | Windows run complete. The drive root returned a tree and 19 of 20 review selections timed out. The owner saw the native popup work with Google Drive quit. An owner rerun is optional. F7 acceptance still requires repeated installed-extension runs, classic-menu comparison for stalled selections, and native popup keyboard, focus and dismissal checks. [S4 results](spikes/s4-menu.md) |
| S5 index | A throwaway demand-start service whose DACL lets an interactive user start it: start it unelevated, MFT read with all names, save index + USN cursor, exit when idle, start again and replay; try `FSCTL_ENUM_USN_DATA` as the bootstrap and the unprivileged journal read; a pipe with a DACL | No UAC after install; time from StartService to first answer with and without a saved index; bytes per name on disk; replay after a day matches a fresh walk; hard links present; behaviour when the journal wrapped | Done on Windows. Run 3 passed the short installed scenario, offline and live replay, synthetic expired-cursor recovery and removal. Carry the 24-hour replay, genuine journal reset or wrap and deliberate memory-ceiling refusal into M4. [S5 run 3](spikes/s5-index.md#third-phase-b-run-on-2026-12-14) |
| S6 windows | A second `host` window in one process, or the precise blockers | A sized task list for W1b, which 1.0 needs | Done on Windows. A second `host::run` returned `RecreationAttempt`. One winit loop painted, resized and closed three HWNDs with verified pixels. Toolkit W1b is L (4–5 weeks), followed by mdfile integration M (about 3 weeks) with the M1 state split. [S6 results](spikes/s6-windows.md) |
| S7 bin and pins | Sprawl's bin writer on a folder; restore two same-named items after a restart; Explorer shows them. Enumerate Quick access; pin and unpin by verb; re-read | Restore is exact; the verbs exist or the fallback is chosen | Windows fixture run complete. Pin and unpin were independently confirmed. The inventory compared bin name sets and observed pin paths and counts. Restore after restart and a live end-to-end run of the hardened harness remain open. M3 carries the policy, quota, interruption, restore-collision and hard-link alias tests. M5 carries locale-independent pin classification and reread. [S7 results](spikes/s7-bin-pins.md) |
| S8 lean baseline | `app_skeleton` + `dirlist` on generated folders of 1,000 and 100,000 entries: trace to first frame, memory at 3 s, scroll frame times; five after-reboot starts at 1,000 entries and a separate five at 100,000 entries | The table of section 1 filled with measured numbers, and the targets restated if needed | Quiet desktop Warm and mdview comparison done. The laptop completed five measured starts per size in Warm, AfterReboot (ten distinct boots) and Flushed. A valid desktop cold series, an external first-frame timestamp and the thumbnail grid remain unmeasured. [S8 laptop results](spikes/s8-lean.md#laptop-follow-up) |

### M1 broken into tasks

Each is one pull request with tests, small enough for one agent. "T" tasks are toolkit branch
work that mdfile pins.

| # | Task | Depends on |
|---|---|---|
| 1 | Create the workspace: three crates, the toolkit pin, CI-less test script, `app.rs` from `app_skeleton` showing an empty window with the family title row and bar, every size and radius read from `skin.rs` (one skin, look A); startup trace with a "first frame" mark and the test that fails on new stages before it. Split process-owned queue, journal, history, settings and caches from tabs, panes, selection, focus and popups owned by a window key. [S6 state split](spikes/s6-windows.md#size-and-implementation-order) | — |
| 1a | **T: CS5 metric-driven chrome and panes.** Add backward-compatible chrome and pane layout, drawing and hit-testing variants that take caller-supplied metrics and radii, keeping look A defaults for existing applications. Pin the toolkit change and route mdfile's skin through these APIs; test default equivalence and non-default metrics. Needed before tasks 6 and 11. | 1 |
| 1b | **T: host switch to turn off winit's drop target** (§6 item 15, from S3), so no OLE starts before first frame (winit's own taskbar `CoInitializeEx` stays, see §1); mdfile sets it once pinned. Needed before task 14's measurement. Toolkit PR Kaan88/markdown-shared-rs#391 | — |
| 2 | `mdfile-core::location` and `address`: parse quoted paths, slashes, `file://`, UNC, `%env%`, relative paths; table-driven tests (no disk) | 1 |
| 3 | `mdfile-core::listing`: a pane's listing over `dirlist` + `dirwatch` with the load stages (150 ms / 2 s / 15 s) as a state machine driven by a fake clock. Use generation numbers and apply streamed batches as they arrive. [S8 streaming follow-up](spikes/s8-lean.md#proposed-plan-follow-ups) | 1, 4 |
| 4 | T: F1b part 1, stream usable batches from `FolderRead` before the full listing is prepared. [S8 streaming follow-up](spikes/s8-lean.md#proposed-plan-follow-ups) | — |
| 5 | F1b part 2 integrated in `mdfile-core::listing`: `CompactRead` streams OS-string names and attribute bits; workers prepare sorted and filtered views, compact keys and path indexes, and retire large buffers. Watch changes trigger compact refreshes. [S8 headless measurements](spikes/s8-lean.md#headless-dirlist); window measurements in task 14. | 4 |
| 6 | Details view: `rows` + `table` + `select` over the listing; hover, selection, focus ring, type-to-jump, rubber band (§6 item 19, T); column widths saved | 3 |
| 7 | Navigation: back, forward, up with scroll and selection restore; mouse buttons 4/5; the keys of section 3.5 that apply | 6 |
| 8 | L6 (#395) integrated on `m1/08-pathbar`: segments, sibling menus, middle collapse, editable address, bounded completion and file-target probes via task 9. `Destination` feeds the active listing; task 6 supplies Details and task 7 adds history. The explicit Search row preserves the draft and reports unavailability until search has a worker. | 2, 9 |
| 9 | `mdfile-core::net`: reachability cache, deadlines, per-server cap, abandoned reads; test with a black-holed address that the UI thread never blocks over 16 ms | 3 |
| 10 | T: F4 volumes (letters and types at once, labels and free space on workers, change notifications), with a cache file | — |
| 11 | Sidebar: `sections` + `pane` with Pinned (known folders for now) and Drives from the cache; collapse state saved; Ctrl+B | 10 |
| 12 | Open files with `ShellExecuteEx` on a worker; drawn icon set (folder + families) behind the icon-source interface of 4a, and the missing glyphs incl. the Tree view toggle (T) | 6 |
| 13 | Session and settings files: one tab's path, view, sort, window place; atomic save and restore. Keep placement and tabs window-local and settings process-wide. [S6 state split](spikes/s6-windows.md#size-and-implementation-order) | 7 |
| 14 | Measure browsing startup, first streamed rows, complete listing, Details memory, scroll and exe size. Run 30 quiet warm starts and track the five 1,000-entry after-reboot starts separately. Measure 100,000 entries after reboot in a separate five-boot series. Measure the thumbnail grid in M2, the index in M4, and the helper in M5. Check offline, access denied and empty-folder pages. Write `docs/measurements/m1.md`. [S8 baseline and targets](spikes/s8-lean.md#plan-1-measurements) | all |

### M3 broken into tasks

Each is one pull request. The engine starts in `mdfile-core` (like the Tree
projection, §6 item 8) and moves to the toolkit when stable (§6 item 11).
Gate 1 of [the review's acceptance tests](research/astra-fileops-review-20261220.md#4-concrete-m3-acceptance-tests)
— fail every filesystem call in sequence — is task 1's centre.

| # | Task | Depends on |
|---|---|---|
| 1 | F3 core on the fake file system (branch `m3/01-ops-fake-core`, merged through #35-style review): the `Fs` trait (every disk call behind a trait), `FakeFs` with exhaustive fault injection (`fail_at`/`crash_at`/`crash`), the journalled executor (transitions, batching, flush-before-destructive, cancel, execution-time revalidation), the planner (identities, ancestry, conflicts, refusals, copy losses reported), undo running the journal backwards, and the invariant suite: fail the n-th call for every n per operation kind, undo after any prefix, crash durability, torn journals, refusals and decisions. Covers copy, move (same-volume rename and the verified cross-volume flow), rename (case-only through an intermediate) and new folder. | — |
| 2 | Crash recovery: the reconciliation table of §5.4 run against the fake (destination identity matches, complete-content survivors, uncertain real-name files), idempotent recovery, the resume invariant ("a resumed job ends where an uninterrupted one would"), unfinished-journal retention. | 1 |
| 3 | T: the real Windows adapter over `Fs`: `CopyFile2` with its callback, holds via `CreateFileW` sharing, checked `FlushFileBuffers`, identity by volume + file id, fingerprints by BCrypt SHA-256 (§5.6); the fake and the real adapter proven equivalent against the same suite. | 1 |
| 4 | The replace flow (unique short temporary name, private same-volume backup, rename in, bin afterwards, every transition journalled first) and the conflict sheet's Replace decision. Built headless on `claude/m3-replace` for Copy and Move, with resume and undo, in the sweeps on the fake and in the driver that CI runs on NTFS and FAT; the sheet comes with task 6. | 3 |
| 5 | T: the Recycle Bin through `IFileOperation` in the helper process (replacing `trash` on Windows), durable tickets, per-volume policy and quota checks. Built headless on `claude/m3-recycle` and run on Windows in CI; not wired: [M3 recycle](M3-RECYCLE.md). [S7 bin follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes) | 3 |
| 6 | The queue: job scheduling, per-device budgets, pause and resume, the status-bar pill, the Operations panel, toasts, and the conflict sheet wired to the planner's conflicts. | 2–5 |
| 7 | Permanent delete (bounded parallel, folders deepest first, never a child outside the approved plan) and the no-bin warning path of §3.8. | 5 |
| 8 | Clipboard files (`CF_HDROP`, preferred drop effect) and split with "to other pane". | 3 |
| 9 | Real-filesystem acceptance: the failure-at-every-step suite, process kills and bin-ticket recovery on NTFS, SMB, a USB stick and FAT32/exFAT, plus the §5.4 measurements. | 2–8 |

### Follow-up tasks from M0

| When | Task | Tested by |
|---|---|---|
| M2 | Measure the 100,000-entry thumbnail grid after F1b, with its 24 MB thumbnail cap. [S8 grid follow-up](spikes/s8-lean.md#proposed-plan-follow-ups) | Private commit at 3 s against §1's 50 MB budget |
| M3 | T: F3 durable bin tickets, policy and quota checks, per-item shell results and ticket-based restore. [S7 bin follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes) | Fresh-process journal recovery, same basenames, destination conflicts, writes through a surviving hard-link alias and disposable-volume policy, quota and interruption cases |
| M4 | Extract the Sprawl query, index and search modules with portable local-time handling. Build the compact mapped format and its aggregate memory budget. [S5 portability and memory follow-ups](spikes/s5-index.md#what-it-shows) | Local-date and platform path fixtures, startup plus replay against the ≤ 2 s first-reply target, deliberate memory refusal and ordered-map fallback without losing the committed cursor. Measure keystroke to first displayed rows for the §1 queries and pipe time separately. Report regex, path and sort costs alongside the Everything comparison. |
| M4 | Use a one-shot diagnostic to measure the minimum working privilege set. Use S5's cooperative 250 ms or four-batch replay limit across the requested volumes as the M4 starting point. Checkpoint at the first unread USN, report catch-up and cursor lag, and bound retries for quarantined references even at zero journal lag. [S5 privilege check](spikes/s5-index.md#service-design-and-pre-install-checks) · [S5 replay follow-up](spikes/s5-index.md#journal-failure-follow-up) | Verify that replay resumes from the committed cursor. Compare against a fresh walk after 24 hours and genuine reset or wrap, and verify a transient record failure clears without a new USN event. |
| M5 | T: F7 tree, lazy submenu and native popup primitives, with command IDs scoped to their helper and menu session. Integrate the supervised helper and merged menu as in §7. [S4 F7 follow-ups](spikes/s4-menu.md#open-questions-and-plan-proposals) | Immediate built-ins, stable active item when Windows entries arrive, closed-menu replies, 2 s build and submenu recovery, invalidated IDs, native popup keyboard, focus and dismissal, and classic-menu comparison for stalled selections. Repeat builds and submenu fills with real installed extensions. With Properties open, force a build or submenu timeout in the helper that owns the window. Verify that Properties stays open, the old menu commands are disabled, and Retry uses a fresh helper. |
| M5 | T: Add the Windows host switch for winit's drop target and `Cx::run_modal` outside the app callback. [S3 host additions](spikes/s3-ole.md#3-proposed-host-additions-a-short-list-for-a-toolkit-branch) | Default host drop behavior, mdfile's replacement target, live outbound repaint with and without worker ticks, and a logged four-second hold over a lit row for Risk 3 acceptance |
| M5 | T: Add modal-scoped invalidation. Start repaint recovery on modal exit, `ModalDropped` and failed repost after completion, and keep it pending until a visible redraw. [S3 modal recovery](spikes/s3-ole.md#modal-redraw-refinements-2026-12-14) | Native-pump regression with no app redraw, including a full Win32 queue when the closure returns without pumping |
| M5 | Read `System.Home.IsPinned` as Files does (§5.6) and test it on English and Turkish Windows before relying on verb text. Bind Quick access shell items, use canonical pin and unpin verbs under a timeout, and reread before updating the cache. [S7 pin follow-ups](spikes/s7-bin-pins.md#proposed-planmd-changes) | Locale-independent classification, observed shell state after both verbs and labelled local pins when sync is unavailable |
| Alongside M4 or M5 | T: W1b host refactor (L, 4–5 weeks). Use one loop with window keys, event and accessibility routing, timers and targeted messages. Preserve the existing single-window API. [S6 sizing](spikes/s6-windows.md#size-and-implementation-order) | Windows host checks and a plain Linux winit smoke test. Inject failures in window, background and surface creation. Confirm partial state is released, existing windows keep painting and the next open succeeds |
| M6 | Integrate W1b (M, about 3 weeks). Implement New window, Move tab to new window, close-window versus quit-app behavior, and per-window session and placement restore. Preserve handover across window closure, route launch intent, and integrate per-window OLE and shell registration under one taskbar identity. [S6 sizing](spikes/s6-windows.md#size-and-implementation-order) | Check the shared queue and undo after the initiating window closes, the active-job prompt on last-window close or quit for that process, handover after close, foreground grants and the launch-route matrix below. |
| M6 | Verify the shared Win+E and pinned taskbar Explorer button route from §3.11. [S1 launch evidence](spikes/s1-handler-keys.md) | On clean VMs, exercise each input independently and record launch fields and the actual result. With mdfile open, check New tab as default and New window as the alternative for each input. Keep explicit New window, `--open` and `--select` separate, along with the Run box, browser downloads, VS Code, shortcuts and the separate `explore` verb. Repeat on other supported Windows builds. |
| M6 | Implement the handler switch and lossless registry journal from §7. [S1 rollback notes](spikes/s1-handler-keys.md#cleanup-and-open-checks) | Verify exact type and data round trips, including date-shaped strings, ordinal string comparison and explicit UTF-8 reads. Interrupt install and rollback and introduce a competing writer. Verify rollback is limited to attempted mutations and that the journal stays until registry read-back verifies the result. Test uninstall with mdfile closed and moved-exe recovery. |
| M6 | Verify native namespace handoff from §7 with a bounded process-lifetime guard. [S1 Explorer handoff](spikes/s1-handler-keys.md#explorer-handoff) | With the keys installed, test Control Panel and Recycle Bin starting with zero native Explorer windows and with one or several native windows. Observe the target and confirm the replaced verb is not re-entered. |
| M6 | Verify both shell-window folder identities in the production app. [S2 PIDL and open checks](spikes/s2-show-in-folder.md#pidl-diagnostics-and-open-checks) | Test cold activation and warm delivery, active-tab and folder changes, multi-selection and other folder types. Repeat direct API, Edge, Firefox, VS Code and native `explorer /select,` cases across supported Windows builds. Repeat cross-process delivery with the non-agile registration object. Record the registering and callback thread IDs to verify STA delivery. Return a nonzero test exit status on registration or revocation failure. Independently verify revocation with S1 keys still installed after close, forced exit and interrupted or failed revocation. Publish app versions and build coverage by route. |

---

## 10. Questions for the owner

### Answered (2026-12-10, recorded in `docs/BRIEF.md`)

| # | Question | Answer | Where it landed |
|---|---|---|---|
| 1 | Look and icons | Look A with drawn icons. Look B and system icons as theme options only if cheap | Sections 4 and 4a |
| 2 | Context menu | The merged menu drawn by mdfile; the native popup only as fallback | Sections 7, 8 (risk 4), S4, M5 |
| 3 | Search service | Installation is opt-in. Demand start and idle exit are the defaults. On 2026-12-14 the owner retained the Advanced 'Keep the search service running' switch, off by default. | Section 5.5, S5, M4 |
| 4 | Win+E and the pinned taskbar Explorer button with a window open | New tab (default) or new window. On 2026-12-14 the owner confirmed both inputs use the same setting. | Sections 3.11 and 7, M6 |
| 5 | Search box default | This folder | Section 3.9 |
| 6 | Compact list | Dropped. Details, Grid and Tree are the three views; Tree is its own mode | Sections 2.1, 3.5, 3.6; mockup 06 |
| 7 | Delete on a share with no bin | Allowed after a "can't be undone" warning | Section 3.8 |
| 8 | Split key | `Ctrl+Shift+S` | Section 3.5 |
| 9 | Look B after 1.0, system icons as a switch in M5 | Yes | Section 4a |
| 10 | Search service defaults | Keep the index file on disk; idle exit after 10 minutes | Section 5.5 |
| 11 | Tree view details | Owner unsure: the plan keeps the recommendation (sort inside each folder, open folders remembered per folder, Size and Date stay), to be revisited once Tree can be used in a build | Sections 3.5, 3.6 |
| 12 | "New window" before M6 | Accepted: a second process with its own queue and undo history until M6 | Section 3.11, M6 |
| 13 | Who may use the index | Only the accounts enrolled at install; per-user filtering before it is offered on a shared PC | Section 5.5 |
| 14 | First window and Ctrl+T | Home for both | Section 3 |
| 15 | Admin-only operations in v1 | None: a clear error with "Open in Explorer" | Section 3.8 |
| 16 | Windows versions | Windows 11 22H2 and later are the support target. S1 and S2 exercised build 26100.1742. M6 checks other supported builds. Windows 10 may work and remains untested. | Section 1 |
| 17 | Keep running after the last window | No; an Advanced setting | Section 3.11 |
| 18 | Where the spikes run | S1 and S2 in a VM; S5 on the real PC; each removed afterwards | Section 9 |

### Open

None as of 2026-12-10. New questions from the spikes go here.
