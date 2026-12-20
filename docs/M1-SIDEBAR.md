# M1 task 11 — Pinned and Drives

Windows, 2026-12-15. Product pin `cd17c64e688f657828323b0e5916266d1f011577`.
Read the toolkit CHANGES delta from `4a1f32b4`: volumes, pane/chrome metrics,
file-manager glyphs and marquee/header APIs. The host starts with winit's drop target off.

## Integration

- `Sidebar::layout(window)` is the reserved rectangle. Use its right edge as the
  Details origin and the same rectangle for input. At 1280×800 it is `(0,84,240,690)`.
  Below 700 logical px wide, automatic hiding leaves the saved Ctrl+B choice intact.
  The address popup paints last. Tab/F6 enters or leaves the sidebar; arrows, Home,
  End and Page keys move focus; Enter/Space invokes. AccessKit exposes headings as
  expanders and rows as buttons with stable pin/letter IDs and scroll-into-view.
- `Places` holds the process feed, shared classifier, known-folder paths and storage.
  `Sidebar` owns the window's focus, pointer, geometry and scroll. After first present,
  a worker resolves the seven fixed aliases without verifying their destinations.
  Home goes to Profile pending M2. Clicks use `MdfileApp::navigate`; a click before
  resolution uses PathBar's asynchronous alias route. No history writes here.
- Under `%LOCALAPPDATA%\mdfile`, `volumes.ini` is the toolkit's bounded display-only
  cache. `sidebar.state` is six bytes: `1:` then `0` or `1` for hidden, Pinned closed,
  Drives closed, then LF. `Places::poll` consumes `SidebarStore::take`; these
  preferences stay independent of task 13's `settings.ini`.
  A drive-letter prefix can be mapped. No storage I/O runs before presentation.
  A separate worker reads both files and coalesces saves. The window can display
  defaults until restoration, and only untouched preferences are restored. A late
  cache cannot overwrite a live probe or seed a replaced drive. Exit waits at most
  150 ms for storage. Failed cache writes retain the snapshot for three retries
  (25/50/100 ms) unless newer rows supersede it. Exhausted or blocked writes may
  be lost. `MDFILE_NO_STATE=1`
  disables these files as well as session and Details settings. The isolated
  startup tests set `MDFILE_SKIP_DISCOVERY=1` to skip the real drive feed
  and known-folder resolver even when testing temporary state. Empty
  enumeration retains previous rows; re-enumeration backs
  off to 30 s. Local batch launch gets three retries (250/500/1000 ms).
- F4 fast enumeration gives kind and letter, **not** the UNC target. Only local
  drives get background metadata probes. Windows letters without a known local
  classification use the shared per-letter remote budget. Confirmed UNC identities
  would share the direct server key; automatic discovery does not obtain them.
  Consequently two unresolved letters can represent one server. F4's detached
  deadline probes cannot own the network permit until OS exit, so a click uses the
  normal admitted listing only. No separate remote capacity fetch.
- Only an explicit network `Arrived` for the current letter still present as remote
  starts a fresh read. The pane applies quarantine and its existing deadlines.
  Generic changes, UNC-only shell notifications and free-space updates do not prove a
  reconnect. Real hotplug, remapping, UIA clients and redirected shares need owner checks.
- Topology changes publish before re-enumeration. The host installs unresolved
  classifications and cancels drive presses even when enumeration fails. Only display
  rows survive. Quarantine uses a generation per unresolved letter; address, read
  and watch outcomes use admission identities. A replacement shares the letter's
  permit lane with outstanding workers, and the process-wide cap still applies.
  Only the newest timed-out generation per letter retains a quarantine epoch.

## Navigation and selection handoff

Drain the published feed before input, timer work and worker replies, and recheck
before dispatch. The drive wake can be queued behind an address wake. Retire
`queued_visit` by **destination** root (including a pending file reveal), independently
of the active pane. Preserve the destination's generation through any additional
queue; never replay its selection, hidden flag or history entry on another mapping.
Sibling menus, completions and Retry also retain that dependency after delivery.
An unresolved shell alias may redirect anywhere, so any topology change cancels it.

A confirmed GUID conflict or kind change in a probe retires the old root just like
a watcher replacement. First metadata enrichment does not. Rootless network events
invalidate remote and unknown rows; unmatched UNC events spare proven other mappings.
Without live enumeration, or without a root or network hint, assume all possible
affected drives. Retained uncertain drive rows are disabled. Ambiguous notifications
can interrupt work but never authorize reopening. `DriveChanged` failures wait for
explicit F5/navigation or a confirmed matching network arrival, even across focus gain.

