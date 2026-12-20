# S4: the merged context menu

**Windows run and review rerun, 2026-12-13.** Windows 11 Pro 26H2, build 26300.10248, one
display at 100% scale. The initial sweep completed. The review rerun reproduced the timeouts,
and a stack walk identified Google Drive's shell DLL blocking the text-file request. The
drive-root menu returned in 298 ms end to end. The owner's popup check: unavailable (2 s
deadline) with Google Drive running; working with Google Drive quit; individual interaction items
not confirmed one by one (see "Native popup").

## Build and coverage

- The original Windows code compiled on the first attempt. `cargo test` passed all 47 tests
  (36 unit, 11 integration) and `cargo build --release` succeeded, using the configured Cargo
  defaults. There were no compile fixes to the original spike. The comparison probe added the
  `Win32_System_Ole` binding required by `IShellView`.
- After the review fixes, `cargo test` passed all 51 tests (37 unit and 14 integration),
  and `cargo build --release` succeeded. The new tests cover a marked fixture, a reparse
  directory, hard links, unsafe verbs, a stuck stdin writer, EOF with a live child and a
  child that stays alive after Bye.
- The real helper requires the run's marked fixture directory under TEMP. It checks the
  selected regular file and its resolved parent, rejects reparse points and hard links, and
  pins the checked components on Windows. It verifies the menu command's canonical verb
  before invoking by ID. The allowed verbs are Properties, Open on text, and 7-Zip ZS Test
  archive on ZIP/7z. A direct Windows helper pipe check rejected a directory and an
  unprefixed file in a fresh fixture. That directory was removed. The helper also balances
  COM initialization on normal exits.
- Pipe writes now run on a worker, and the deadline includes delivery. EOF and Quit share
  the relevant deadline through child exit. Popup construction and completion are timed.
  Native `TrackPopupMenuEx` interaction is untimed. A timeout marks the stand-in window
  **Windows menu unavailable**.
- Ran normal and extended menus on 20 real single selections, plus three JPEGs from one folder.
  SVG, WAV, RTF and CSV replaced the example's 7z, MSI, DOCX and ISO. The ignored
  `spikes/s4-menu/samples.txt` holds the local paths.
- A cold build is the first request in a fresh helper. The Windows file cache was left warm.
  Each successful cold tree got five warm builds and a walk through submenus to depth 3. Timing
  includes icon extraction. The initial hook recovery and real commands ran on disposable
  fixtures. No shell command was invoked during the review rerun.

## Menu tree results

Entries exclude separators and include descendants. Initial cold and warm values are measured
inside the helper. Expand is measured per submenu. Δ private is taken after the cold tree, before
expanding submenus. The comparison uses the classic menu returned by a selection inside a
hidden Explorer shell view. It compares labels, state and descendants. The interactive
**Show more options** popup remains unchecked.
[IExplorerBrowser](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nn-shobjidl_core-iexplorerbrowser)

