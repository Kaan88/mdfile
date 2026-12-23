# mdfile: working notes for agents

A file manager to replace Windows Explorer, built on markdown-shared-rs. **Status (2026-12-23):
M0, M1 and most of M2 are in `main`: tabs with lazy restore, Details, Grid and the status-bar view
buttons (#35), the command palette (#43, [contract](docs/M2-PALETTE.md)), the live Tree view (#44,
[how it works](docs/M2-TREE.md)) and Grid thumbnails for local folders (#45,
[reader](docs/M2-THUMB-READER.md), [controller](docs/M2-THUMB-CACHE.md)). CI runs `test.ps1` on
every push. Still open in M2: the sidebar's folder tree, the key editor, and rename and new folder,
which wait for the operation engine. Toolkit pin `480d3c9b` (#46); the M1 measurements used earlier
pins. See [M1 measurements](docs/measurements/m1.md) for the startup misses and the outstanding cold
boots.
For `test.ps1` use a temporary profile/settings,
`MDFILE_NO_STATE=1`, `MDFILE_SKIP_NET_TESTS=1`, `MDFILE_SKIP_DISCOVERY=1`, Cargo offline.
See README for the preview.**

**M3 (file operations), 2026-12-23:** the engine is `crates/mdfile-core/src/ops/`: plan, journalled
run, undo and crash recovery (`Engine::resume`), every disk call behind the `Fs` trait, proven on
`FakeFs` by failing and crashing every call in turn. The real Windows implementation is
`crates/mdfile-win/src/ops/` (`WinFs`), run against the same sweep driver through `FaultFs`. The
engine is **not wired to the window yet**. Rules that cost real bugs: links and placeholder folders
are never walked into; a directory listing cannot report alternate streams, so ask `stat` before a
destination that cannot hold them; a verified move also compares attributes and modified time before
its source may go; a source goes only while its flushed copy is held and still the verified one,
whatever an old journal permits; a recorded identity says who began a file, not who worked in it
since; identical content does not make a file ours; describe a copy (`stat`) before hashing it, never
after; a journal that was resumed or undone is marked and never offered again, and one that never took over from the older journal it continues stays dead; a file that answers at the original's path may be the copy itself behind a junction (`same_file`); a plain copy reports every attribute or date it lost; journal records number the steps that run, after skipped ones are taken out; removing
something from a folder moves the folder's date; when unsure who owns a file, keep it and report
it. FAT rejects `FileAttributeTagInfo`, so read attributes from
`FileBasicInfo`. FAT32 and exFAT give files no identity: copies work there, moves away from them are refused.
Tests that need a second or a FAT volume use `MDFILE_TEST_SECOND_VOLUME` and
`MDFILE_TEST_FAT_VOLUME` (a folder on each); CI makes both (`.github/ci/test-volumes.ps1`).
Replace (`ops/replace.rs`): the new file waits under `~mdfile-*.tmp`, the old one is renamed to
`name (replaced xxxxxx).ext`, the new one takes the name, and backups go to the bin at the job's end
(where there is none they stay and are reported, `Outcome::backups`). `Record::Moving` is flushed
before each of those renames, and the renames themselves write through (`rename_durably`). A name
taken since the plan is never replaced. Delete to the Recycle Bin: [how](docs/M3-RECYCLE.md). Cut and
copy of files, and two panes in one tab: [clipboard and split](docs/M3-CLIPBOARD-SPLIT.md), also for
how the panes share `MdfileApp`'s fields.
Open findings, owner questions and the next steps are in [HANDOFF.md](HANDOFF.md).
Still open: the queue, permanent delete, paste and "to other pane", wiring the engine and the bin, and real
SMB/USB/power-loss acceptance (PLAN §9, M3 tasks 4-9).

## Read first

1. `docs/BRIEF.md`: the owner's decisions. They win over everything else, the plan included.
2. `docs/PLAN.md`: the plan the build starts from. §9 holds the milestones and the spikes S1–S8,
   and §10 the owner's answers (none are open).
3. As needed: `docs/research/COMPARISON.md` (why each disputed choice went the way it did), the
   two research reports, and the mockups (`docs/mockups/index.html`, opened locally in a browser).
4. For a spike: its result page in `docs/spikes/` and its `README.md` in `spikes/<sN-name>/`. Both
   are on `m0-windows` (which merges every spike branch) until it is merged into `main`.

## Where things stand

| M1 task | On this branch | Next |
|---|---|---|
| 1–4, 9 | Workspace and window, parser, pane listing, streaming and network protections | Carry the common toolkit pin forward as the remaining toolkit changes merge |
| 5 | Compact scans and views, lazy remaps, native watch invalidation and compact local reconciliation | Task 14: measure Details in the real window. |
| 6 | `crates/mdfile/src/details/` renders the active pane. Tab moves between rows and header, Left/Right chooses a header, Shift+Left/Right sizes it, Enter sorts. Double-click an edge to reset. | Task 14: measure in the real window. |
| 7 | Folder activation, initial directory, navigation buttons, shortcuts and per-pane history with selection and scroll. | Sidebar destinations use `navigate`. |
| 8 | PathBar (#395), asynchronous folder menus/completion and typed destinations. | Uses task 10 mapped-drive classification. |
| 10–11 | F4 drive feed, known-folder pins, Ctrl+B, collapse state, shared classification, accessible actions. | [Sidebar handoff and render checks](docs/M1-SIDEBAR.md). Details starts after the width returned by `Sidebar::layout`. |
| 12 | `icons.rs` supplies cached drawn icons to Details. `mdfile_win::open::OpenController` dispatches one local file at a time on a worker. | M5 embedded/system pixels. |
| 13 | Window placement, committed folder and installed sort. | [Session contract](docs/M1-SESSION.md). |
| 14 | [Folder pages and mockup 17](docs/measurements/m1-pages.md). `app/pages.rs` shares `InputHost` with Details. | [Measurement protocol](docs/measurements/m1-harness.md); five accepted cold boots per size. |

Page barriers keep unpainted rows inert while preserving live same-generation
IME notifications. Page scrolling is not a focus transfer. A retired drive
waits for explicit reopening. On close, cancel recovery and file preflight
before waiting for persistence; both workers recheck before final dispatch.

Task 12: the app uses `OpenController::system()` in production. App unit tests start
disabled and inject a fake dispatcher. Only live, plain Enter on the sole selected
cursor or a matching double-click can supply `InputEffect::file`. Replay drops file
intents. `activate_file` rechecks focus, overlays and committed identity; `Msg::FileOpen`
polls independently of listing progress. Immediate and worker errors appear in the
status line. No retries. `route_event` and `route_message` run against a headless
`InputHost` in the routing regressions. The shared dispatcher rejects hidden and stale
accessibility actions before routing. Details consumes composition Enter before
replay and clears preedit on commit, cancellation, blur or travel. On Windows,
`ImeEnabled` means `WM_IME_STARTCOMPOSITION` (winit 0.30.13); elsewhere wait for
preedit, since enabling IME alone can mean permission. Scale and pointer capture
loss cancel gestures while retaining history, keyboard work and composition. No real file
associations exercised in verification.
Drive publication invalidates admitted opens by letter, even before the host wake.
The worker checks the token just before `ShellExecuteExW` and preflights each component,
rejecting reparse points, offline and recall hints. Path checks cannot prevent concurrent
replacement between queries or during shell resolution, or control shortcut targets.
Tests use fake final dispatch and local fixtures. The toolkit already supplies `glyph::TREE_VIEW`.

The earlier `m1/11-join` comparison used generic icons. `docs/M1-SIDEBAR.md`
records the six refreshed joined renders with task 12 drawn icons and the
same cached mockup references.

M5: keep the drawn lookup allocation-free on cache hits. Supply lazy exact file identity
only for visible embedded-icon candidates (OS path plus modified time); key association
icons by extension, both with size and scale. On helper completion invalidate the affected
rows/grid cells, discarding stale identities; invalidate on file or association changes.
Until then programs, `.ico` and shortcuts use kit.js's original drawn OWN fallbacks.

Task 6 fixture: set `MDFILE_DETAILS_SPECIMEN` to an absolute scratch PNG path and run
`cargo test --locked -p mdfile look_a_fixture_and_real_hit_boxes`. The test uses a real
23-entry temporary folder, mockup 03's row states and the production Painter at 1280×800
logical px in light and dark at 100%, 125% and 150%. It checks Look A geometry, numeric
alignment and pixel colours, excluding sidebar, chrome and the fixture file dates. The
other five PNGs add a theme and scale suffix. Widths use a separate atomic `details.ini`
in the app data directory after first frame; tests inject a temporary path. Task 13 can
fold these into settings. **Type sorting disabled:** F1 Kind distinguishes file/folder,
not the displayed extension labels. Enable once the listing can sort by those off-thread.
Status byte totals are limited to selections of up to 64 files without folders until a background aggregate is
available. The vertical scrollbar overlays rows. Overflowing columns scroll horizontally.

`poll_listing` holds further view installs during large selection remaps, marquee gestures
and restarted type searches. `ListingWake` retains missed wakes until a poll. A single lazy
worker processes a bounded FIFO (eight queued jobs) and an independent one-result
channel per job. Before departure, the active pane completes any pending remap and
replays completed modifier gestures. Cancelled or replaced receivers cannot install late results.
The Details timer also advances bounded type-to-jump slices. `accessible.rs` creates
nodes for the viewport and off-screen cursor; avoid `a11y::list` here (all rows).
Deferred gestures claim selection only when executed. Only a successful row
takeover in the current focus epoch can authorize later queued folder Enter;
this carries across type-search ticks. Never authorize an earlier Enter or
replay file activation. Disabled drive rows are not keyboard focus stops.

2026-12-15, task 12: compared all six renders to headless Chrome `03-details.html?thumb=1&look=a`
on Windows. The header rule, row fills, size right edge and status rule align. At 1×,
selection is `#dce7f6` and starts at x=244/y=340 for row 8. Differences: toolkit text
rasterization and proportional digits, device-pixel focus outline at fractional scales,
dimmed Type heading, and the natural order of `mdfile.ico`, the zip
and shortcut versus the hand-authored order. Excluding the dates and those three
rows, exact pixel agreement in the Details pane and left 320 px of status was:

| `cd17c64e` | 100% | 125% | 150% |
|---|---:|---:|---:|
| Light | 95.905% | 96.179% | 96.487% |
| Dark | 95.991% | 96.213% | 96.528% |

Compared individual 16 logical px crops by family, matching the archive by name and
rounding half-device-pixel positions up. Mean absolute RGB channel differences on a
0–255 scale: folder 0.10–0.55; blank, Markdown, code, image, sheet and archive
1.42–4.11 (mainly antialiasing). The `.ico` and shortcut differ intentionally:
mockup 03 substitutes sample embedded artwork for those two.

Sidebar, title/address chrome and status controls aren't in this fixture. Task 7 adds
the four production navigation buttons (Back enabled, Forward disabled) at x=8/46/84/122,
y=45.5, 36×32 logical px, with the address starting at x=164. Compared to fresh disposable
Chrome captures, the x=[8,158), y=[45,78) strip matches exactly at 95.818/96.606/97.107%
light and 95.879/96.669/96.889% dark (100/125/150%). The three arrows match 1× ink
bounds; the reload curve differs by a pixel vertically. This compares Painter output,
not a captured live window or an interactive mouse/IME run.
Reproduce in PowerShell with Pillow and NumPy (omit `--chrome` to reuse references):

```powershell
$out = New-Item -ItemType Directory -Force target/details-review
$env:MDFILE_DETAILS_SPECIMEN = Join-Path $out.FullName details.png
cargo test --locked -p mdfile --bin mdfile look_a_fixture_and_real_hit_boxes
python tools/compare_details.py --specimen $env:MDFILE_DETAILS_SPECIMEN --references $out.FullName --chrome "C:\Program Files\Google\Chrome\Application\chrome.exe"
```

Task 7: the first presented frame starts the initial listing (unless exiting). A positional
OS path resolves lexically after presentation; the current `FolderPath` model requires
Unicode, so unrepresentable input is reported rather than silently redirected.
`navigation.rs` keeps 64 visits. Queued travel resolves the visit's original generation
at execution, discarding evicted or truncated targets. `begin_navigation` captures before resetting Details.
`poll_listing` resolves matching Ready and Disconnected snapshots after update and
layout. Each pending generation records the incoming Details input revision. Newer
streamed input keeps its remapped selection and scroll at commit, superseding both
explicit targets and Back/Forward bookmarks. Otherwise explicit targets take
precedence over bookmarks. Up commits the parent before trying one
hidden view of the same scan. Newer Details input supersedes that reveal. An open
history menu keeps its visit IDs across commits. A failed visit keeps the prior stack for Back. Escape
restores the previous snapshot, or leaves the pane idle for explicit F5 recovery.
The 16 MiB per-pane bookmark budget covers selected names, offsets and runs, including
queued and in-flight payloads. Charge actual compact runs after remapping, independent
of folder size; copy more than 256 runs only on the worker. Eviction preserves visits and scroll anchors. Travel
waits asynchronously for queued edits and prior packing; only one packing job retains
a source snapshot. Enter requires the cursor to be the sole selected row. Details
activation carries the generation, native name and kind;
`schedule_details` handles folder travel only. History is a modal
menu for both ordinary input and AccessKit. Review tests use local temporary fixtures,
including simulated watch loss; physical mouse/IME and screen reader checks are open.

Listing API: use `PaneListing::row_count`, `row(i)` (borrowed `OsStr` and attributes)
and `path_at(i)` for visible rows only. Use `listing().row_of(path)` on committed rows.
`toggle_sort(column, now)`, `set_filter` and `set_show_hidden` request asynchronous views.
Schedule `next_deadline()` after requests and `poll(now)` on wakes and deadlines, including
while Ready. `displayed_view()` describes the visible rows; `view_pending()` and `view_error()`
report progress and failure. A scan finishes in its original view, then applies the latest request.
Use `ListingUpdate::provisional_remap` for streamed indices or `remaps` in order for committed
indices. `get` maps a single anchor. Move the remap and large selections to a worker for
`selection.remap(map.mapping())`, then discard the map; it holds both snapshots. Reject obsolete
worker results on selection or view changes, not just navigation. Renames invalidate the old path.

Background refresh pressure keeps the last rows and watch, retries at 100/200/400 ms, then
reports `refresh_error()` until the next successful scan. Local watches renew every 30 s
and refresh after replacement to cover changes missed by the retiring watch.
Remote watches reconcile once on activation; there is no periodic share read. Focus gain calls
`recover_remote(now)` and plain F5 calls `refresh_visible(now)` after PathBar handling. A lost
connection gets one recovery attempt after 30 s, subject to shared quarantine. Cancellation
restores that deadline and attempt state. A recovered watch must stay up for 30 s after
catch-up to earn a new attempt; the pane checks its age on disconnect or navigation. Task 10 can
also call `recover_remote` on an explicit reconnect from the volume feed; the current host
has no OS network-change event. Reschedule the pane deadline after either call.

Task 8 review notes: the app now shares `DriveMap` across address probes and listings.
Unresolved mappings use per-letter limits. Confirmed targets share the server's
UNC limits. `navigate_with_hidden` reveals a hidden target on the incoming generation while
retaining the previous view for up to 150 ms. Address fallback to search is still deferred.
At 1280×800, `breadcrumb::MENU_GAP` is fixed at 4 px, placing
the popup at y=82 (mockup 09: y=80). Use the toolkit placement for both paint and hit tests.

Every spike is throwaway code in `spikes/<sN-name>/` with a one-page result in `docs/spikes/`.
Each pins the toolkit by git to `745a07306ab5717c1e06f831bb4e309eddabc6df` (`745a073`) and builds
with cargo's defaults.

| Spike | State (Windows 11 26H2 on the owner's PC) | Next |
|---|---|---|
| S6 several windows | **Done.** Three windows on one winit loop, pixels read back; second `host::run` fails with `RecreationAttempt`; W1b toolkit L (4–5 wk) + mdfile M (~3 wk) | Nothing for M0 |
| S7 Recycle Bin and Quick access pins | **Done.** Both writers recycle and restore; bin and pin name sets equal before and after. Harness hardened after review, not re-run | Nothing for M0 (do not re-run against the owner's profile without asking) |
| S8 lean baseline | **Done (2026-12-14).** Desktop quiet warm: 1,000 entries list at 70.9 ms, 10.0 MiB, PLAN warm target 5/5; 100,000 list at 247.3 ms, 54.9 MiB; exe 3.2 MB; mdview 1.4.0 compared. Laptop (i7-6700HQ) Warm, AfterReboot (ten boots) and Flushed, five measured starts per size: all ten after-reboot first frames ≤ 300 ms, nine under 150 ms; laptop warm 1,000-entry target 1/5; 100,000-entry warm complete 674.4 ms worst | Thumbnail grid unmeasured (M2); streamed-row and complete-list targets measured in M1 (task 14); no valid desktop cold series |
| S4 merged menu | **Run and reviewed.** Google Drive's `drivefsext.dll` stalls 19 of 20 menus on this PC (stack walks); with Drive quit the native popup works (owner, 2026-12-13) | Optional owner checks: per-item keyboard, submenus, Enter/Esc, focus return. Leave Google Drive alone |
| S3 OLE drag and drop | **Owner-tested (2026-12-14).** Deferred and both patched builds pass drag-out with long holds; the ticks-off freeze is fixed, and the revised patch (recovery kept pending until a redraw) passed a live drag. Originals intact, copy only. One open toolkit note (full Win32 queue) in `docs/spikes/s3-ole.md` | Optional owner checks: drag-in for inline/patched, Ctrl/Shift/Alt effects, Esc cancel (interactive table in the result page) |
| S5 index service | **Done (run 3, 2026-12-14).** Warm replies ~31 ms (<50 ms), snapshot restart, replay, expired-cursor rebuild and self-removal pass; ~309 MB private commit per million names | Nothing for M0. After-reboot removal check clean (2026-12-14): SCM entry, folders and pending deletions all absent |
| S1 handler registry keys, S2 "show in folder" | **Done in a VM (2026-12-14),** linked clone of Inbound-Win11-Test@clean-off on this PC, since deleted. Win+E and the taskbar pin arrive identically (owner: both follow the new tab / new window setting, in BRIEF); Run box, Edge downloads and shortcuts arrive as `--open`; shell-window registration delivers the selected file from Edge, Firefox and VS Code. Some cells worker-reported; harness not for reuse | Proposals 13–15 in `docs/spikes/README.md` await the owner (fold into PLAN?) |

Every Windows run and fix was reviewed by a separate `gpt-6.2-sol` (high) before reaching the
owner. Results and the PLAN.md proposals: `docs/spikes/README.md`.

**Done on Linux (2026-12-12, branch `claude/project-thread-tg07lj`, commit `3717696`):** S8's
headless half, S5's portable half, S6 by reading the host, and S3 reading notes. That work was
done without knowing about the PRs below, so S3, S6 and S8 each have two pages for now; the
Windows run of each spike folds them into one. Results and the findings that bear on PLAN.md are
in `docs/spikes/README.md`.

**Integration branch `m0-windows` (local, 2026-12-13, owner's choice):** made from `3717696`,
then PRs #1–#9 merged in the order below (only `.gitignore` and this file conflicted). The
Windows runs happen here, not on the separate spike branches.

PRs #1–#9 are all merged into `m0-windows` (`#8→#6`, `#5/#6→#3`, `#7→#2`, then #1–#4, then #9).
`m0-windows` was pushed on 2026-12-14 and opened as PR #10 into `main` (owner's choice); once it is
merged, #1–#9 are redundant and the owner closes them.

**PLAN.md is updated from M0 (2026-12-14):** the owner approved folding all 12 proposals from
`docs/spikes/README.md` into PLAN.md (in PR #10). M1 is underway on the stacked branches above.

Any spike that fails changes PLAN.md before code depends on it.

## Windows handoff

Done on 2026-12-13: every spike's `cfg(windows)` code now compiles and has run on the owner's PC
(the compile fixes are listed in each result page). What is left for the owner is in the "Next"
column above; each step's details are in the spike's `README.md`. Record in each result page what
was run and what was not, with the Windows version and the display scale. Results stay on
`m0-windows`; the owner decides when it is committed, pushed or merged.

## Rules

- `ref/` holds read-only shallow clones for reference. It is gitignored, so recreate it if it's
  missing: `git clone --depth 1 https://github.com/Kaan88/<name> ref/<name>` for
  `markdown-shared-rs`, `sprawl` and `markdown-viewer-rs` (all public). For the toolkit, fetch
  and check out the pin: `git -C ref/markdown-shared-rs fetch --depth 400 origin main` then
  `git -C ref/markdown-shared-rs checkout 745a073`. Never edit, build or run cargo inside `ref/`.
- Product code pins toolkit `480d3c9b` (`main`, 2026-12-23); the spikes stay on `745a073`. Since that pin a
  restored window on Windows resizes from outside its left, right and bottom edges (toolkit #393); only the
  top 8 px (`window::EDGE`) is an in-client band, so edge scrollbars and the status bar should keep the
  pointer. Nobody has checked this on a real screen yet, nor moving between monitors of different scale.
  Read the toolkit's `docs/CHANGES.md` when moving the pin.
- CI (`.github/workflows/ci.yml`) runs `test.ps1` on a hosted Windows runner for every branch push;
  a pull request shows its branch's run. The run summary names the tests that did not run. A test
  that bails out because the machine lacks something must print a line starting `Skipping`.
- Cargo: use the defaults. Never set a custom target or build directory (the user's global
  CLAUDE.md explains why).
- How work was run so far: the owner's workers (`cc-fable` for research and design,
  `gpt-6.3-astra` as the independent second opinion), coordinated from the main session; in
  M0, Opus and Sonnet subagents, one branch and one pull request per spike, reviewed by the
  owner. Astra has the owner's GitHub sign-in: always tell it not to push or post.
- Subagents with their own worktrees: start them from the mdfile checkout, never from inside
  `ref/` (a worktree is made from the current directory's repository).
- Outputs stay local or in this private repo. Publish nothing elsewhere without asking.
- Commit only when asked; branch off `main` for code work. Open pull requests for the owner to
  review; never merge them.
- M0 on Windows (2026-12-13): the owner asked for `gpt-6.2-sol` workers at effort high to run the
  spikes, and `gpt-6.2-sol` at effort high to review them. Sol has the owner's GitHub sign-in:
  always tell it not to push, post or comment.