After `Places::poll_drives` installs a `DriveUpdate`, pass it to `PaneListing::drives_changed`
in each pane before polling workers. This includes panes navigating to another
drive: cancel must never restore a previous snapshot of a retired mapping. A true
return retires the target's selection, pending reveal, scroll anchors and outstanding
remaps; reschedule the pane deadline. Replacement starts a new generation without
reusing rows. Removal or ambiguous change waits for explicit recovery. A matching
network arrival can be coalesced with invalidation or delivered separately.

The host independently checks replacement on back/forward
entries and pending navigation rollback records, even if `drives_changed` returned
false. Invalidate saved selection, focus, scroll and view-worker results on matching
entries. A path can be reopened as a new visit; matching drive letters or filenames
do not establish identity. Do not add a history entry for automatic recovery.

## Details join contract

Route keyboard events to one active region. F6/Shift+F6 cycles regions in either
direction, including out of an editor. Tab/Shift+Tab must first honor editor
completion and Details header traversal; enter the sidebar only at the boundary
(reverse entry reveals the last shown item). Use `Sidebar::has_focus()` to choose
the tree focus, never the breadcrumb's fallback node. Sidebar focus/click from
AccessKit and traversal cancel editor work, preedit and host IME composition.
ScrollIntoView alone does not take focus. A press outside clears and redraws the
previous region. Scale and capture loss cancel gestures, not keyboard focus.

Use `Sidebar::captures_pointer()` before routing pointer motion and left release;
only the capture owner handles the drag, even across region boundaries. Clear
capture on both invalidation and rediscovery, geometry changes, keyboard/AccessKit
takeover, hiding, lost press or scale change. Otherwise hit-test
overlays before the underlying pane. Recompute `Sidebar::layout` before input and
paint: width jumps from zero at 699 to 240 at 700 when enabled. Re-layout Details
headers, rows, clipping, accessible bounds and scrollbars together after that
transition, Ctrl+B or deferred restoration.

Joined on `m1/browse-sidebar`: `MdfileApp::layout_content` applies one live reservation
before events, accessibility and paint. Tab order is address → sidebar → rows →
header; F6 treats rows/header as one stop. Reverse traversal skips hidden stops.
`retire_drives` independently retires visits and queued destinations before pane
recovery. Explicit history travel can reuse the path, never its retired bookmark,
rollback rights or hidden state.

Production and headless tests use the same `InputHost` event and message routes.
The sidebar and address editor own their keyboard and IME events, including
Windows `ImeEnabled`. History stays modal across scale and lost pointer presses.
The host drains published drive updates again before file admission and after
listing poll, before committing history or session recovery. A retired
target loses its pending session recovery, activation and selection remap;
the last persisted visit survives until a fresh commit. History and session
commit before an incoming streamed selection can override the automatic target.

A failed reopen of a retired current visit stays at its committed history index;
Back and Forward are relative to that index. An uncommitted failure instead offers
Back to the prior commit. Geometry changes discard queued pointer coordinates,
including completed gestures awaiting a remap. Retain the original keyboard
region during replay and restore the traversal target afterward.

**Address routing and toolkit limits (`cd17c64e`).** Attach the PathBar popup and
owner together for modal chevron, overflow and edit menus. Completion stays
non-modal, with accessible focus in the field. Active preedit gets Tab first;
otherwise plain Tab accepts a completion, Shift+Tab traverses and F6 leaves editing.
The toolkit exposes no separate chevron focus stop, arbitrary popup-row focus
setter or direct command to expand a field's completions. Suppress those unsupported
actions in the app tree. Segments and overflow support Focus without activation;
chevrons and overflow support Expand/Collapse. No toolkit change is required.
When integrating dispatcher changes, preserve these priorities and run the
`app::navigation_tests` popup, traversal, IME and held-press regressions.

**InputHost join (`cb38aaf` merged in `690c210`).** `route_event` consumes
rejected actions before any control or window fallback. The host checks
`Cx::accessibility_accepts` in production and finalized `Tree::accepts` in tests.
The live modal check also protects the interval before the new tree is published.
Tests cover hidden controls and requests for dismissed menus. Traversal immediately
clears IME focus. On Windows the editor owns Enter and plain Tab from `ImeEnabled`,
including before first preedit; F6 still leaves the editor. A focus-only traversal
during loading retains the incoming bookmark or file selection and chosen region.

Pressed destinations own keyboard input before release. Changes to drive rows
keep focus by letter or fall back to the Drives heading for a retired letter.
Reconciliation reveals that focus. A cached drive press focuses the heading
without arming a release. Late preferences retain unrelated focus and move
collapsed rows to their heading. When retirement dismisses history or layout
hides a focused sidebar, Enter cannot activate the exposed selection
until fresh Details input, traversal back to Details or navigation.
On Back the focused column takes precedence over a saved horizontal offset
that would otherwise scroll the header out of the accessibility tree's viewport.

