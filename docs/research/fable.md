# mdfile research report (Fable)

Written 2026-12-10 against `docs/BRIEF.md`. Paths are relative to `ref/` unless they start with a
drive letter. Toolkit = `markdown-shared-rs` at HEAD `745a073` (2026-12-10); `UI/` means
`markdown-shared-rs/crates/mdshared-ui/src/`, `APP/` means
`markdown-shared-rs/crates/mdshared-app/src/`, `RM` means `markdown-shared-rs/docs/ROADMAP.md`.

**How to read the marks.** *Checked* = I read the code or doc, or ran it, today. *Reported* = a
read-only helper agent read it for me and gave the line; I spot-checked a sample (host.rs:172,
dirlist.rs:95 and 266, select.rs:321, moves.rs:931, compact.rs:1-22, search.md:54), all correct.
*Assumed* = from my own knowledge of Windows or of the other products, not verified today; every
assumption that the design leans on is listed again as a spike in section 9.

## 0. The ten things I would decide now

1. **Search index: a small elevated Windows service (`mdindex`) that owns the MFT read and the
   USN journal, keeps the index in memory-mapped files, and answers queries over a named pipe.**
   Shared by mdfile and Sprawl, in its own repository. Installed on demand the first time the
   user searches a whole drive (one UAC prompt), never at first run. Without it, search still
   works by walking, only slower. Section 6.
2. **Host the shell context menu, per-file shell icons, the Properties and Open-with dialogs in a
   helper process** (`mdfile.exe --shell-host`, started on the first right-click, exits when
   idle). Third-party shell extensions then cannot crash, hang or bloat the file manager. Read
   the menu the shell builds and draw it with the toolkit's menu; keep the raw native popup as
   the fallback. Section 5.6.
3. **One drag system for files: OLE always**, including between mdfile's own panes and tabs. The
   toolkit's `dnd` stays for tab and pin reordering only. Section 3.6.
4. **Icons: a hybrid.** Drawn icons for folders, drives and about a dozen type families (present
   at the first frame, no COM), system shell icons arriving just after for everything a program
   has registered. Mock up the two pure choices as the brief asks, but I expect the hybrid to win.
5. **Look: direction (a), the mdview family, with coloured file icons.** It costs nothing to
   draw, ports to Linux, and does not invite a pixel comparison with Explorer. Section 4.
6. **Actions stay visible in the top bar** (New, Cut, Copy, Paste, Rename, Delete, View, Split),
   two rows of chrome in total against Explorer's three. Power sits in the palette, the context
   menu and the split, not in more bars.
7. **Split belongs to a tab**, opens with `Ctrl+\` or a button, and adds only two things to the
   screen: a second pane and two "to other pane" buttons. No F-key bar, no command line.
8. **File operations: the toolkit's F3 engine with a write-ahead journal**, `CopyFile2` under a
   file-system trait, a temp name until a file is whole, replaced files moved to the bin so that
   "replace" is undoable too. One queue per physical device. Section 5.5.
9. **The UI thread never touches a file system or the shell.** Every path question goes to a
   worker with a deadline; a host that timed out is marked unreachable for 30 s. This is the
   whole of "network shares never hang". Section 3.9.
10. **Run six spikes before the plan is fixed** (section 9, M0). The default-handler registration,
    "show in folder", OLE inside the winit loop and several windows in the host are all things
    the plan cannot work around later if they fail.

Costs in the brief the owner may not see are collected in section 8.

---

## 1. Prior art

### 1.1 Why commanders feel intimidating

It is not the power. It is that the power is on the screen all the time, and that the basics
behave differently from every other Windows program.

| Cause | Example | What mdfile does instead |
|---|---|---|
| Two panes always | Half the window shows a folder you did not ask for; "which side is active?" is a question on every keystroke | One pane. Split is a state of a tab that you enter and leave |
| A different selection model | Total Commander selects with right click or Insert; Space "marks"; the cursor and the selection are two things | Exactly Explorer's rules. The toolkit already has them: `select::Selection` (UI/select.rs:34, reported) |
| Vocabulary | Source and target, mark, "pack", "FS plugin" | Copy, move, select, zip |
| Controls for everything, always | An F-key bar, a drive-button bar, a command line, two tab bars, two path bars, 40 toolbar icons at 16 px | About 14 controls at rest. The rest appears with its occasion (section 2) |
| Settings as the user interface | Opus and TC have several hundred options; a change of look is a project | One Settings page per topic; no option needed to make it look right |
| Dense, dated drawing | 16–18 px rows, bitmap fonts, grid lines, bevels | 28 px rows, Segoe UI Variable 13 px, no grid lines |
| Keyboard-first | F5 copies and F6 moves (in Explorer F5 refreshes); nothing tells you | Explorer's keys untouched; the palette shows every command with its key; commander keys are an opt-in keymap |
| No safety net | A move over existing files cannot be taken back | Undo for everything, shown as a toast after every operation |

The commanders' real gifts are few and can all be kept: a second pane for transfers, a queue,
conflict handling that respects the user, tabs, instant filtering, a keyboard path for every
action, and doing nothing slowly.

### 1.2 What to take and what to avoid

| Product | Take | Avoid |
|---|---|---|
| **Explorer (Windows 11)** | The layout people know (sidebar, details list, address bar that is breadcrumbs until clicked); every key; Quick access; the shell menu; drag and drop that works with everything; the Home page | Three rows of chrome; a context menu that hides half its entries behind "Show more options"; a blocked window on a dead share; modal copy dialogs; conflict dialogs that ask per file; undo you cannot see; slow search |
| **Total / Double Commander** | Queue for operations; transfer between two panes; quick filter; tabs per pane; "sync browsing"; directory hotlist (= pins); batch rename (later) | Everything in 1.1 |
| **Directory Opus** | Explorer replacement done well (it handles Win+E, folder opens and "show in folder"); the dual pane as an option; folder formats remembered per path; an "undo" list; inline rename with Tab to the next file | The price of its flexibility: toolbars as a programming language, 1,000 options |
| **OneCommander** | Proof that a modern look and power can coexist; Miller columns as an idea for later; a readable relative date ("3 days ago") with colour by age | Its own vocabulary and layout novelty; slow start (WPF/.NET); too many simultaneous panels |
| **Files (files-community)** | The reference for a Fluent look outside Explorer; tags; its launcher approach to becoming the default (it catches "show in folder" callers too, see 5.7) | Start time and memory (WinUI/.NET); it shows what the lean targets are for. Its default-handler switch is still labelled experimental after years: a warning about that area |
| **XYplorer** | One exe, portable, fast; the "catalog"; type-ahead plus live filter; scriptable address bar; colour filters | A dense look and menu sprawl |
| **macOS Finder** | List view with disclosure triangles (= tree-in-the-list); Quick Look with Space (later preview); spring-loaded folders while dragging; "Put back" for the bin; the path bar | Cut is missing; the file-count/size information is hidden by default |
| **Nautilus** | Radical calm: one bar, search by just typing, a floating bar for operations in progress, undo for file operations with a toast | It removed too much: no compact view for years, type-ahead replaced by search and its users never forgave it. Keep type-to-jump |
| **Dolphin** | **The model for mdfile's split**: one pane, F3 splits the current tab, and it closes again; also a built-in terminal panel that follows the folder (later), places with free-space bars, per-folder view memory | Too many dock panels |
| **Everything (voidtools)** | The bar for search: results on each keystroke, a plain query language, a service so the program need not be elevated; index kept current from the USN journal | Its service hands file-name data to any local user (acceptable for a personal tool, we can do slightly better); its results list is a separate program from the file manager |
| **TeraCopy / FastCopy** | Verify by hash; one queue per physical device; a list of failed files at the end with "retry these" | A separate window per job |

Two smaller lessons. Windows 11's own tabs made Explorer slower to open, and people noticed; a
file manager is judged by how fast a folder appears, more than any other program. And every
product above that tried to be the default folder handler found that "open a folder" is the
easy part and "select this file in it" is the hard part.

---

## 2. Features

### 2.1 Version 1

"Stays out of the way" names what the user sees before they want the feature.

| # | Feature | From the brief | How it stays out of the way |
|---|---|---|---|
| 1 | Browse folders: details list, sort, column widths, live updates | Views | It is the window |
| 2 | Back, forward, up, refresh; history menus on a long press or right click of Back | Explorer keys | Four buttons, as Explorer |
| 3 | Address bar: breadcrumbs with a chevron menu per segment; click or `Ctrl+L` turns it into a text field; paste a path, `%env%`, `shell:`, UNC, `file://`; completion of folder names | Keep from Explorer | Looks like breadcrumbs until clicked |
| 4 | Tabs: new, close, reorder, duplicate, reopen closed, restored at start (lazily) | Must-have | A single tab is drawn as a title, with the + button beside it |
| 5 | Split on demand, per tab | Layout | One button and one key; nothing else on screen changes until it is used |
| 6 | Views: details, icon/thumbnail grid (4 sizes), compact list, tree-in-the-list; remembered per folder | Views | One "View" button with a menu; `Ctrl+Shift+1..4`; `Ctrl+wheel` |
| 7 | Sidebar: Pinned, Drives, Network, Recent folders; folder tree; each section collapsible, the whole sidebar too | Sidebar | The tree section starts collapsed |
| 8 | Selection as in Explorer, rubber band, optional check boxes; type-to-jump | Input | Check boxes only when switched on |
| 9 | Search box: this folder as you type; subfolders and whole drives through the index; Sprawl's query language; filter chips | Must-have | A plain box. Chips appear when the box has focus; the language is never required |
| 10 | Command palette (`Ctrl+Shift+P`) and go-to-anything (`Ctrl+P`) | Input | Invisible until called; the "⋯" menu has an entry for it |
| 11 | File operations: copy, move, rename, new folder, new file, delete to the bin, delete for good; clipboard shared with Explorer | File ops | Same verbs and keys as Explorer |
| 12 | Undo and redo for all of them | File ops | A toast after each operation ("Moved 12 items to Backup · Undo"); `Ctrl+Z` |
| 13 | Queue: pause, reorder, cancel; one job at a time per device | File ops | A pill in the status bar only while something runs; the panel opens on a click |
| 14 | Conflicts: both files side by side, one answer for all, rules ("replace if newer") | File ops | Asked once, before the copy starts; never when there is no conflict |
| 15 | Verify by hash | File ops | A check box in the queue panel and a setting; off by default |
| 16 | Native shell context menu with third-party entries | Right-click | Our frequent verbs first, the shell's entries below, in one menu |
| 17 | OLE drag and drop with other programs and between panes, tabs, sidebar and breadcrumbs | Keep from Explorer | It is how dragging works |
| 18 | Quick access pins in step with Explorer's | Keep from Explorer | The Pinned section simply shows them |
| 19 | Drives and network shares; arrival and removal; offline shares never block | Locations | An offline location is a page with Retry, not a frozen window |
| 20 | Home page: pinned folders, drives with free-space bars, recent folders | First run | It is the start page; can be replaced by a start folder |
| 21 | Default folder handler: Win+E, folder opens, "show in folder"; one-click restore | Role | A switch in Settings and one infobar offer after a week of use; never at first run |
| 22 | Open, Open with, Properties, Copy path, Open terminal here, Open in Explorer | Explorer parity | Context menu and palette only |
| 23 | Hidden files toggle, file extensions always shown | Explorer parity | View menu |
| 24 | Settings, key editor (`commands::Keymap`), light/dark/system theme | Family | "⋯" menu |
| 25 | Status bar: item count, selection size, free space, view switch, queue pill | — (my addition) | 26 px; can be hidden |
| 26 | Accessibility through UI Automation | Family (`a11y`) | — |
| 27 | Hand a Markdown file to mdview | Preview row | Enter on a `.md` opens the default program; "Open in mdview" appears in the menu when mdview is installed |

Not in version 1, by my choice within the brief: operations that need administrator rights
(copying into `Program Files`) get a clear error with "Open in Explorer" rather than our own
elevation; the Recycle Bin, Control Panel and other virtual folders open in Explorer; column
hiding and reordering waits for toolkit row L4.

### 2.2 Later, in rough order

1. **Preview pane** (`Alt+P`), toggleable; Markdown through the toolkit's page renderer, images
   through `thumbs`, text through `mdshared-highlight`. Space for a quick look.
