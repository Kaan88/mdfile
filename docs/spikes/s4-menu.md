# S4: the merged context menu — **prepared, not run**

Status (2026-12-10): the spike's code is written and its platform-free half is tested on Linux.
**Nothing has run on Windows yet**, so no question below is answered. The owner runs it on the
PC following `spikes/s4-menu/README.md` (it reads menus only; it invokes only on `s4-test*`
files), then fills in the tables and changes the status to "run".

The task (PLAN §9): Sprawl's `shellmenu.rs` in a second process, extended to several items; walk
the built `HMENU` into a tree (text, state, verb, icon bitmap → pixels, submenus filled on demand)
for 20 real files; invoke by id; count owner-drawn and late-filled entries; time it. Then the
fallback: the native popup shown by the helper over the main window; stall and kill the helper
mid-build. **Done when:** a table per file type (entries read / owner-drawn / wrong), the median
time to the tree, invoke works, and the fallback's focus, keyboard and dismissal behave.

## What was done (Linux, 2026-12-10)

- `spikes/s4-menu/`: `helper` (Win32: bind, `QueryContextMenu`, walk, `WM_INITMENUPOPUP` through
  `IContextMenu3/2`, `InvokeCommand`, `TrackPopupMenuEx`), `driver` (process, deadlines, kill,
  table), and `fakehelper` (canned menus, for tests). JSON lines on stdin/stdout, prefixed `@s4 `
  so an extension printing to stdout cannot break the protocol.
- `cargo test`: **47 tests pass** (36 unit, 11 integration), `cargo clippy` clean. Covered: menu
  flags → kinds (owner-drawn, bitmap-only, separators, `HBMMENU_CALLBACK`, checkmark bitmaps),
  labels (`&`, `&&`, tab accelerators), counts through filled submenus, fill-by-path, the
  duplicate-verb rule, BGRA → RGBA with the three alpha kinds, PNG output, the protocol, the
  deadline state machine (build killed at 2 s; invoke warned, never killed; popup no deadline),
  and the driver against `fakehelper` as real processes: a stalled build killed at its deadline
  and a fresh helper answering, a crash noticed at once, stdout chatter ignored, stale answers
  ignored, a helper that never gets ready killed, invoke refused on non-test files.

## What is unchecked

- **Never compiled:** `src/win/mod.rs`, `src/win/shell.rs`, `src/win/helper.rs`,
  `src/win/mainwin.rs`, the Windows branch of `src/bin/helper.rs`, and `cmd_popup` /
  `process_alive` in `src/bin/driver.rs`. Cross-compiling was ruled out, and the `windows`
  crate cannot be type-checked on a Linux host. Every signature, struct and constant was checked
  by hand against the `windows` 0.62.2 source (Sprawl's version); the shell calls copy Sprawl's
  `shellmenu.rs`. Expect small compile fixes on the first Windows build; note them here.
- Everything that needs the shell: whether the walk reads what Explorer shows, the times, the
  icon formats, late filling, focus behaviour.

## What the Windows run must fill in

**Per sample** (from `driver tree --list samples.txt`; "Wrong" by comparing with Explorer's
"Show more options" menu):

| Type | Sample | Entries read | Owner-drawn | Other unreadable | Wrong | Submenus (late-filled / not opened) | Icons (read / callback / failed) | Dup. of mdfile verbs | Cold ms | Median warm ms | Median expand ms | Δ private KB | Error |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| | | | | | | | | | | | | | |

**Summary:** median time to the tree, cold: __ ms; warm: __ ms (p90 __); submenu fill: __ ms;
entries readable: __ of __; owner-drawn: __ (from which programs: __); submenus filled late:
__ of __; alpha kinds seen: __; helper private bytes at rest __ KB, after a right-click __ KB.
Multi-selection (3 × .jpg): __. Extended verbs: __.

**Invoke by id** (`driver invoke`, test files only):

| Entry | Where | Worked | Its window survived the helper's exit |
|---|---|---|---|
| Open (`open`) | top level | | |
| Properties (`properties`) | top level | | |
| Compressed (zipped) folder | Send to | | |
| 7-Zip entry | 7-Zip submenu | | |

**Stall and kill** (`driver stall`, `driver crash`): killed after __ ms; old process gone: __;
new helper ready in __ ms; next build __ ms.

**Fallback popup** (`driver popup`, own owner window / owned by the main window):

| Check | Own window | Owned by main |
|---|---|---|
| Popup takes the keyboard at once | | |
| Arrows, Right/Left into and out of submenus, Enter, Esc | | |
| Closes on a click outside (window, desktop, other app), on Alt+Tab | | |
| Main window active again afterwards | | |
| Submenus (Send to, Open with, 7-Zip) filled; owner-drawn entries drawn | | |
| K (helper killed) while open: popup gone, window usable | | |
| S (stalled build): killed at 2 s, window stays draggable | | |

## Open questions for the run

1. Do Windows 11's packaged-app entries (`IExplorerCommand`, e.g. "Open in Terminal") appear in
   the `IContextMenu` the helper gets, or only in the new short menu?
2. "More from <program>…" needs the program behind an owner-drawn entry; the built `HMENU` does
   not say. Is the help text (`GCS_HELPTEXTW`) or the verb enough, or does it need the handler's
   CLSID from the registry?
3. Should the walk send `WM_INITMENUPOPUP` for the top level too, as Explorer's menu loop does?
   The spike does not; count the "wrong" entries first.
4. Is the 2 s deadline right for a cold first build (extensions loading from a cold disk)?
5. Commands whose UI lives in the helper (Properties): the helper must not exit while one is
   open; how does mdfile know (the window list of the process)?