| Type | Read / total | Owner-drawn | Other unreadable | Classic view differences | Submenus (late / unopened) | Icons (read / callback / failed) | Duplicate verbs | Initial cold ms | Initial warm median ms | Initial expand median ms | Initial Δ private KiB | Review first click |
|---|---:|---:|---:|---:|---|---|---:|---:|---:|---:|---:|---|
| .txt | 69 / 69 | 0 | 0 | Unavailable | 7 (4 / 0) | 21 / 0 / 0 | 5 | 270 | 28 | 3.2 | 11,676 | 2,036 ms · timeout |
| .md | 81 / 81 | 0 | 0 | Unavailable | 8 (4 / 0) | 21 / 0 / 0 | 5 | 283 | 28 | 1.0 | 11,648 | 2,051 ms · timeout |
| .zip | 83 / 83 | 0 | 0 | Unavailable | 8 (4 / 0) | 22 / 0 / 0 | 5 | 249 | 28 | 1.2 | 11,880 | 2,045 ms · timeout |
| .svg | 84 / 84 | 0 | 0 | Unavailable | 8 (4 / 0) | 24 / 0 / 0 | 5 | 271 | 27 | 1.6 | 11,692 | 2,030 ms · timeout |
| .exe | 74 / 74 | 0 | 0 | Unavailable | 6 (2 / 0) | 17 / 0 / 0 | 5 | 410 | 156 | 0.1 | 14,796 | 2,055 ms · timeout |
| .wav | 71 / 71 | 0 | 0 | Unavailable | 7 (4 / 0) | 22 / 0 / 0 | 5 | 325 | 36 | 3.0 | 11,652 | 2,046 ms · timeout |
| .lnk | 66 / 66 | 0 | 0 | Unavailable | 5 (1 / 0) | 26 / 0 / 0 | 5 | 477 | 220 | 0.1 | 15,304 | 2,053 ms · timeout |
| .jpg | 81 / 81 | 0 | 0 | Unavailable | 7 (4 / 0) | 29 / 0 / 0 | 5 | 592 | 68 | 2.0 | 67,840 | 2,048 ms · timeout |
| .png | 79 / 79 | 0 | 0 | Unavailable | 7 (4 / 0) | 27 / 0 / 0 | 5 | 316 | 61 | 1.3 | 12,508 | 2,036 ms · timeout |
| .pdf | 73 / 73 | 0 | 0 | Unavailable | 7 (4 / 0) | 26 / 0 / 0 | 5 | 272 | 28 | 2.3 | 12,008 | 2,031 ms · timeout |
| .rtf | 68 / 68 | 0 | 0 | Unavailable | 7 (4 / 0) | 18 / 0 / 0 | 5 | 250 | 30 | 2.8 | 11,888 | 2,034 ms · timeout |
| .xlsx | 74 / 74 | 0 | 0 | Unavailable | 7 (3 / 0) | 13 / 0 / 0 | 5 | 319 | 40 | 0.1 | 11,756 | 2,045 ms · timeout |
| .mp4 | 71 / 71 | 0 | 0 | Unavailable | 7 (4 / 0) | 25 / 0 / 0 | 5 | 325 | 85 | 1.3 | 11,996 | 2,041 ms · timeout |
| .mp3 | 72 / 72 | 0 | 0 | Unavailable | 7 (4 / 0) | 23 / 0 / 0 | 5 | 276 | 38 | 2.9 | 12,164 | 2,032 ms · timeout |
| .ps1 | 73 / 73 | 0 | 0 | Unavailable | 7 (3 / 0) | 12 / 0 / 0 | 5 | 281 | 42 | 0.1 | 11,684 | 2,042 ms · timeout |
| .csv | 81 / 81 | 0 | 0 | Unavailable | 8 (4 / 0) | 19 / 0 / 0 | 5 | 298 | 34 | 1.3 | 11,900 | 2,043 ms · timeout |
| .html | 71 / 71 | 0 | 0 | Unavailable | 7 (4 / 0) | 24 / 0 / 0 | 5 | 256 | 27 | 2.3 | 11,620 | 2,043 ms · timeout |
| .rs | 75 / 75 | 0 | 0 | Unavailable | 7 (3 / 0) | 16 / 0 / 0 | 5 | 274 | 38 | 0.1 | 11,784 | 2,048 ms · timeout |
| Folder | 66 / 66 | 0 | 0 | Unavailable | 6 (1 / 0) | 27 / 0 / 0 | 5 | 760 | 56 | 0.1 | 13,556 | 2,042 ms · timeout |
| Drive root | 39 / 39 | 0 | 0 | 0 | 3 (0 / 0) | 3 / 0 / 0 | 3 | 253 | 23 | 0.0 | 9,080 | 298 ms · tree |
| 3 × .jpg | 68 / 68 | 0 | 0 | Unavailable | 6 (3 / 0) | 20 / 0 / 0 | 5 | 314 | 62 | 1.1 | 12,196 | 2,042 ms · timeout |

- **Single selections.** 1,451 of 1,451 entries readable, zero owner-drawn, 65 of 136 submenus
  changed item count on initialization. All 415 initial bitmap reads succeeded and three
  exported icons were visually checked. The initial alpha classification was a heuristic.
  The reviewed reader requires every scan line from `GetDIBits`. Values above alpha indicate
  straight alpha, and ambiguous 32-bit pixels keep their original channels.
  [GetDIBits return value](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-getdibits)
- **Initial timing.** Fresh-helper builds were 282 ms median, 489 ms p90 and 760 ms max. Warm builds were
  35 ms median, 92 ms p90 and 747 ms max across 100 requests. Warm driver round trips were
  37/94/793 ms (median/p90/max). Helper startup was 23/26/37 ms. Submenu fills were 0.18/33/204 ms
  across 136 expansions.
- **Measured review first click.** Timed in the driver from before helper spawn through the
  decoded tree or reported failure. The drive root returned in **298 ms**, with a 271 ms
  helper build and a 29 ms warm round-trip median (five requests). The other **19 of 20**
  selections hit 2 s on the initial build, before any warm build or submenu expansion.
  Their measured time through failure was **2,043 ms median, 2,051 ms p90, 2,055 ms max**.
  This run has one successful latency sample and 19 deadline failures.
- **Memory.** Helper private bytes at Ready were 2,360 KiB median. The initial tree added
  11,884 KiB median (range 9,080–67,840 KiB). The largest increase was one JPEG, about 66 MiB.
  A later drive-root run measured 2,372 KiB immediately before building, and 11,564 KiB after.