2. **Folder sizes** as a column. With the index service this is nearly free (it knows every
   file's size and parent), which is something no other file manager offers this cheaply.
3. **Batch rename**: select several, F2, a sheet with a live before/after table.
4. **Elevated operations** through a one-shot elevated copy of the op engine.
5. **Archives as folders** (zip first), read-only at first. Design hook: `Location` is an enum,
   and the file-system trait of the op engine is the seam.
6. **Recycle Bin as a location** with "Put back".
7. **Built-in terminal** panel under the list that follows the folder (`mdshared-term`,
   `mdshared-pty`, `termview`).
8. **Compare and sync** of the two panes of a split.
9. **Tags or colour labels**, saved searches in the sidebar, Miller columns.
10. **Linux** (the toolkit's `feat/linux`), where the shell layer is replaced by XDG pieces.

Each arrives as one command in the palette and one entry in a menu, never as a new bar.

---

## 3. Usability

### 3.1 The first run

The window opens at 1180×760 on the **Home** page: a grid of pinned folders (Explorer's own
Quick access pins, already there), the drives with free-space bars, and recent folders (empty
on day one, so the section is not drawn). Sidebar on the left with Pinned and Drives open and
"Folders" collapsed. No tour, no wizard, no question, no UAC prompt, no "make me the default".
The single thing that differs from Explorer at first sight is that it is quieter.

Three offers appear later, each once, as an infobar (`infobar`, UI/infobar.rs:227) that can be
dismissed for good:

- at the first search with scope "Everywhere": "Instant search across whole drives needs a small
  background service. **Turn on** (Windows will ask for permission) · Not now";
- after seven days of use on which mdfile was opened: "Open folders with mdfile from now on?
  **Make default** · Not now" (also in Settings from day one);
- the first time two windows or tabs are used to move something: nothing. The split is found by
  its button; I would not nag about it.

### 3.2 Navigation

**Address bar.** At rest it shows breadcrumbs: `This PC › D: › Projects › mdfile`. Each segment
is a button (click goes there, drop target for files); the `›` after it opens a menu of its
sibling folders. Too long: the middle collapses into `…`, which is a menu of the hidden
segments. A click on the empty part, `Ctrl+L`, `Alt+D` or `F4` turns it into a text field with
the whole path selected. In the field:

- a pasted path with quotes, forward slashes, a trailing file name or `file:///` is cleaned up; a
  path to a file opens its folder and selects the file;
- `%USERPROFILE%\Downloads` expands; `shell:Downloads` and `shell:::{CLSID}` resolve through the
  known-folder table, and a virtual target (Control Panel) opens in Explorer with a toast that
  says so;
- completion lists the folders that match what is typed (read on a worker; on a slow share the
  list simply stays empty, typing is never blocked); Tab accepts, as in a shell;
- a text that is not a path is offered as a search ("Search for 'invoice 2026'");
- `>` at the start turns the field into the command palette, so there is one place to type.

Escape or a click away restores the breadcrumbs. The breadcrumb widget is toolkit row L6 (open,
RM:101).

**Back / Forward / Up.** Per tab (per pane when split). Going up selects the folder you came
from; going back restores the scroll position and selection. Mouse buttons 4 and 5, `Alt+←/→/↑`
and Backspace work. Long press or right click on Back lists the history.

**Tabs.** In the title row. `Ctrl+T` duplicates the current folder into a new tab (Explorer
opens Home; duplicating is what a file manager user wants for the next step, and Home is one
click away). Middle click on a folder or `Ctrl+Enter` opens it in a background tab. Middle
click on a tab closes it. `Ctrl+Shift+T` reopens. Tabs can be dragged to reorder
(`pins::move_tab`, UI/pins.rs:34), and files can be dropped on a tab (hovering 500 ms switches
to it). Too many tabs: they shrink to 36 px and then a `⌄` overflow menu appears, which is new
work (the toolkit has no overflow, UI/chrome.rs:118-173, reported). Restored at start, loaded
only when shown, the way mdview's `Tab::unloaded` does it (markdown-viewer-rs
`bins/mdv-app/src/workspace.rs:397`, reported).

**Split.** `Ctrl+\` or the Split button divides the current tab into two panes at 50%, the new
one showing the same folder. The active pane has a 2 px accent line on top of its path strip;
Tab or F6 moves between panes; a click in a pane activates it. While split, each pane has a
28 px strip with its own breadcrumbs and a close button, and the top address bar follows the
active pane. Two buttons join the action group: **Copy to other pane** and **Move to other
pane**. The same key or the pane's close button ends the split; the other pane's folder is
remembered for the next time. Dragging the divider resizes (`splitter`, UI/splitter.rs:55);
double click resets to 50%.

**Sidebar.** Sections with a 28 px head and a chevron: Pinned, Drives, Network (only when there
are mapped drives or remembered shares), Recent (last eight folders), Folders (the tree, synced
to the current folder when open). Click navigates, middle click opens a tab, everything is a
drop target, pins reorder by drag. A drive row shows the letter, label and a 3 px free-space
bar that turns `danger` red under 10%. `Ctrl+B` hides the sidebar; the window then looks like a
plain list, which some people will prefer.

### 3.3 Selection and type-to-jump

Explorer's rules exactly, from `select::Selection`: click, Ctrl+click, Shift+click, Ctrl+Shift,
arrows with Shift, `Ctrl+A`, rubber band from empty space (`Rows::band` UI/rows.rs:171,
`Grid::band` UI/grid.rs:277). In details view the row is selectable across its whole width but a
drag starts a rubber band unless it begins on the icon or name, as in Explorer. `Ctrl+Space`
toggles the focused row. Invert selection has no key; it lives in the palette.

Typing letters jumps to the first name that starts with them (`select::TypeAhead`,
UI/select.rs:321: one-second pause, a repeated letter cycles). I would not replace this with
filter-as-you-type: Explorer users rely on it, and Nautilus's history shows the cost. Filtering
is one key away (`Ctrl+F`, or `/`).

### 3.4 Command palette

`Ctrl+Shift+P` (also F1, and `>` in the address bar): commands. `Ctrl+P`: go to anything, which
is the index queried as you type, folders ranked above files, recent places first; Enter opens a
folder or reveals a file, `Ctrl+Enter` in a new tab. One widget (`palette::Palette`,
UI/palette.rs:189), prefixes as in mdview.

Each row shows the command name, its key, and a muted reason when it cannot run ("nothing
selected"). The palette is also the manual: every command in the product is in it. The list for
version 1, grouped as the palette shows it:

| Group | Commands |
|---|---|
| Go | Back, Forward, Up, Home, Go to folder…, Go to pinned ›, Go to drive ›, Recent folders ›, Reveal current folder in tree, Open in Explorer, Open terminal here |
| Tabs and panes | New tab, Duplicate tab, Close tab, Close other tabs, Reopen closed tab, Next/Previous tab, New window, Split/unsplit, Switch pane, Swap panes, Same folder in other pane |
| View | Details, Icons (small/medium/large/huge), Compact list, Expand/collapse folder inline, Expand all/Collapse all, Sort by ›, Group by ›, Show hidden items, Show check boxes, Toggle sidebar, Toggle folder tree, Toggle status bar, Density (compact/normal/roomy) |
| Select | All, None, Invert, By pattern… (`*.jpg`), Same extension, Same day |
| File | Open, Open with…, Open in new tab, New folder, New file ›, Rename, Cut, Copy, Paste, Paste shortcut, Copy to other pane, Move to other pane, Copy to…, Move to…, Delete, Delete permanently, Properties, Copy path, Copy name, Pin/unpin |
| Queue | Undo, Redo, Show operations, Pause all, Resume all, Verify copies on/off |
| Search | Search here, Search subfolders, Search everywhere, Saved searches (later) |
| App | Settings, Keyboard shortcuts, Theme, Make default file manager, Restore Explorer as default, About |

### 3.5 Keys

All of Explorer's, unchanged (I list them so the plan can test them): `Alt+←/→/↑`, Backspace,
`Alt+D` / `Ctrl+L` / `F4`, `Ctrl+E` / `Ctrl+F` / `F3`, `Ctrl+N`, `Ctrl+T`, `Ctrl+W`,
`Ctrl+Tab`, `Ctrl+Shift+N`, `F2` (Tab renames the next file), Delete, `Shift+Delete`,
`Ctrl+C/X/V/Z/Y/A`, `Ctrl+Shift+C` (copy path), `Alt+Enter`, `F5`, `F6` and Tab (next region),
`F11`, `Shift+F10` and the Menu key, Enter, `Ctrl+Shift+1..` (views), `Ctrl+wheel`, `Ctrl+Shift+E`
(reveal in tree), Num `+ - *` in the tree, Home/End/PgUp/PgDn, `Alt+P` (reserved for the
preview).

Added:

| Key | Does |
|---|---|
| `Ctrl+P` | Go to anything |
| `Ctrl+Shift+P`, `F1` | Command palette |
| `Ctrl+\` | Split / unsplit |
| `Ctrl+Shift+T` | Reopen closed tab |
| `Ctrl+Enter` | Open in a new tab |
| `Ctrl+B` | Sidebar |
| `Ctrl+H` | Hidden items |
| `Ctrl+J` | Operations panel |
| `/` | Filter this folder (when the list has focus) |
| `→` / `←` on a folder in details view | Expand / collapse inline |
| `Ctrl+1..9` | Go to pin 1..9 |
| `Ctrl+Shift+→` / `Ctrl+Shift+←` (split only) | Copy / move to the other pane (shown on the buttons' tooltips) |

An optional "Commander keys" keymap (F5 copy, F6 move, F7 new folder, F8 delete, Insert to
select) is a preset in the key editor, off by default. `keys::parse` lacks Insert today (CS3,
RM:370, reported), a small toolkit fix.

### 3.6 Mouse, and drag and drop

Double click opens (single-click mode is not offered). Middle click opens a folder in a tab.
Right click selects the item under it unless it is already selected, then opens the menu. Right
click on empty space gives the folder's menu (Paste, New, View, Sort, Properties).

**Dragging files is always an OLE drag**, with a data object carrying `CF_HDROP`,
`Shell IDList Array` and `Preferred DropEffect`, plus a private format that lets mdfile
recognise its own drags and use its op engine directly. Reasons: the user sees one behaviour
wherever the pointer goes; a drag that starts between panes and ends on the desktop needs no
hand-over; the rules below are written once.

| Situation | Result |
|---|---|
| Drop on the same volume | Move (cursor says "Move to X") |
| Drop on another volume | Copy ("Copy to X") |
| Ctrl / Shift / Alt (or Ctrl+Shift) held | Copy / move / shortcut |
| Right-button drag | A menu at the drop: Copy here, Move here, Create shortcut, Cancel |
| Hover over a folder row, tab, breadcrumb, sidebar item | It lights up; after 700 ms a folder springs open (a tab switches), and leaving springs it back |
| Near the top or bottom edge | The list scrolls (`dnd::AutoScroll`, UI/dnd.rs:418) |
| Drop on a program or zip | Passed to the shell's own drop handler through the helper (later; v1 treats only folders as targets) |
| Drop on the item's own folder | Nothing, and the cursor says so |
| Escape | Cancels |

The drag image is a card with the first icon and a count badge. Every drop that changes files
goes through the queue and is undoable; this is the gift over Explorer, where a slipped drag is
a small disaster. Dropping from other programs works the same way; a drop of non-file data
(text, an image, a virtual file from Outlook or a browser) is version 1.x.

What this needs from the toolkit is in 5.6; it is the riskiest piece of UI plumbing in the plan.

### 3.7 Queue, conflicts and undo

**While something runs** a pill appears at the right of the status bar: a small ring, "Copying
38 of 120 · 2 min left". Short operations (under 400 ms) show nothing at all. A click or
`Ctrl+J` opens the **Operations panel**, a 360 px wide card anchored to the pill, listing jobs:

```
Copying to D:\Backup\Photos               [⏸] [✕]
▓▓▓▓▓▓▓▓░░░░░░  38 of 120 · 1.2 of 4.0 GB · 45 MB/s · 2 min
IMG_2231.CR3
─────────────────────────────────────────────
Waiting · Move 3 items to E:\Archive      [⋮⋮] [✕]      (drag to reorder)
─────────────────────────────────────────────
Done · Moved 12 items to Backup           Undo
Done · Renamed report.docx → report-final.docx   Undo
```

Jobs that touch the same physical device wait for each other; jobs on different devices run
together. This is what a queue is for (two copies to one hard disk fight each other) and it
needs no explanation in the UI beyond "Waiting". "Start now" overrides. Pause is per job and
"pause all". Closing the window while jobs run asks once: "Finish in the background" (the
window hides, the process stays, a notification comes at the end through `notify`), "Cancel
them", "Stay".

**When a job ends** a toast says what happened with an **Undo** button for eight seconds. With
errors the toast stays: "118 copied, 2 failed · Show", and the panel lists each failed file
with its reason and "Retry failed".

**Conflicts** are found in a preflight pass before any byte moves, and asked once in a sheet
over the window (not a separate dialog window):

- header: "14 of 120 items already exist in D:\Backup\Photos";
- one row of whole-job answers: **Replace all · Skip all · Keep both (rename) · Replace only
  older · Let me decide**; "Replace only older" is preselected when every incoming file is
  newer or identical, otherwise nothing is;
- "Let me decide" opens the table: one row per conflict, the incoming file on the left and the
  existing one on the right, each with thumbnail or icon, size, date; the newer date and the
  larger size are in the accent colour, identical files (same size and date, and same hash when
  verify is on) are marked "same" and pre-set to Skip; a check box on each side chooses, both
  ticked keeps both;
- folders merge without a question (as Explorer does) unless a file and a folder share a name.

The files without a conflict start copying while the sheet is open, so answering late costs no
time. A conflict that arises during the copy (someone created the file meanwhile) is collected
and asked at the end, again once.

**Undo** is one stack per user session, across windows. `Ctrl+Z` undoes the newest operation
and the toast names it ("Undid: move of 12 items to Backup"), so undoing something done in
another window is never silent. What undo means per operation:

| Operation | Undo | When it cannot be complete |
|---|---|---|
| Rename | Rename back | The name is taken again: ask |
| Move | Move back | A source folder was deleted meanwhile: recreate it |
| Copy | Delete the copies, only those still unchanged since we wrote them | Changed copies are kept and listed |
| Replace during copy or move | The replaced file went to the bin first; restore it | The volume has no bin: the confirm said so beforehand |
| Delete to the bin | Restore from the bin | The bin was emptied: say so |
| New folder / file | Delete it if still empty/unchanged | — |
| Delete permanently | Not undoable; the confirmation says "This cannot be undone" in those words | — |

The undo log survives a restart (it is the journal of 5.5). After a crash or power cut in the
middle of a job, the next start shows an infobar: "A copy to D:\Backup was interrupted. Resume ·
Undo what was done · Dismiss".

### 3.8 Search

One box, right of the address bar. `Ctrl+F` focuses it.

- **Typing filters the current folder at once** (scope "Here"): no index, no delay,
  `dirlist::Listing::set_filter` extended to the query language. The list keeps its view mode.
- A row of chips appears under the box while it has focus: **Here · Subfolders · Everywhere**,
  then **Kind ▾, Size ▾, Modified ▾**. Enter or a click on a scope chip widens the search.
  Sprawl has the chips-derived-from-text logic already (sprawl `crates/sprawl/src/search_query.rs`,
  reported): a chip is only another way to type `size:>1gb`.
- **Subfolders** and **Everywhere** show a results list: Name, Folder (path, muted, middle
  elided), Modified, Size; sortable; the count in the status bar ("12,408 results"). Results
  arrive within the keystroke with the service; without it, Subfolders streams results from a
  live walk with a spinner, and Everywhere shows the offer from 3.1.
- Results are real rows: open, drag, rename, delete, context menu all work. "Open file
  location" (`Ctrl+Enter`) opens the folder in a new tab with the file selected. Escape returns
  to the folder exactly as it was.
- The tab title becomes the query with a search glyph; a search is a location in history, so
  Back works.

**Query language: Sprawl's, unchanged** (sprawl `crates/sprawl-core/src/query.rs:5-80`,
reported), because it is written, tested and close to Everything's: words are AND, `"quoted
phrase"`, `*` and `?`, `a|b`, `!not`, `<groups>`, a word with `\` matches the path, `ext:`,
`size:` and bare `>1gb`, `dm:lastmonth` / `dm:2026-11` / ranges, `folder:` / `file:`, `regex:`,
`case:`, `parent:`, `depth:`, `attrib:`, `len:`, the type macros `pic:` `video:` `audio:`
`doc:` `exe:` `zip:`, `dupe:` and `sizedupe:`. `dc:` and `da:` are read per match, not from the
index. I would add nothing in version 1. A small "?" at the end of the box opens the help table
Sprawl already has (`HELP`, query.rs:47-80).

### 3.9 Errors, and slow or offline shares

The rule: **the UI thread never calls the file system or the shell.** Not `exists`, not
`metadata`, not a drive's label, not an icon for a UNC path. Everything is a request to a worker
and a message back (`host::Proxy::send`, UI/host.rs:851).

A location being loaded goes through fixed stages, the same for a local folder and a share:

| After | The pane shows |
|---|---|
| 0–150 ms | The previous content, dimmed slightly (most local folders arrive in this window, so there is no flash) |
| 150 ms | An empty list with a thin indeterminate progress line under the bar |
| 2 s | "Connecting to \\\\nas\\media… · Cancel" in the middle of the pane |
| failure or 15 s | An error page: a plain sentence, the system's message in small type, **Retry**, **Go back**, and for a share "Open Network settings" |

The window, the other tabs, the sidebar and the queue stay live throughout. Details that make
this true:

- a read that is stuck in the system cannot always be interrupted; its thread is abandoned (and
  cancelled with `CancelSynchronousIo`, as Sprawl's pipe watchdog does, sprawl
  `crates/sprawl-advisor/src/pipe.rs:12`), never joined;
- a host that timed out is marked unreachable for 30 s; other tabs, sidebar rows and completions
  for that host fail at once instead of each waiting their own 15 s;
- restored tabs on a share load only when shown; the sidebar never asks a network drive for its
  free space until it is expanded or clicked, and shows the last known value;
- `dirwatch` on a share that goes away reports `Lost` (APP/dirwatch.rs:168) and the pane shows a
  bar "Connection lost · Retry", keeping the last listing visible but dimmed;
- an operation in the queue that loses its share pauses with "Waiting for \\\\nas… · Retry ·
  Cancel" and can resume, because the journal knows what was done.

Ordinary errors are sentences with a way out, in the place where the thing happened: a rename to
a taken name shakes nothing and shows "A file named X already exists" under the field
(`rename::check_name`, UI/rename/name.rs:81, catches illegal names as you type); access denied
on a folder is an error page with "Open in Explorer"; a file in use is a failed row in the
panel with "Retry".

---

## 4. Look

Both directions share the regions below, so the mockups compare skin and density, not two
different programs. Sizes are logical px.

### 4.1 Regions common to both

```
┌───────────────────────────────────────────────────────────────────────┐
│ Title row: logo · tabs · +                              ─  □  ✕      │
├───────────────────────────────────────────────────────────────────────┤
│ Bar: ← → ↑ ⟳ │ breadcrumbs / address ………… │ search │ actions │ ⋯     │
├──────────────┬────────────────────────────────────────────────────────┤
│ Sidebar      │ [pane strip, only when split]                          │
│  Pinned      │ Column header                                          │
│  Drives      │ Rows …                                                 │
│  Network     │                                                        │
│  Recent      │                                                        │
│  Folders ▸   │                                                        │
├──────────────┴────────────────────────────────────────────────────────┤
│ Status: 1,204 items · 3 selected (4.2 MB)        38 GB free · ▤ ▦ · ◔ │
└───────────────────────────────────────────────────────────────────────┘
```

Window 1180×760 by default, minimum 640×420. Below 900 wide the action buttons fold into "⋯"
one by one (New last); below 760 the search box becomes an icon; below 700 the sidebar
collapses to hidden.

### 4.2 Direction (a): the mdview family

This is what the toolkit draws today; every number is a constant in the toolkit or mdview
(reported, with a sample checked).

| Region | Specification |
|---|---|
| Title row | 40 high (`TITLE_H`, UI/chrome.rs:11-31), colour `title`. Logo tile 22×22 at (14, 9), a folder mark on `#2b5fab`-like blue of mdfile's own. Tabs from x=50: width 90–220, shrinking to 36. Active tab fills y 6→40 in the `bar` colour with 8 px top corners and outward 8 px curves into the bar; hovered tab a 28 px pill, radius 6; quiet tabs separated by a 1×16 hairline. In a tab: 13 px folder icon at x+19 (accent when active), label at x+34 in 12.5 px (Semibold when active), close button 20×20 at the right. A split tab shows `Photos ∣ Backup`. New-tab button 34 wide. Caption buttons 46×40. At least 56 px of the row stays free for dragging the window |
| Bar | 44 high (`BAR_H`), colour `bar`, a 1 px `line` under it. Buttons 32 high, radius 6, icon-only 36 wide, 2 px apart, 8 px margin; a separator slot is 13 wide with a 20 px line. Left: Back, Forward, Up, Refresh. Then the address field, flexible, min 200: 32 high, radius 6, `field` fill, 1 px `line` border, 10 px inner padding; breadcrumb segments 13 px text with 6 px padding each side and a 12 px `›` chevron between; hover pill radius 4. Then the search field: 240 wide (min 160), same shape, a 14 px search glyph at left, placeholder "Search" . Then actions: New (labelled, with chevron, 44 + text), Cut, Copy, Paste, Rename, Delete, a separator, View (chevron), Split; then "⋯". When split, "Copy to other pane" and "Move to other pane" sit after Delete |
| Sidebar | 240 wide (160–400), colour `pane`, 1 px splitter that turns 3 px accent when hot. Section head 28 high: 11 px Semibold muted caps-free title at x=16, chevron at the right. Rows: pitch 30, drawn 28, inset 6 each side, radius 5 (UI/pane.rs:8-26); 16 px icon at x=12, 13 px label at x=36. Selected row: `on` fill and a 3 px accent bar at the left. Drive rows are 40 high: label on the first line, a 3 px free-space bar and "38 GB free" in 11 px muted below. Tree rows indent 14 per level with a 12 px disclosure chevron |
| List header | 30 high, 12 px muted titles, 10 px cell padding, a sort chevron beside the sorted title, 1 px `line` below; column edges are grabbable 4 px either side (`table`, UI/table.rs) |
| Details rows | 28 high by default (22 in "compact" density, 34 in "roomy"). 16 px icon at x=12, name at x=36 in 13 px `text`; Date modified, Type and Size in 13 px `muted`, Size right-aligned. Default widths: Name flexible (min 180), Date modified 150, Type 140, Size 90. No grid lines, no zebra. Hover: `hover` fill, radius 4, inset 4 from the list's edges. Selected: `on` fill, same shape. Focused row with the keyboard: 1 px accent ring. Cut items at 50% opacity. Tree-in-the-list: a 12 px chevron before the icon, 16 px indent per level |
| Icon grid | Four sizes, picture side 48 / 96 / 160 / 256 (from the thumbnail buckets 64/128/256/512, UI/thumbs.rs:43). Cell = picture + 16 wide and picture + 44 high (two lines of 12.5 px name, centred, middle-elided); 8 px gaps; hover and selection as rounded 6 px cell fills |
| Compact list | Names only, 22 px rows, laid out in columns top to bottom, the list scrolls sideways; column width = the widest name in view up to 280 |
| Pane strip (split only) | 28 high, `pane` colour, small breadcrumbs (12.5 px) at x=10, close button 20×20 at the right; the active pane's strip has a 2 px accent line on top and `text` colour, the other `muted`. Divider 1 px, 6 px grip |
| Status bar | 26 high, `bar` colour, 12 px muted text at x=12. Right side: free space, two 24×20 view toggles (details, icons), and the queue pill (22 high, radius 11, 8 px padding, a 12 px ring and 12 px text) only while something runs |
| Scrollbars | Overlay: 3 px thumb at rest, 8 px on hover, 3 px from the edge (UI/scroll.rs:22-48) |
| Menus | Rows 32, text 13.5, radius 8, shadow, 5 px padding, max width 420 (UI/menu.rs:242-253, 333) |
| Palette | A 640 wide card, 12% from the top, radius 10, field 50 high with 15 px text, rows 34, group heads 30, footer 28 (UI/palette.rs:31-37) |
| Toasts | Bottom centre, 16 px above the status bar, up to three, 8 px apart |

**Typography.** Segoe UI Variable Text, falling back to Segoe UI (UI/gfx.rs:131-148), drawn by
DirectWrite. 13 px for content, 12.5 for tabs, 12 for the status bar and header, 11 Semibold for
section heads, 13.5 in menus. Sizes and dates in the list use tabular figures if the face
offers them (to check).

**Colour.** `theme::LIGHT` and `theme::DARK` as they are (UI/theme.rs:43-97):

| Role | Light | Dark |
|---|---|---|
| list background (`page`) | `#fbfbfb` | `#202020` |
| title row | `#e9e9e9` | `#2e2e2e` |
| bar, status bar | `#f5f5f5` | `#292929` |
| sidebar (`pane`) | `#f3f3f3` | `#262626` |
| text / muted / faint | `#1b1b1b` / `#5c5c5c` / `#858585` | `#e6e6e6` / `#a3a3a3` / `#767676` |
| hover / press | `#e2e2e2` / `#d6d6d6` | `#3a3a3a` / `#444444` |
| selected row (`on`) | `#dce7f6` | `#333a48` |
| line | `#dcdcdc` | `#383838` |
| accent | `#005fb8` | `#60cdff` |
| field | `#ffffff` | `#1d1d1d` |
| popup | `#fcfcfc` | `#2c2c2c` |
| folder | `#c8901a` | `#dcab3f` |
| danger | `#c42b1c` | `#c42b1c` |

Backdrop (Mica or Acrylic behind the title row, bar and sidebar) is the existing setting
(`frost`, UI/frost.rs:230), off by default as in mdview.

**Icons.** Chrome icons are the toolkit's line glyphs: 16-unit grid, 1.25 stroke, round ends,
never filled (UI/glyph.rs:1-18). Present already: back, forward, up, reload, search, folder,
folder-open, drive, doc, image, music, new-file, copy, cut, paste, delete, pin, sort, filter,
view, sidebar, recent, more, gear, link, lock, open-with. To draw: home, desktop, downloads,
documents, pictures, videos, network, removable drive, optical drive, split, details/grid/
compact view marks, rename, new folder, properties, archive, terminal.

For **file icons in the list** the two mockup variants are:

- *Own set:* a filled folder in the `folder` colour (the one filled shape, so folders can be told
  from files at a glance down a 500-row list), and for files a page outline with a small
  coloured mark per family: image (green), video (purple), audio (pink), document (blue), sheet
  (green), slides (orange), PDF (red), archive (amber), code (teal), text (grey), executable
  (slate), font, shortcut arrow overlay. About 16 shapes at 16 px and again at 48+ for the grid.
- *System:* the shell's icon for each type and for each program, shortcut and `.ico`, as
  Explorer shows them.

Monochrome line icons for files, which is what a literal reading of "the family look" gives,
are the option I would rule out before mocking: a column of identical grey outlines cannot be
scanned.

### 4.3 Direction (b): Windows 11 / Fluent-like

The same regions, with Fluent's metrics and materials. Values are Fluent 2 / WinUI defaults as
I know them (assumed, not measured against Explorer today).

| Region | Specification |
|---|---|
| Window | 8 px corners, system shadow, **Mica** behind the title row, bar and sidebar by default; the list is a solid "layer" surface with an 8 px top-left corner where it meets the sidebar and bar |
| Title row | 40 high. Tabs: 32 high at the bottom of the row, width 100–240, active tab filled with the layer colour, 8 px top corners, no outward curves; 16 px system folder icon at x+12, label at x+36 in 12 px, close 24×24. New-tab 32×32. Caption buttons 46×40 |
| Bar | 48 high, transparent over Mica. Buttons 36×36, radius 4, icons from **Segoe Fluent Icons** at 16 px. Address field 32 high, radius 4, bottom border 1 px stronger than the others (the Fluent text-box edge), breadcrumbs 14 px with 12 px chevrons. Search field the same shape, 280 wide. Actions as in (a), "New" labelled |
| Sidebar | 280 wide, on Mica, rows 36 high, radius 4, inset 4; 16 px system icons at x=16, 14 px labels at x=44; selected row: subtle fill and a 3×16 accent pill at the left edge, rounded. Section heads 14 px Semibold `text` with a chevron |
| List header | 32 high, 12 px, sort chevron above the title (Explorer's place), `table`'s opt-in "Files" header style (UI/table.rs, `HeaderStyle`, `SortMark::Chevron`, reported) |
| Details rows | 32 high (24 in compact), 14 px text, 16 px system icons at x=16, name at x=44; hover and selection as 4 px rounded fills, selection in a neutral subtle fill with the accent only on the focus ring; optional check box column 32 wide |
| Icon grid | As (a), with 4 px radius and system thumbnails |
| Status bar | 24 high, on the layer, 12 px text; view toggles at the right as in Explorer |
| Menus, palette | Acrylic background, 8 px radius, rows 36, 14 px text, icons from the icon font; the context menu's first row is Explorer's icon strip (Cut, Copy, Rename, Share, Delete as 40×40 icon buttons) |

**Typography.** Segoe UI Variable: 14 px body (line 20), 12 px caption, 14 Semibold for heads.

**Colour.** Fluent neutrals with the **system accent** (`tokens`, and `platform`'s accent read,
UI/platform.rs imp 549, reported). Light: layer `#f9f9f9` at high opacity over Mica `#f3f3f3`,
text `#1a1a1a`, secondary `#5f5f5f`, stroke `#e5e5e5`, subtle hover 4% black, pressed 2% and
selected 6% black. Dark: Mica `#202020`, layer `#2b2b2b`, text `#ffffff`, secondary `#c5c5c5`,
stroke `#1d1d1d`, hover 6% white, selected 8% white. High contrast follows the system scheme
(W5b, done).

**Icons.** System shell icons everywhere in the list and sidebar (it is the point of this
direction to look native), Segoe Fluent Icons for the chrome. The own-set variant of this
direction would be flat filled icons in Fluent's style, which is a larger drawing job than (a)'s.

### 4.4 Which I would pick

**Direction (a), with the hybrid icons of section 0.** Reasons, in order: it exists (the tab
shape, bar, panes, menus and palette are drawn and tested; (b) needs an icon-font path the
toolkit lacks, a new tab shape, Mica on by default with its start-time and battery-saver rules);
it ports to Linux, where there is no Segoe Fluent Icons and no Mica; and a near-copy of Explorer
gets judged pixel by pixel against Explorer and loses on the 2% that differ, while a sibling of
mdview is judged as itself. What (b) has that (a) should borrow: the system accent as an option,
the 32 px roomy row as a density setting, and system icons for programs.

If the owner prefers (b) after the mockups, nothing in the architecture changes; it is roughly
two more weeks of toolkit drawing work.

### 4.5 Screens and states the mockups must show

For each direction, light and dark, at 1180×760 unless said:

1. **First run**: Home page, sidebar with Pinned and Drives open, Folders collapsed.
2. **Details view** of a mixed folder (about 25 rows visible), three files selected, one row
   hovered, status bar with the selection.
3. The same folder with **own icons** and with **system icons** (the icon decision, side by
   side).
4. **Address bar being edited**, with the completion list open; and breadcrumbs collapsed with
   `…` on a long path, with one chevron menu open.
5. **Several tabs**, one of them a search, one a split; the overflow state with 20 tabs.
6. **Split**: two panes, the active one marked, a selection, the two "to other pane" buttons.
7. **Icon grid** with thumbnails (medium), and **compact list**.
8. **Tree-in-the-list**: two folders expanded inline, one of them loading.
9. **Sidebar with the folder tree open**, synced to the current folder; a drive nearly full.
10. **Search**: (a) filtering "Here" as typed, chips row visible; (b) "Everywhere" results with
    the Folder column; (c) the offer to turn on instant search.
11. **Command palette** open with a few typed letters; **go to anything** with file results.
12. **Context menu** on a file: our verbs, then the shell's entries with their icons, one
    submenu open; and the same while the shell entries are still loading.
13. **Rename in place**, with the "name already exists" message.
14. **Queue**: the pill alone; the Operations panel with one running, one waiting, two done.
15. **Conflict sheet**: the whole-job answers, and the per-file table.
16. **Toast with Undo** after a move; **toast with failures**.
17. **Drag in progress**: card with count badge, a folder row lit as target, the cursor label
    "Move to Projects".
18. **Slow share** (the 2-second state) and **offline share** (the error page); "Connection
    lost" bar over a dimmed listing.
19. **Empty folder**, and **access denied**.
20. **Settings** page with the default-file-manager switch; the **"Make default?" infobar**.
21. **Narrow window** (700 wide): what folds away.
22. **Density**: compact, normal, roomy rows side by side.

The owner's mockup habit, from Sprawl (`sprawl/docs/mockups/designs-2026-11-20/`, reported):
small numbered HTML pages sharing one `kit.css` and `kit.js`, one state per page in a
fixed-size window on a stage, CSS variables for light and dark with a toggle that keeps
`?theme=` in the URL, and an `index.html` gallery with a line of "what and why" per card. The
same structure fits here, with a second toggle for direction (a)/(b).

---

## 5. Implementation

### 5.1 Feature map

Status: **have** = in the toolkit today; **road** = an open roadmap row; **new** = not planned
anywhere. "Home" says where new work should live: **T** toolkit (another application will want
it), **A** the mdfile application, **X** the separate index repository.

| Feature | Toolkit pieces | Status | Home |
|---|---|---|---|
| Window, frame, damage, timers, wake from workers | `host` (UI/host.rs:417 `App`, :279 `Event`; UI/host/cx.rs:98 `Cx`; `Proxy::send` :851) | have, **one window, once per process** (UI/host/run.rs:134; host.rs:172 "Deliberately not here: tabs and several windows", checked) | — |
| Several windows | W1b (RM:73) | road, L/high | T |
| Window place saved | `window_state` (W3), W12 open | have | A calls it |
| One instance, hand-over of a path | `single_mutex` (APP/single_mutex.rs:272, :678), `handover` (UI/handover.rs:40) | have, "not seen in an application" | — |
| Tab strip drawing | `chrome::draw_tab`, `tab_widths` (UI/chrome.rs:118, :173), `pins::move_tab` | have; needs a chosen icon and overflow (CS5, RM:372) | T (small) |
| Tab and session model, lazy tabs | pattern in mdview `workspace.rs` | new | A |
| Bar buttons, caption buttons | `chrome` | have | — |
| Breadcrumb / address bar | L6 (RM:101), `textfield::FieldInput`, `menu` | road, M | T |
| Path completion | `combo` has no inline completion (UI/combo.rs:112) | new | T, as part of L6 |
| Details list | `rows` (UI/rows.rs:29), `table` (UI/table.rs:167), `select` (UI/select.rs:34) | have | — |
| Hidden / reordered columns | L4 (RM:99) | road | T |
| Icon grid | `grid` (UI/grid.rs:48) | have | — |
| Compact list (column-major) | `grid` is row-major only | new, S | T |
| Tree-in-the-list | models carry `depth`; no widget; `outline` (UI/outline.rs:145) for late children | new, M | A first, T when stable |
| Type-to-jump | `select::TypeAhead` (UI/select.rs:321) | have | — |
| Rename in place | `rename` (UI/rename.rs:227), L5 done | have, unused so far | — |
| Folder listing | `dirlist` (APP/dirlist.rs: `FolderRead::start` :277, `Listing` :476, `apply` :572) | have; delivers a whole `Vec` at once, does not stream; `Entry` holds a `PathBuf` and a `String` each (dirlist.rs:95, checked) | T: F1b streaming and a compact entry (5.3) |
| Live changes | `dirwatch` (APP/dirwatch.rs:744), 30 s reconcile on Windows | have | — |
| Sidebar sections | `sections` (UI/sections.rs:159), `pane` | have | — |
| Folder tree | `tree::FileTree` reads on the calling thread, follows links, caps at 4,000 rows (UI/tree.rs:12-13, :145) → unusable here; `outline::Outline` instead | have (`outline`) | A |
| Split | `splitter` (UI/splitter.rs:55) | have | — |
| Palette, commands, user keys | `palette` (UI/palette.rs:189), `commands::Keymap` (UI/commands.rs:178), `keys` | have; Insert key missing (CS3) | — |
| Menus, submenus, flyouts, infobars, toasts, sheets | `menu`, `submenu::Cascade` (lazy children), `flyout`, `infobar`, `overlay`, `anim::Stack`, `overlay::Sheet` | have; a ready confirm dialog is CS11, open | — |
| Progress | `slider::draw_progress` (UI/slider.rs:590), spinner | have | — |
| Drag inside the window | `dnd` (UI/dnd.rs:154) | have; used for tabs and pins only | — |
| **OLE drag out and a full drop target** | L8 (RM:103); winit's drop gives no position while hovering | road, L/high | T |
| **Files on the clipboard** | L9 (RM:104); `platform` has text and HTML only | road, M/high | T; Sprawl's `copy_files` (sprawl `crates/sprawl/src/win32.rs:440`) is a start |
| **File operations with undo** | F3 (RM:125); patterns `moves`, `runs` | road, XL/high | T |
| Recycle bin | `platform::recycle` (UI/platform/recycle.rs:46): regular files only, local fixed drives only | have, too narrow | T: own `$Recycle.Bin` writer lifted from sprawl `crates/sprawl-advisor/src/recycle.rs` |
| **Volumes** | F4 (RM:126); Sprawl has `drives()` (win32.rs:135) | road, M/high | T |
| **Shell icons, shell thumbnails** | F5 (RM:127) | road, L/high | T |
| Own thumbnails | `thumbs` (UI/thumbs.rs:394), PNG and JPEG (`mdshared_text::image`) | have | — |
| **Shell context menu** | F7 (RM:129, deferred); Sprawl has a working single-item one (sprawl `crates/sprawl/src/shellmenu.rs`, 277 lines) | road | T for the COM part, A for the helper process |
| Open a file | `platform::open_file` is an allow-list of extensions (UI/platform.rs:1707) | have, unsuitable | A: plain `ShellExecuteEx`, on a worker |
| Properties, Open with | — | new | A (in the helper) |
| Quick access sync | — (`places` is something else: reading positions, APP/places.rs:26) | new | A |
| Known folders, `shell:` | — | new | A |
| Default handler registration | — | new | A |
| Search query language | sprawl-core `query.rs`, `filter.rs`, `kinds.rs` | exists in Sprawl | X |
| Index, service, pipe | sprawl-core `mft.rs`, `compact.rs`; advisor `pipe.rs` pattern | partly exists | X |
| Settings | `settings`, `settings::Form` and pages | have | — |
| Notifications | `notify` (W7) | have | — |
| Accessibility | `a11y` (UIA; lists report their full count) | have | — |
| Hand-off to mdview | `sister::open("mdview", …)` (APP/sister.rs:558) | have | — |
| Update in place | `updater` | have | — |
| Formatting | `fmt` (sizes, dates, `natural_cmp`); relative time is CS10, open | have | — |

The honest summary: the list-and-chrome half of a file manager exists, and **none of the Windows
shell half does**. The toolkit has no `IShellItem`, `IContextMenu`, `SHGetFileInfo`,
`DoDragDrop` or `CF_HDROP` anywhere (reported, by grep); its only hand-written COM is
`ITaskbarList3`. F3, F4, F5, F7, L6, L8, L9 and W1b are all open, and three of them are rated
high risk by the roadmap itself.

### 5.2 Crates, modules and threads

```
mdfile/                       (repo Kaan88/mdfile, pins markdown-shared-rs and mdindex)
  crates/
    mdfile-core/      no window, no unsafe, portable; everything testable headless
      location.rs     Location { Folder(path), Home, Search(query, scope) } (+ Archive later)
      address.rs      parsing: env, shell:, UNC, file://, quotes; completion requests
      session.rs      windows → tabs → panes; history; closed-tab stack; save/restore
      listing.rs      a pane's listing: dirlist + dirwatch + load stages + reachability
      treelist.rs     tree-in-the-list over several Listings
      viewprefs.rs    per-folder view, sort, columns (a small LRU file)
      commands.rs     the command table (ids, names, default keys, enable rules)
      search.rs       index client, local filter, walk fallback
      opsfront.rs     what the UI asks of the op engine; undo stack view
      net.rs          host reachability cache, deadlines
    mdfile-shell/     Windows only; every unsafe line and all COM of the application
      host_proc.rs    the --shell-host helper: its loop and its pipe
      menu.rs         context menu: enumerate, invoke (uses the toolkit's F7 piece)
      quick.rs        Quick access read / pin / unpin
      known.rs        known folders, shell: names
      register.rs     default-handler keys: write, verify, revert
      shellwin.rs     the IShellWindows registration for "show in folder"
      props.rs        Properties, Open with
    mdfile/           the exe
      main.rs         args; single-instance hand-over before anything else; mode switch
      app.rs          host::App: events, layout, draw
      chrome.rs  sidebar.rs  listview.rs  gridview.rs  split.rs  statusbar.rs
      palette.rs  queue_ui.rs  conflict_ui.rs  search_ui.rs  settings.rs  home.rs
```

One exe, three modes: the file manager, `--shell-host` (the helper), and later
`--elevated-op`. The index service is a different binary in a different repository (section 6).

**Threads** in the main process:

| Thread | Work | Starts |
|---|---|---|
| UI | winit loop, drawing, OLE drop target and drag source (must be this thread) | at launch |
| Listing pool, 4 workers (`pool`, APP/pool.rs:133) | folder reads, completion, stat for the status bar; generation numbers drop stale work | first listing |
| Watchers | `dirwatch`, one per shown folder | with a listing |
| Icons, 1 STA thread | `SHGetFileInfo` by extension; decoding | after the first frame |
| Thumbnails, 2 low-priority workers | `thumbs` | first grid view |
| Ops coordinator + one worker per busy device | the op engine | first operation |
| Index client | pipe I/O | first search |
| Volumes | a hidden window receiving shell change notifications | after the first frame |
| Helper process | shell menu, per-file icons, shell thumbnails, Quick access, Properties | first need; exits after 5 idle minutes unless one of its windows is open |

At rest with one tab: UI + 4 pool + 1 watcher + icon + volumes ≈ 8 threads, the same count
mdview shows (8 on the owner's running copy, checked).

### 5.3 The listing model for 100,000+ entries

What exists is sound in its algorithms (reported from `docs/features/f1-dir-listing.md`: a change
is O(log n) plus an insert; 1,000 changes on 100k entries took 17 ms in a debug build; every
change returns a `Remap` for the selection). Three things need work, all in the toolkit as an
"F1b" row:

1. **Streaming.** `FolderRead` hands over one `Vec` when the whole folder is read (dirlist.rs:262-270,
   checked). On a local SSD 100k entries take a few hundred ms (assumed), on a share many
   seconds. Deliver batches (first after 30 ms, then every 100 ms), each merged into the sorted
   listing with the existing `apply` path, so the first screen of a big folder appears as fast
   as a small one and a slow share visibly makes progress.
2. **A smaller entry.** `Entry` owns a `PathBuf` (the full path) and a `String` (the name) and two
   `Option<SystemTime>` (dirlist.rs:95-112, checked): two heap blocks and, by my estimate, 200+
   bytes an entry for typical paths, so 20+ MB for 100k. Store the folder path once, names in
   one arena, times as `i64`: about 40 bytes plus the name, 6 MB for 100k. The same change
   fixes a correctness trap: `name` is lossy for names that are not valid Unicode ("can be
   shown but may not open again", dirlist.rs:99), so operations must use the OS string, and the
   arena should hold that.
3. **Sorting off the UI thread** above some 20k entries (a natural-order sort of 100k names is
   tens of ms), and dropping a large listing on a worker (the doc notes the drop is on the UI
   thread).

Also needed per entry for a file manager and absent today: the attribute bits (system,
read-only, reparse kind, offline/placeholder) so that cloud placeholders and junctions get an
overlay and are never read by accident; and the file type text ("JPEG image"), which must
**not** be per entry: it is a per-extension lookup cached with the icons.

Memory policy: a tab that has not been shown for 60 s drops its listing and keeps path, scroll
and selection (mdview's `drop_idle`, `workspace.rs:1278`, reported). Thirty restored tabs then
cost thirty paths.

**Search results** are not a `Listing`. The service keeps the result set of the current query
and the client fetches rows by window (`rows a..b`), so a million results cost the client one
screen of rows. A million rows at 28 px is 28 million px, beyond what `rows::Rows`' `f32`
scroll holds exactly (`pub scroll: f32`, UI/rows.rs:38, checked); results should scroll on `viewport::Viewport`'s
`f64`.

### 5.4 Drawing, icons and thumbnails

**Virtualised drawing.** `Rows::visible` gives the 25–45 rows in view; only they are shaped and
drawn; `host`'s damage regions (up to 16 rectangles, UI/host.rs:28-41) keep a hover or one
arriving icon from repainting the list. Two rules the list code must keep: shape each visible
name once and cache the shaped run by (entry id, width) while it stays in view, and never
measure text for rows out of view (column auto-width uses the visible rows only, as the compact
list does). Scrolling a details view should then stay under mdview's 4 ms frame budget; this
must be measured in M1 with a 100k folder.

**Icons.** A row is drawn at once with the drawn icon for its family; the real icon replaces it
when it arrives.

- Key `(extension, size, scale)` for ordinary files: `SHGetFileInfo` with
  `SHGFI_USEFILEATTRIBUTES` on the icon thread, which touches no file and loads no handler for
  nearly all types (assumed). A folder with 10,000 files and 12 extensions costs 12 calls.
- Key `(path, mtime, size, scale)` for files that carry their own icon (exe, lnk, ico, cur, and
  types whose registered icon is `%1`): fetched in the helper process, for visible rows only, a
  few at a time, cancelled by generation when the view scrolls.
- Never ask for a per-file icon on a share that is marked slow; never ask for overlays in
  version 1 (overlay handlers are the classic in-process hazard: OneDrive, Dropbox, TortoiseGit).
- The by-extension icons are written to a small atlas file per scale in `%LOCALAPPDATA%\mdfile\`
  and loaded at the next start, so system icons are present at the first frame without COM;
  dropped when the shell says associations changed.
- Memory: a 16 px icon at 150% is 2.3 KB; 500 of them are about 1 MB.

**Thumbnails.** `thumbs` as it is for PNG and JPEG (decoded on our own workers, memory cap 24 MB,
disk cache keyed by path, length, mtime and bucket, UI/thumbs.rs:198). Everything else (video,
PDF, HEIC, RAW, Office) through the shell's thumbnail cache (`IShellItemImageFactory`), in the
helper, results stored in the same disk cache. Only for cells in view plus one screen ahead,
lowest priority, cancelled on scroll (`Thumbnails::set_generation`).

### 5.5 The file-operation engine (F3)

A toolkit module (the roadmap's XL/high row), built as `moves` and `runs` are: every disk call
behind a trait, the real disk as one implementation and a fake that can fail at any step as the
other.

**The seam.**

```rust
trait Fs {            // one per volume kind; the fake implements it in memory
    fn stat(&mut self, p) -> io::Result<Meta>;
    fn list(&mut self, p) -> io::Result<Vec<Meta>>;
    fn rename_new(&mut self, from, to) -> io::Result<()>;   // never replaces; CrossesDevices
    fn copy_new(&mut self, from, to_tmp, progress: &mut dyn Progress) -> io::Result<Copied>;
    fn make_dir(&mut self, p) -> io::Result<()>;
    fn remove_file / remove_empty_dir / set_times / hash ...
}
trait Bin { fn put(&mut self, p) -> io::Result<BinTicket>; fn restore(&mut self, t) -> ...; }
```

It is `moves::Files` (APP/moves.rs:931, checked) grown by a streaming copy and directory
listing. On Windows `copy_new` is **`CopyFile2`**: it keeps alternate streams, attributes, times,
sparse and compressed state, uses the SMB server's copy offload, and has a progress callback
that can pause and cancel. A hand-written read/write loop loses several of those quietly.

**The life of a job.**

1. **Plan** (worker): walk the sources, build the list of steps, find conflicts, check free
   space, check that names and path lengths are legal on the target. Nothing is written.
2. **Ask** once (conflicts, "no recycle bin on this volume", "not enough space").
3. **Journal**: write the plan to `%LOCALAPPDATA%\mdfile\ops\<id>.journal` and flush it, before
   the first change. As each step completes, append a line. `runs` already works this way,
   record first (reported: its tests assert the record exists before each move).
4. **Run**: same volume move = `rename_new`. Copy = `copy_new` to `name.~mdfile-part` then
   `rename_new` to the real name, so a cancel, crash or pulled cable never leaves a half file
   under a real name. Replace = the existing file goes to the bin (ticket in the journal), then
   the new one is renamed in. Cross-volume move = copy, verify, delete the source last.
   Verify (when on) = hash while copying and re-read the target.
5. **Finish**: mark the journal complete; it becomes the undo record. Keep the last 100 (or
   30 days).

**Undo** runs the journal backwards through the same engine, as a job in the same queue, with
the same progress and the same conflict rules; the table in 3.7 is its specification. Records
are signed the way `runs` signs its records (HMAC, reported), so a journal file edited by
something else is not replayed.

**Queue.** A coordinator owns the jobs; each job declares the devices it touches (volume → disk
number, share → host); a job runs when none of its devices is busy; order is the list order and
can be changed; pause is cooperative at file boundaries and inside `CopyFile2`'s callback.

**The bin.** The toolkit's `recycle` (through the `trash` crate) takes regular files only on
local fixed drives. A file manager deletes folders, and undo needs to find exactly what it
deleted. Sprawl already writes `$Recycle.Bin\<SID>\$I…/$R…` records itself (sprawl
`crates/sprawl-advisor/src/recycle.rs:1-10`, reported), which gives an exact ticket for restore
and shows up in Explorer's bin. Move that into the toolkit. Where a volume has no bin (shares,
some removable drives), deleting is permanent and the confirmation says so; I would not invent
a private trash folder on other people's servers.

**Tests on the fake file system**, in the style of `moves_tests.rs`' `Flaky` (APP/moves_tests.rs:131,
reported): for every operation kind, fail the n-th call for every n and assert the invariants:

- no source is gone unless its copy is whole and verified;
- no file under a real name is partial;
- the journal on disk describes exactly what was done;
- undo after any prefix of a job restores the starting tree, or reports precisely what it could
  not restore;
- a resumed job ends in the same tree as an uninterrupted one;
- races: a file planted at the target between plan and step; a source changed during copy.

Property tests over random trees and random failure points are worth their cost here; this is
the one module where a bug destroys the user's data.

### 5.6 Windows integration

All of it is new code with `unsafe`, in files the toolkit's unsafe list must name
(AGENTS.md:148-156, reported). Use the `windows` crate at the toolkit's pin (`=0.62.2`) for COM
interfaces, as Sprawl's shell menu does; `windows-sys` has no COM.

**Shell context menu (F7).** Sprawl's `shellmenu.rs` is the proven core: `SHParseDisplayName` →
`SHBindToParent` → `GetUIObjectOf(IContextMenu)` → `QueryContextMenu` → `TrackPopupMenuEx` →
`InvokeCommand`, with a window subclass forwarding menu messages to `IContextMenu2/3`. It
handles one item, runs on the UI thread, and its own comment says an extension "can crash
Sprawl". For mdfile:

- **Where it runs: the helper process.** Extensions load into the helper, not the file manager.
  A crash kills a process the user never sees; a hang hits a 2-second deadline; the tens of DLLs
  and megabytes they bring leave when the helper exits. The helper owns a hidden window, which
  is also the parent of anything the invoked command opens (Properties stays alive there).
- **What the user sees: one menu drawn by the toolkit.** It opens at once with our verbs (Open,
  Open in new tab, Cut, Copy, Paste, Rename, Delete, Copy path, Properties). The helper walks
  the shell's `HMENU` (text, state, bitmap, submenu) and sends it over; those entries appear
  under a separator, usually within 100–300 ms, with a one-row "loading" shimmer until then and
  de-duplicated against ours (by canonical verb: `cut`, `copy`, `delete`, `rename`,
  `properties`). Submenus are fetched when opened (`submenu::MarkedNode::lazy`). Choosing an
  entry sends its id back for `InvokeCommand`.
- **Fallback:** an item that is owner-drawn (no text to read) is shown as "More from <its
  module name>…", which opens the real native popup from the helper at that point;
  Shift+right-click opens the raw native menu directly. The mockup should show this is rare.
- Several selected items = several child PIDLs of one parent, which Sprawl's code does not do
  yet; items from different folders (search results) get our verbs only, plus the shell's when
  they share a parent.
- Our own verbs never go through the shell: Delete, Cut, Copy, Paste, Rename are the op engine
  and the clipboard, so they are undoable. This is why they are ours and on top.

The toolkit gets the reusable part (enumerate to a plain tree, invoke by id, the message
forwarding); the process boundary and its pipe are the application's.

**OLE drag and drop (L8).** winit registers its own drop target that reports file paths and, on
Windows, no position while hovering (reported). A file manager needs the whole contract, so:
create the window with winit's own drop handling off, call `OleInitialize` on the UI thread
after the first frame, and register an `IDropTarget` of ours (hit-test rows, breadcrumbs, tabs
and sidebar; negotiate the effect from keys and volumes; right-drag menu; spring-load timers).
Dragging out is `DoDragDrop` with our `IDataObject` and `IDropSource` and a drag image through
`IDragSourceHelper`. The hard part: `DoDragDrop` runs its own message loop on the UI thread
until the drop, so the host's loop is not turning; our drop-target callbacks arrive inside it
and must be able to update models and paint. The host needs a way to "draw a frame now" from
such a callback. That is the spike; if it cannot be made clean, the alternative is the host
owning the message pump on Windows for the duration.

**Clipboard (L9).** `CF_HDROP` plus `Preferred DropEffect` for cut, both directions, hand-written
as the owner decided (RM:40). Cut rows are dimmed until pasted or the clipboard changes
(clipboard listener). Paste of a bitmap or text as a new file is later.

**Volumes (F4).** Enumerate with `GetLogicalDrives` and `GetDriveTypeW` at once (neither waits
for a network, assumed); labels, file system and free space per drive on workers with a
deadline, network drives lazily. Arrivals and removals from `SHChangeNotifyRegister` on a hidden
window (drive added/removed, media inserted, network drive mapped or unmapped, which
`WM_DEVICECHANGE` alone does not report; assumed). Cached in the settings folder so the sidebar
is complete at the first frame.

**Quick access.** Read the pinned folders by enumerating the shell's Quick access folder
(`shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}`) in the helper; pin and unpin by invoking the
shell's own `pintohome` / `unpinfromhome` verbs, so Explorer's list and ours are one list.
Never parse or write the `automaticDestinations-ms` file that stores it; only watch its
modification time as the signal to re-read. The sidebar draws from our cached copy, so the
helper is not needed at start. (All assumed; a spike, but one with a harmless fallback: pins of
our own, imported once.)

**`shell:` and known folders.** `SHGetKnownFolderPath` for the names that are real folders (in
process, system code only). Anything that does not resolve to a file-system path is opened in
Explorer.

**Opening things.** `ShellExecuteEx` on a worker thread (it can block on a share and can show
UI), with the folder as working directory. "Open with" and Properties in the helper.

### 5.7 Becoming the default folder handler, and undoing it

Windows has no supported setting for this. What Files and OneCommander do, and what I would do
(key names from my memory of those products; I checked on this machine that the HKLM originals
exist as described and that HKCU has no overrides today):

| Key (all under `HKCU\Software\Classes`) | Value | Catches |
|---|---|---|
| `Folder\shell\open\command` and `Folder\shell\explore\command` | default = `"…\mdfile.exe" --shell-open "%1"`, and an **empty** `DelegateExecute` to mask HKLM's `{11dbb47c-a525-400b-9e80-a54615a090c0}` | folders opened by any program, the Run box, desktop folder icons |
| `Directory\shell\open\command`, `Drive\shell\open\command` | the same | some callers that name the narrower class |
| `CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command` | default = `"…\mdfile.exe"`, empty `DelegateExecute` | Win+E and the taskbar's Explorer button |

Per user, no elevation, and since HKCU normally has none of these keys, **undo is deleting what
we wrote**.

What `--shell-open` must do, in this order, before any window or font work:

1. If the argument is a file-system folder: hand it to the running instance (`single_mutex::send`)
   or start. This is the common case and must cost about what mdview's hand-over costs.
2. If it is something we do not show (`::{CLSID}` virtual folders, Control Panel, the Recycle
   Bin, a phone, a search-ms: link, a zip when archives are not built): open it in real Explorer
   **without going through the verb we replaced**, or the call loops back to us. Starting
   `explorer.exe <path>` is not safe for that; creating the window through Explorer's COM
   automation object (`ShellBrowserWindow`, navigate, show) should be (assumed; the first spike).
   A loop guard (an environment marker and a rate limit) backs it up.
3. Never show an error for an argument it does not understand; pass it on.

**"Show in folder".** Programs call `SHOpenFolderAndSelectItems`. As far as public descriptions
go (the ReactOS notes; Microsoft documents only the call), it looks for an open shell window on
that folder through `IShellWindows`, opens the folder if there is none (that reaches us, but
only with the folder: the selection is not in the command line), then asks the window's view to
select the items. To receive the selection mdfile has to be in the shell-windows table: register
an automation object per window that answers the chain the caller walks down to
`IShellView::SelectItem`. Files' launcher does a version of this: its source keeps a window
object alive for ten seconds for a caller "that is still probing" and then forwards the
selection (read today by a fetch agent from `src/Files.App.Launcher/FilesLauncher.cpp`). So it
is possible, and it is the fiddliest COM in the project. Programs that instead run
`explorer.exe /select,…` will probably keep getting an Explorer window (assumed); that is a
tolerable miss.

**Safety.** This is the one feature that can make the user's Windows feel broken, so:

- only offered by an installed copy whose path is stable (not a portable copy on a USB stick);
- written as one transaction with a record of what was there before;
- **verified at once**: after writing, mdfile asks the shell to open a test folder and checks
  that the request arrived at itself; if not, it reverts and says so;
- a "Keep this?" infobar with a 30-day silent self-check: at each start, if the keys point at an
  exe that is not this one or not there, repair or remove them;
- "Restore Explorer" in Settings, as a palette command, as `mdfile.exe --restore-explorer`, in
  the uninstaller, and written down in the README as the three `reg delete` lines, for the day
  the exe is gone and Win+E says "application not found". That failure (the exe deleted by
  hand) is the residual risk; a second tiny launcher exe in a system folder would close it but
  needs elevation, and I would not pay that.
- Explorer stays what it is for the desktop, the taskbar and the file dialogs; none of the keys
  touch those.

---

## 6. The search index decision

### 6.1 Facts

- Sprawl's fast scan opens the raw volume (`\\?\Volume{guid}`) and parses `$MFT` itself: boot
  sector, runlist, 8 MB chunks, 2–8 parser threads (sprawl `crates/sprawl-core/src/mft.rs:784-803,
  1062-1238`, reported). The open fails without administrator rights; `scan_auto` then falls
  back to a walk (`lib.rs:291-303`).
- It uses **no USN journal** and has no live updates; its plan calls USN replay "Phase 5, maybe
  never … That is Everything's trick" (sprawl `docs/plans/search.md:54`, checked).
- Speed: a fragmented C: in 7.6 s, of which 3.9 s is the MFT read (sprawl `CHANGELOG.md:276`,
  reported). The search index over 3.7 million names builds in about 0.2 s and a query is a
  parallel linear scan with no trigram index, by design (`search.rs:50, 174`).
- `CompactIndex` keeps "about 26 bytes an item plus the name" and "nothing here follows changes
  on disk" (sprawl `crates/sprawl-core/src/compact.rs:1-22`, checked). At about 25 bytes of
  name, that is roughly **50 MB per million files**: 150–250 MB for a well-used PC.
- Sprawl elevates by relaunching itself with `runas`; there is no service. Its one pipe
  (`sprawl-advisor/src/pipe.rs`) serves the running GUI to its MCP mode and is a good pattern:
  a DACL for one SID, first-instance flag, remote clients rejected, the peer's SID and image
  checked, a watchdog deadline.
- `sprawl-core` has no UI dependency: `windows-sys` and `regex` only (reported).
- Everything's answer to the same problem is a service: "The Everything service allows
  Everything to quickly index NTFS volumes and monitor NTFS volumes for changes without running
  Everything as administrator" (voidtools support page, via search today).

The one number that decides the design is the 50 MB per million files. mdfile's whole budget is
30–50 MB. **The index cannot live in mdfile's process**, whatever the privilege story.

### 6.2 Options

| | A. Elevated service holds the index | B. One-time elevation, snapshot file | C. Ask Sprawl | D. Walk without elevation, persistent cache | E. Thin elevated service, index in the client (Everything's shape) |
|---|---|---|---|---|---|
| **How** | Service reads MFT, follows USN, answers queries on a pipe | An elevated run writes a snapshot; mdfile loads it | mdfile queries a running Sprawl | A background walk of every drive, saved, refreshed | Service only passes MFT/USN data; each client builds its own index |
| **Security** | A SYSTEM service parsing disk data and answering local callers; file names across user profiles become visible unless filtered | Smallest surface; the snapshot file holds every file name and must be ACL'd | Sprawl must run elevated all the time, with a GUI | None needed; sees exactly what the user may see | As A for names; more raw data crosses the pipe |
| **Install** | One UAC prompt, a binary in Program Files, a service entry | A UAC prompt at each refresh | Sprawl installed and running | Nothing | As A |
| **Memory** | In the service, shared by both programs, file-backed so idle cost is near zero | In mdfile: +150–250 MB, breaks the lean target | In Sprawl: about 180 B an item for its tree | In mdfile or a helper: same as B | In **each** client: worst |
| **Freshness** | Live, within about a second (USN) | Stale from the moment it is written; another prompt to refresh | Stale: Sprawl has no USN | Minutes to hours; a full walk of C: is minutes and heavy on the disk | Live |
| **First index** | Seconds (MFT) | Seconds | Seconds | Minutes; never complete (folders the user cannot read) | Seconds |
| **Network drives** | Cannot: a service does not see the user's mapped drives or credentials | No | No | **Yes** | No |
| **Non-NTFS (exFAT, FAT, ReFS)** | By walking, in the service | By walking | By walking | Yes | By walking |
| **Sizes and dates in results** | Yes, kept current by re-reading the changed MFT record | Yes, as of the snapshot | Yes | Yes | Yes |

"Anything better?" Three more that I considered:

- **Windows' own search index** (the one Explorer uses): no elevation, already running; but it
  covers only indexed locations, answers in hundreds of ms to seconds, and knows nothing about
  most of the drive. Not "Everything-speed".
- **Everything itself, if installed**, through its IPC: instant and free, but a dependency on a
  closed program the user must install and keep running. Not as the design; possibly a
  three-line courtesy later.
- **An unprivileged USN read.** Recent Windows has `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL`, which
  as I remember it returns journal records filtered to what the caller may see without
  administrator rights (unverified: today's search did not confirm it; it is a spike). If it
  works, option B's snapshot could be kept fresh from an unelevated process. It would still put
  the index in a user process, and it would still need elevation for the first read, so it
  improves B without beating A. Worth knowing for a portable mode.

### 6.3 Recommendation: A, with D for what A cannot reach

**A small service, `mdindex`, in its own repository, used by mdfile and Sprawl.**

- **Binary:** `mdindex.exe`, about 1 MB (assumed), in `%ProgramFiles%\mdindex\`. It must not live
  in a user-writable folder: a service binary the user's programs can replace is a way to become
  SYSTEM. Runs as LocalSystem with only the privileges it needs declared and a write-restricted
  service token, so that a bug in it can write nowhere but its own data folder (assumed
  feasible; to design with care).
- **What it does:** for each fixed NTFS volume, read the MFT once (Sprawl's reader), then follow
  the USN journal with a blocking read. Creates, deletes and renames come straight from the
  journal records; for size and date changes it re-reads the one MFT record the journal names,
  a single 1 KB read. On start it loads its saved index and replays the journal from the saved
  position; if the journal was reset or wrapped, it reads the MFT again (seconds). Non-NTFS
  fixed volumes are walked and refreshed on a timer. Removable NTFS drives only when the user
  asks: parsing a stranger's USB stick as SYSTEM is the attack I would not volunteer for.
- **Memory:** the index is flat arrays (Sprawl's `CompactIndex` layout) in files under
  `%ProgramData%\mdindex\`, mapped into memory, with a small in-memory overlay for changes since
  the last merge. With no client connected the service lets the pages go, so an idle service
  costs a few MB of private memory; a query brings the name blob back from the file cache. The
  cost is real but it is paid once, outside mdfile, and only while searching.
- **Pipe:** `\\.\pipe\mdindex`, local only, in the shape of Sprawl's `pipe.rs` (first-instance,
  remote clients rejected, deadlines). Requests: `status`, `open(query, scope, sort)` → a result
  handle and a count; `rows(handle, a..b)` → names, parent paths, sizes, dates; `close`;
  `subscribe` for "the result set changed". Versioned from the first byte. Read-only: the
  service never touches a file on anyone's behalf. Query evaluation happens in the service, so
  a client holds one screen of rows.
- **Who may ask:** the index holds the name of every file of every user. Version 1: the pipe's
  DACL admits only the accounts enrolled at install (the installing user; more through an
  elevated command), stored under HKLM as Sprawl stores its admin switches
  (sprawl `crates/sprawl/src/admin.rs:69-115`). On a one-person PC that is exact. Later, for
  shared PCs: keep each folder's NTFS security id from the MFT record and check each distinct
  id once per caller, which gives per-user visibility at almost no cost. Everything does
  neither; this is the "slightly better".
- **Install and removal:** from inside mdfile at the first whole-drive search (3.1), or by a
  check box in the installer; one UAC prompt runs `mdindex.exe --install`. Removing it is one
  command and one prompt. It updates rarely and separately from mdfile, whose own updates stay
  free of prompts; the protocol version lets either side be newer.
- **What mdfile does without it, and for what it cannot reach (option D):** "Here" needs no
  index. "Subfolders" walks the tree from the current folder on a worker and streams results.
  For network shares and anything else the service cannot see, mdfile keeps a walked index per
  location the user asks to index ("Index this share for instant search"), stored in the same
  file format under `%LOCALAPPDATA%\mdfile\index\`, mapped, refreshed in the background when the
  share is used. Same query code, same results list; a line in the results says how old the
  index is.

Why not the others: B and E put 150–250 MB into every client; C needs Sprawl elevated and open
and gives stale answers; D alone is not Everything-speed and can never see the whole drive.

**The cost of A, stated plainly:** it contradicts "one small exe, no runtime" for this feature.
There is a second binary, a service, and one administrator prompt. I think the brief's own
"whole-drive index, Everything-speed" leaves no honest alternative, and making it opt-in at the
moment of first need keeps the first run and the base product true to the brief.

### 6.4 What moves out of Sprawl

Into the `mdindex` repository (Sprawl then depends on it, as mdfile does):

| Crate | From Sprawl | Changes needed |
|---|---|---|
| `mdindex-query` (portable, no unsafe) | `query.rs` (2,865 lines), `filter.rs`, `kinds.rs` | Evaluate against a small item trait instead of Sprawl's `Tree`, so the same parser filters a folder listing, the service's index and a walked index |
| `mdindex-core` (portable) | `compact.rs` (the index), the parallel scan from `search.rs` | Build straight from MFT records or a walk without an intermediate `Tree` (today `CompactIndex::build(&tree)` needs the 180 B/item tree first); a file-backed layout; an overlay for changes; folder-size totals |
| `mdindex-ntfs` (Windows, the unsafe) | `mft.rs` (1,892 lines), `identity.rs` | Keep the record's security id and created time; add the USN reader (new); fuzz the record parser, since it now runs as SYSTEM |
| `mdindex-walk` | `walk.rs`, parts of `local.rs` | Persistent, resumable |
| `mdindex-ipc` | the pattern of `sprawl-advisor/src/pipe.rs` | A binary protocol instead of one JSON line; result handles |
| `mdindex` (the service exe) | — | new |

Sprawl gains something from the move too: with the service present it can scan without being
elevated and its search becomes live.

It should not go into `markdown-shared-rs`: it ships a privileged binary with its own review and
release rhythm, and Sprawl does not use the toolkit (reported: no mdshared dependency in
Sprawl's `Cargo.toml`; its port is "on hold", `docs/plans/future-features.md:439-458`).

---

## 7. Lean targets

### 7.1 What mdview achieves

| Measure | mdview's documents | Measured today |
|---|---|---|
| First frame, warm | 76.9 ms median, quiet runs 74–80 (`markdown-viewer-rs/docs/measurements/2026-11-30-1.3.0-against-1.2.2.md`, reported) | **242–312 ms** over 8 runs (one run 438), while the machine sat at about 72% CPU from other jobs |
| Private memory | 26.0 MiB | 25.8–26.3 MB (14 runs) |
| Working set | 44.6 MiB | 44.6–45.7 MB |
| Threads | — | 11 just after start; 8 in the owner's long-running copy |
| Exe size | 9.5–10.0 MB | 10,537,984 bytes installed (v1.3.0) |
| Cold start (after a reboot) | **never measured** (`docs/HANDOFF.md:1693`, reported) | not measured |
| Toolkit example with a 2,000-row list (`purge_shape`) | first frame 63.9 ms against 41.7 ms for a bare window; exe 3.46 MB (RM:217-219) | — |

How I measured: the installed `mdview.exe` 1.3.0 on this PC (i7-14700KF, Windows 11), started
with `fixtures/showcase.md --no-session --behind`, `MDVIEW_STARTUP_TRACE` set, settings and
`LOCALAPPDATA` pointed at a scratch folder (deleted afterwards) so the owner's running copy was
not disturbed; memory read after 2–3 s. Memory agrees with the documents to the megabyte. The
start time does not, and the trace shows why: every stage took about 17–20 ms where the quiet
runs take a few, the mark of a busy scheduler (another researcher was working on the same
machine). So I confirm the memory figures and **cannot confirm the 77 ms today**; I have no
reason to doubt it for a quiet machine. The toolkit's own roadmap records the same effect:
names visible in 241 ms quiet and "816–1863 ms" under full load (RM:217).

### 7.2 Reading the brief's targets against that

- **"Cold start under ~150 ms."** Warm, yes, with room: the base (window, fonts, first frame) is
  60–80 ms and a file list is cheaper to lay out than a Markdown page. Truly cold nobody has
  measured, and under load even mdview takes 250–300 ms. I would restate the target as three
  numbers the plan can test: **warm first frame ≤ 100 ms** on a quiet machine with the listing
  of a 1,000-entry local folder visible in that frame or the next; **a second launch (folder
  opened by another program) ≤ 30 ms** to hand over; **cold measured and recorded**, with
  ≤ 300 ms as a first aim.
- **"About 30–50 MB RAM."** As private memory: comfortable for one ordinary tab (mdview's 26 MB
  includes a Markdown engine mdfile does not need). It is threatened by, in order: shell
  extensions if loaded in process, the index if held in process, a 100k-entry listing with
  today's `Entry` (20+ MB), and the thumbnail cache (capped by us). With the helper process,
  the service, the compact entry and a 24 MB thumbnail cap, I expect about 20–25 MB at rest and
  under 50 MB in a 100k folder with thumbnails (estimate, to be measured in M1 and M2).
- **"One small exe, no runtime."** 4–6 MB is plausible (purge_shape is 3.5 MB; mdview's extra
  megabytes are Markdown and highlighting). True for the file manager; not true for whole-drive
  search (section 6).

### 7.3 What threatens them, and how each is kept off the start path

| Threat | Cost if done naively | Kept off the start path by |
|---|---|---|
| Shell icon calls (`SHGetFileInfo`, COM start) | Tens of ms for the first call; can block on a share | Drawn icons in the first frame; the saved icon atlas; real calls on the icon thread after the first frame |
| `IContextMenu` and other shell extensions | Dozens of third-party DLLs, tens of MB, threads that never leave; crashes and hangs | The helper process, started at the first right-click |
| The search index | 50 MB per million files; seconds to load | The service; the client connects at the first search |
| OLE (`OleInitialize`, registering the drop target) | A few ms and COM in the process (assumed) | After the window is shown |
| Volumes: labels and free space | A dead mapped drive can block for 30 s | Cached list at start; refresh on a worker |
| Quick access read | COM, shell namespace | Cached pins; refresh in the helper when the store changes |
| Restoring 30 tabs | 30 folder reads, some on shares | Only the active tab loads |
| Being the folder handler | A process start for every folder any program opens | The hand-over path runs before fonts, winit or settings are touched, as mdview's single-instance check is its first stage (0.0 ms in the trace above) |
| Update check, notifications (WinRT), accessibility tree | Network, WinRT start | After the first frame, on workers; the a11y tree only when a client asks |
| A big folder as the start folder | A 100k read before the first frame | The frame never waits for the listing; streaming batches |

The rule that makes this checkable: **before the first frame, the process may read its settings
file, its cached sidebar and icon atlas, and nothing else; no COM, no registry beyond what the
toolkit already reads, no network, no file-system call on any path the user chose.** A startup
trace like mdview's, kept from the first milestone, and a test that fails when a new stage
appears before "first frame".

---

## 8. Risks and open questions, ranked

### Risks

| # | Risk | Why it ranks here | What reduces it |
|---|---|---|---|
| 1 | **Replacing Explorer as folder handler is unsupported.** The keys are folklore; "show in folder" needs a faked shell window; a Windows update can change either | It is the brief's defining role, and failure looks like "Windows is broken". Files still calls its switch experimental | Spikes first (M0); verify-and-revert at the moment of switching; make the product good as a non-default first, so the role is a late milestone and not a foundation |
| 2 | **The file-operation engine can destroy data** | The roadmap's own XL/high; undo for everything multiplies the cases | The fake file system and failure-at-every-step tests before any UI; `CopyFile2` for the bytes; temp names; the owner uses it on real data only after the invariants pass |
| 3 | **OLE drag and drop inside a winit loop** | A modal system loop on the UI thread of a toolkit that owns its loop; rated L/high; no fallback keeps the brief's "OLE drag and drop" | Spike in M0; if it fails, the host must own the message pump on Windows |
| 4 | **Third-party shell extensions** (menu, icons, thumbnails) | Crashes, hangs and memory from code we do not control; the main threat to "lean" | The helper process; deadlines; our own verbs never depend on it |
| 5 | **The service: security and friction** | A SYSTEM process parsing disk structures; a second binary; a UAC prompt | Opt-in; minimal and read-only; restricted token; fuzzing; fixed drives only by default; enrolled callers only |
| 6 | **Scope.** mdview is about 26,000 lines without tests (reported). mdfile's application code will be of that order, plus 8 open toolkit rows (three high-risk, one XL), plus the index repository | Version 1 as the brief lists it is the size of mdview and a third of the toolkit again | The roadmap's order below makes it useful early and replaceable late; cut lines are marked |
| 7 | **mdfile is the first user of much of the toolkit's file side.** `dirlist`, `rename`, `dnd`, `single_mutex`+`handover` are each marked "not seen by a person" or "not used by an application yet" (RM:100, 102, 123, 204-205) | Expect rework in pieces that look finished | Budget for it; M1 exists to shake them |
| 8 | **Several windows** need W1b (L/high), and `host::run` is once per process | Drag between two windows and "new window" are basic file-manager acts | Start with one window; decide in M0 between W1b and one process per window |
| 9 | **Hidden blocking calls on shares** | One `metadata` call on the UI thread undoes the promise | The rule in 3.9 as a lint: file-system and shell calls are not callable from the UI module at all (the types live behind the worker API) |
| 10 | **Windows path edge cases**: paths over 260, names ending in a dot or space, reserved names, case-sensitive folders, names that are not valid Unicode, junction loops, cloud placeholders that download when read | Each is a small data-loss or hang story | OS strings end to end; `\\?\` paths in the engine; never follow links (dirlist already does not); placeholders are never opened for thumbnails or hashes |
| 11 | **The lean numbers under real conditions** | Cold start is unmeasured; under load the family's start triples | Measure from M1; restate the targets (7.2) |

### Costs in the brief that the owner may not see

1. **"Whole-drive index, Everything-speed" and "one small exe, no runtime" cannot both hold.** The
   index needs a privileged component and 150–250 MB of (shareable, file-backed) memory
   somewhere. My answer is the opt-in service.
2. **"Native shell context menu" and "lean" pull against each other.** In process, the menu makes
   mdfile as heavy and as fragile as Explorer. The helper process is the price of having both.
3. **"Default folder handler" covers more than folders.** The same hook receives Control Panel,
   the Recycle Bin, phones and search links. Since MTP and virtual folders are out of scope,
   mdfile must pass those to Explorer, so Explorer windows will still appear sometimes. That is
   correct behaviour, but the owner should expect it.
4. **"Undo for everything" has two honest exceptions**: a permanent delete, and a delete on a
   volume with no recycle bin (most network shares). The UI says so before the act.
5. **"Quick access in sync"** rests on shell verbs that are not a documented contract. If they
   move, the fallback is our own pins.
6. **"Mock up both" icon and look choices** are cheap now, but a Fluent look that uses the
   system icon font and Mica does not port to Linux; the family look does.
7. **Tabs restored on restart plus network shares** means a restored tab may point at a share
   that is gone; lazy loading makes this harmless, but only if every tab is lazy.

### Questions for the owner, most consequential first

1. **Win+E while a window is open: a new window or a new tab in it?** I recommend a new tab in
   the most recently used window, with a setting, because it is instant and keeps one window to
   manage; Explorer opens a window. (This also decides how early W1b is needed.)
2. **Is one administrator prompt, at the first whole-drive search, acceptable?** And is "only the
   accounts enrolled at install may query" the right rule for your machines?
3. **The context menu drawn by mdfile from the shell's entries (my choice), or the raw native
   popup as Sprawl shows it?** The first looks like the product and works in dark mode; the
   second is exact for owner-drawn entries and cheaper to build.
4. **Operations that need administrator rights in version 1?** I left them out (error plus "Open
   in Explorer"). If the owner often copies into protected folders, it moves up.
5. **Which Windows versions?** I assumed Windows 10 1809 or later works and Windows 11 looks best
   (backdrop needs build 22621, UI/platform.rs:2147).
6. **Does "compact list" mean Explorer's List view** (names in columns, scrolling sideways), as I
   took it, or a denser details view? The second is only a density setting.
7. **A status bar?** I added one; mdview has none.
8. **Should mdfile stay running after its last window closes** (instant Win+E, about 20 MB
   always)? I say no: 80 ms is fast enough, and "lean" should include "gone when closed".
9. **Where does the F3 engine get its first real use?** The roadmap's rule says a piece reaches
   the toolkit's `main` once an application uses it; mdfile is that application, so the engine
   will be developed on a toolkit branch pinned by mdfile for some time.

---

## 9. Phased roadmap

Each milestone ends in something the owner can run, and names what it proves. Sizes are relative
(S about a week of focused agent work with review, M two to three, L more).

| # | Milestone | Contains | Proves |
|---|---|---|---|
| **M0** | **Six spikes** (S each, throwaway code, outside `ref/`) | (1) The handler keys on a test account: Win+E, a folder from another program, a virtual folder passed to Explorer without a loop, revert. (2) "Show in folder" from a browser and from VS Code reaching a registered fake shell window. (3) `DoDragDrop` and a custom `IDropTarget` in a `host` window, painting during the drag. (4) The shell menu enumerated in a second process and drawn from its `HMENU`; how many real entries on the owner's PC are owner-drawn. (5) USN: following the journal from a service; whether the unprivileged read exists and what it returns. (6) Two windows in one process on `host`, or the cost of W1b | That the brief's four hardest promises are buildable as designed. Any failure changes the plan before code depends on it |
| **M1** | **A browsing window** (M) | `host` app, one window, one tab; details view on `dirlist`/`dirwatch`/`table`/`select`; back, forward, up; breadcrumb bar (L6); sidebar with known folders and drives (F4, cached); type-to-jump; open files; drawn icons; the load stages for slow and offline shares; settings and session files; startup trace | The lean numbers with a real 100k folder (first frame, memory, scroll frame time); F1b streaming and the compact entry; that the toolkit's unused pieces hold |
| **M2** | **A pleasant browser** (M) | Tabs with lazy restore; grid view with thumbnails; compact list; tree-in-the-list; folder tree in the sidebar; command palette and go-to-folder; key editor; system icons (F5) with the atlas; Home page; rename, new folder, delete to the bin as single journalled operations; status bar; light and dark | That one pane with tabs is a better daily browser than Explorer for looking at files. The owner can start living in it read-mostly |
| **M3** | **File operations** (L) | The F3 engine in full on the fake file system, then the real one: copy, move, queue, conflicts, undo, verify, resume after a crash; clipboard files (L9) shared with Explorer; split panes with "to other pane"; the Operations panel, conflict sheet and toasts | The engine's invariants; that split-on-demand plus a queue gives the commander's working rhythm without its face |
| **M4** | **Search** (L; the service work can begin in parallel with M1, since it is a separate repository and helps Sprawl at once) | The `mdindex` crates out of Sprawl; the service with MFT and USN; the pipe; search box, scopes, chips, results list, `Ctrl+P` over files; the walk fallback and the indexed-share option; Sprawl moved onto the shared crates | Everything-speed without elevation of the app; idle memory of the service; freshness within a second. **With M4 the brief's two must-haves, tabs and instant search, are both in** |
| **M5** | **The shell** (L) | The helper process; the context menu (F7); Properties and Open with; per-file icons and shell thumbnails through it; OLE drag and drop both ways (L8); Quick access sync; `shell:` paths | That mdfile works with every other program the way Explorer does, and stays lean while doing it (memory before and after a right-click) |
| **M6** | **Explorer replacement** (M) | The default-handler switch with verify and revert; the shell-window registration for "show in folder"; several windows (W1b or the M0 answer); installer and updater; accessibility pass with the UIA scripts; two weeks as the owner's default with a log of every folder open that went wrong | The role in the brief. **This is version 1.0** |
| later | In the order of 2.2 | Preview pane; folder sizes from the index; batch rename; elevated operations; archives; the Recycle Bin as a location; terminal panel; compare and sync; Linux | — |

Where to cut if it runs long: verify-by-hash and the per-file conflict table can follow M3;
indexed network shares can follow M4; Quick access sync can fall back to imported pins; "show in
folder" selection can ship after 1.0 with the folder merely opening. What I would not cut: the
journal and its tests, the helper process, and the rule that the UI thread never waits.

Toolkit rows this plan asks for, in the order it needs them: L6 breadcrumb with completion; F1b
(streaming, compact entry, attribute bits); F4 volumes; the tab icon and overflow (CS5); F5
icons; the column-major grid; F3 with the bin writer; L9; F7; L8; W1b; L4.

---

## Sources outside the three repositories

- voidtools, "Everything Service" support page (the service lets Everything index and monitor
  NTFS volumes without running as administrator; pipe name): https://www.voidtools.com/support/everything/everything_service
- Files documentation, "Set Files as the default file manager" (a registry workaround, covers
  Win+E, warned as risky): https://files.community/docs/configuring/replace-file-explorer
- Files launcher source, read today for its handling of shell folders and of "show in folder"
  callers: https://raw.githubusercontent.com/files-community/Files/main/src/Files.App.Launcher/FilesLauncher.cpp
- Microsoft, `SHOpenFolderAndSelectItems`: https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shopenfolderandselectitems
- ReactOS issue describing how that call finds or opens a shell window: https://jira.reactos.org/browse/CORE-9367
- Microsoft, change journal operations (administrator rights): https://learn.microsoft.com/en-us/windows/win32/FileIO/change-journal-operations

Not verified today and marked "assumed" above: the exact registry key list in 5.7 (the Files
`.reg` template could not be fetched), the `ShellBrowserWindow` escape hatch, the Quick access
verbs, the unprivileged USN control code, `SHGetFileInfo`'s behaviour with
`SHGFI_USEFILEATTRIBUTES`, and Fluent's exact metrics in 4.3.