File admission binds a cancellation flag to the original drive. Publication
invalidates it before the host wake; the host also retires matching opens after
travel. The worker checks again immediately before shell dispatch. This does
not pin the underlying file: unreported swaps, same-volume path replacement,
changes after the final check and shell resolution remain races. An already
dispatched association cannot be recalled. Tests pause a fake handoff and
replace a temporary file; they never invoke a real association.

## Look A comparison

Chrome headless, actual `docs/mockups/03-details.html?thumb=1&look=a&icons=own&theme=light`
with `.win` set to each theme. CDP viewport 1280×800, device scale 1, 1.25 and 1.5;
PNG sizes 1280×800, 1600×1000, 1920×1200. The same DOM rectangle above was measured
at every scale. First pin y=115, pitch 29, Drives y=318, drive rows y=347/390/433,
icons x=18, text and 118×3 meters x=42, free text x=168. The fixture selects Videos.

Compared the production sidebar painter on a headless bitmap with the browser PNG,
without resampling. Full crop x=[0,240), y=[84,476) covers both sections. Matching
crop omits y=[260,318): mockup Projects/mdfile vs first-run Music/Videos. Multiply
edges by scale and round to nearest even. MAE is mean absolute RGB channel difference
out of 255. Exact counts pixels with all channels equal. The lower mockup sections
(Network, Recent, Folders) are outside those two sidebar crops.

| Theme | Scale | Full MAE | Full exact | Matching MAE | Matching exact |
|---|---:|---:|---:|---:|---:|
| Light | 100% | 1.529 | 93.91% | 0.855 | 94.10% |
| Light | 125% | 2.965 | 93.13% | 2.545 | 93.57% |
| Light | 150% | 1.703 | 94.20% | 1.015 | 94.71% |
| Dark | 100% | 1.550 | 93.88% | 0.917 | 94.08% |
| Dark | 125% | 2.701 | 93.08% | 2.270 | 93.52% |
| Dark | 150% | 1.635 | 94.16% | 0.972 | 94.67% |

Joined comparison: `app::navigation_tests::joined_look_a` runs the production
`draw_content` pass using the Details specimen, injected drive metadata and a
fixture pin for the selected project. The same six browser captures were reused
after checking the mockup sources were identical. Details is x=[240,1280),
y=[84,774); joined is x=[0,1280), y=[84,800), **including** status and all
sidebar differences. Neither crop includes the title or command bar. Real fixture
timestamps, sizes and status text differ; metrics may vary by run. The historical
`m1/11-join` measurements used generic icons. The table below is the refreshed
`m1/browse-sidebar` run with task 12 drawn icons (`run-PyVFtU`), using the six
cached `run-nrdqFb` references. Both sidebar crops reproduced the values above.

| Theme | Scale | Details MAE | Details exact | Joined MAE | Joined exact |
|---|---:|---:|---:|---:|---:|
| Light | 100% | 2.746 | 93.73% | 2.738 | 93.33% |
| Light | 125% | 2.920 | 93.89% | 3.017 | 93.22% |
| Light | 150% | 2.798 | 94.40% | 2.812 | 93.81% |
| Dark | 100% | 2.489 | 93.78% | 2.610 | 93.36% |
| Dark | 125% | 2.600 | 93.87% | 2.798 | 93.20% |
| Dark | 150% | 2.493 | 94.40% | 2.619 | 93.80% |

Remaining differences include glyph antialiasing, free-space rounding and fractional
pixel snapping, especially a one-device-pixel baseline difference on some 125% rows.
This checks the renderer, not live monitor DPI transitions or a native window capture.

Run `node docs/sidebar-compare.mjs` at the checkout root (Node 20+, Chrome, Python
with Pillow and NumPy; override the Chrome executable with `CHROME`). The script
renders the fixture, captures the local mockup in a disposable profile with HTTP(S)
blocked, prints both metrics and writes reference, app and paired crops under
`target/sidebar-comparison/run-*/`. Each invocation verifies six new images before
opening Chrome, so a zero-match test run cannot reuse an old fixture. Set
`MDFILE_MOCKUP_REFS` to a directory of `ref-{light,dark}-{100,125,150}.png`
captures to compare without launching a browser.

Run `test.ps1` with `MDFILE_NO_STATE=1` and `MDFILE_SKIP_NET_TESTS=1`. The default
gate uses fake operations for timeouts/remaps. The earlier 2399fef run inadvertently
ran the existing SMB test for 15 s; it is now `#[ignore]`. Manual Windows opt-in only,
with permission for a real network attempt and `MDFILE_SKIP_NET_TESTS` unset:
`cargo test --locked -p mdfile-win --test net_blackhole -- --ignored --exact blackhole::blackhole_share_never_blocks_ui_thread_over_16ms`.