- **Initial three-JPEG selection.** 68 of 68 entries readable, three of six submenus changed count on
  initialization, 20 bitmap reads. Same-parent selection worked.
- **Extended verbs.** 1,567 of 1,567 readable and 70 of 141 submenus changed count on
  initialization, with zero errors. Fresh median 319 ms, warm median 41 ms. Tested via
  `CMF_EXTENDEDVERBS`, with no physical key input.

**Classic menu comparison.** In the initial comparison the drive-root selection matched all
39 entries, their state and their order. In the review rerun a regular text file, a folder and a
three-JPEG selection all reached `QueryContextMenu` in the hidden Explorer view and timed out.
The ordinary helper also timed out on those selections. Parity for these types is unavailable.
Explorer's interactive **Show more options** has yet to be checked.

## Timeout attribution

- **Registration and history.** Google Drive's `drivefsext.dll` is registered under `*` and
  `Directory`, with no registration under `Drive`. An earlier Shell automation read logged
  repeated 30 s waits from Google's `ctxmenu.cc`. Separately, the earlier hidden-view text
  probe stayed in `QueryContextMenu` at a 35 s diagnostic deadline. Each ordinary selection used a fresh
  helper, which rules out helper reuse. The independent reviewer's rerun did not reproduce
  the wait and reported builds of 85 ms for text, 94 ms for JPEG and 142 ms for the drive root.
- **Isolated reproduction.** Instantiating only the registered Google Drive COM class with a
  real Shell selection reached `QueryContextMenu` and hit 2 s in three fresh text trials and
  one fresh folder trial. The read-only probe used `IShellExtInit` via
  `--helper-arg --handler-clsid --helper-arg '{EE15C2BD-CECB-49F8-A113-CA1BFC528F5B}'`.
  [Shell extension initialization](https://learn.microsoft.com/en-us/windows/win32/shell/int-shell-exts)
- **Aggregate confirmation.** A local `StackWalk64` of S4's own helper STA at about 1.45 s
  found the same chain of `drivefsext.dll` frames directly below the Windows wait, starting at
  module offset `0x557F74`, in the
  ordinary, hidden Explorer-view and isolated text probes. The ordinary and hidden-view
  stacks reached that chain through `shell32.dll`. This identifies the blocking extension in
  the captured text-file stalls. The reason Google Drive was waiting, and whether every
  timed-out sample followed that stack, remain open. No extension was disabled or unregistered.
  [StackWalk64](https://learn.microsoft.com/windows/win32/api/dbghelp/nf-dbghelp-stackwalk64)

## Invoke by ID and recovery

The initial run used a window check based on the names and process IDs of the disposable test
fixtures. The Open result below predates the new text-only Open guard.

| Entry | Where | Observed | After helper exit |
|---|---|---|---|
| Open (`open`) | Top level on a purpose-built executable | Returned in 14 ms. The harmless test process started and later exited normally. | Test process survived. It had no window. |
| Properties (`properties`) | Top level on a text fixture | Returned in 1 ms. The property sheet and its owner belonged to the helper PID. | The dialog disappeared when the helper exited. |
| Compressed (zipped) folder | Send to | Not run. | — |
| Test archive (`SevenZipZSTest`) | 7-Zip ZS submenu on a ZIP fixture | Returned in 32 ms. The helper launched `7zG`, and the archive hash stayed identical. | The result window survived. I closed the window created by S4. |

| Hook | Fault observed | Old helper gone | Replacement ready | Next build round trip |
|---|---|---|---:|---:|
| Stall after query | Deadline fired at 2,000 ms. Kill took 12 ms. | Yes | 24 ms | 353 ms |
| Abort after query | Detected in 466 ms from request (`0xC0000409`). | Yes | 26 ms | 293 ms |

After the pipe changes, the drive-root recovery rerun killed the stalled helper at 2,002 ms
and detected the injected abort in 358 ms. Both old processes exited. The replacements were
ready in 21/22 ms and the subsequent builds returned in 224/246 ms round trip.

No installed extension was observed to crash. 7-Zip ZS returned `E_NOTIMPL` to initialization
on cascades that already contained readable entries. The stall and crash in the table came
from S4's hooks.

## Native popup (owner check)

**Owner's run, 2026-12-13, about 04:08–04:15.** With Google Drive for desktop running, the popup
never appeared: the stand-in's title went to "S4 — Windows menu unavailable · R to restart", so
the 2 s build deadline fired on the fixture, as in the sweeps. With Google Drive quit from its tray
icon, the native menu appeared and worked. The owner's report, in his words: "without gdrive,
right click works" and "fine I guess?". He did not confirm the items one by one, and arrow-key
navigation in particular was not confirmed. The table below therefore stays "Pending" per item.
Nothing was invoked (the popup commands omit `--invoke`).

**Finding:** on this PC, Google Drive's shell extension is what blocks the shell's context menu;
with it out of the way, the helper-hosted native fallback is usable. This supports proposal 6 in
`docs/spikes/README.md` (show mdfile's own commands at once, add the shell's when they arrive).

| Check | Helper's own window | Helper window owned by main |
|---|---|---|
| Popup takes the keyboard | Pending | Pending |
| Arrows, mnemonics, Right/Left, Enter, Esc | Pending | Pending |
| Click outside and Alt+Tab dismissal | Pending | Pending |
| Main window activation afterwards | Pending | Pending |
| Send to, Open with, 7-Zip and any owner-drawn items | Pending | Pending |
| K while open, then popup closed and window usable | Pending | Pending |
| S stalled build, 2 s kill while main window stays draggable | Pending | Pending |

From the repository root in PowerShell, run the two modes one at a time.
If the Google Drive handler stalls on the fixture, record the unavailable state and try the
interaction checks after the handler is responsive again.

```powershell
$driver = '.\spikes\s4-menu\target\release\driver.exe'
$test = & $driver fixture
if ($LASTEXITCODE -ne 0) { throw 'S4 fixture creation failed' }
& $driver popup $test
& $driver popup --foreign-owner $test
```

In each window, open the popup by right-click, Shift+F10 and the Menu key. Check immediate arrow
and mnemonic handling, Right/Left through submenus, Enter and Esc. Reopen for click-outside and
Alt+Tab dismissal. Check which window becomes active in the log. Try K with the popup open. If
the popup takes K as a mnemonic, schedule a kill of that run's logged helper PID from a
second PowerShell window, then reopen the popup before the timer expires.

```powershell
$s4HelperPid = [int](Read-Host 'Helper PID from this S4 run')
Start-Job -ArgumentList $s4HelperPid -ScriptBlock { param($id) Start-Sleep -Seconds 8; Stop-Process -Id $id }
```

Press R to restart. With the popup closed, press S and drag the main window until the 2 s kill
is logged and **Windows menu unavailable** appears in the title. Close that stand-in before
starting the next mode. Enter only reports the selection in both runs. Close both stand-ins
before removing the fixture.

```powershell
$fixtureDir = Split-Path -LiteralPath $test
Remove-Item -LiteralPath $test,(Join-Path $fixtureDir '.s4-fixture')
Remove-Item -LiteralPath $fixtureDir
```

## Open questions and PLAN proposals

1. **Packaged commands.** Microsoft.WindowsTerminal was installed. **Open in Terminal** appeared on
   the folder and shortcut in the normal `IContextMenu` results. The Windows 11 short menu's
   full command set was outside the run.
2. **Owner-drawn attribution.** The normal and extended baseline had zero cases. Whether
   `GCS_HELPTEXTW`, the canonical verb, or registry data identifies the owning program remains
   open.
3. **Root initialization.** The drive-root tree was unchanged in a same-handle comparison.
   `IContextMenu3` returned `E_FAIL` for that root message. The other 19 same-handle attempts
   timed out before returning a tree. An earlier cross-process run showed differences, mostly in
   Send to, and could not isolate a root-initialization effect from live handler variation.
4. **2 s deadline.** No read in the initial normal or extended sweep hit it. In the later
   ordinary control, only the drive root returned a tree. A longer diagnostic wait did not
   recover the hidden view's text menu. The watchdog worked under injection. A disk-cold first
   build and an offline-share selection were outside the run.
5. **Command windows.** Properties needs the helper process to stay alive. Its dialog was visible
   to top-level window enumeration by PID. 7-Zip used an independent process. Use the actual
   window lifetime to gate helper shutdown or recycling, and validate that policy with more
   handlers in M5.

**Proposals for §7/F7 and M5.** Report measured successful first clicks and deadline failures
alongside warm latency. Show mdfile's own commands immediately while the helper builds Windows
commands. Append a timely reply without moving the active item. On a stalled third-party
handler, keep the built-in menu usable and offer **Windows commands unavailable · Retry**.
When a late result arrives for a closed menu, discard it. When a submenu times out and the
helper is killed, keep the built-in commands and disable shell commands whose IDs belonged to
that helper. Use the 2 s watchdog before native tracking as well.

Add repeated runs with real installed extensions and finish the classic and fallback checks
before F7 acceptance. Measure helper memory after a menu and during reuse, given the JPEG
outlier, and tie recycling and idle exit to command-window lifetime. Gate program-specific
owner-drawn labels on verified attribution and keep the generic native fallback available.
