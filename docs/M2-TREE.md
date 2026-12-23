# M2 Tree: live view

Tree is the third view beside Details and Grid: a folder opens in place, with
the columns, selection and sorting of Details. The status bar has a third
button, and Ctrl+Shift+3 selects Tree with the file list focused (also `#`, `£`
and `^`, the characters that Shift+3 gives on US, UK and Turkish layouts). The
host reports characters, not keys, so on a US layout Ctrl+Shift+6 (`^`) selects
Tree as well. Nothing else uses it.
A restored session tab saved as Tree opens as a live Tree.

## What it does

- A click on the chevron opens or closes a folder and chooses no row. The hit
  area is the chevron's column, the whole row high. Right opens a folder, then
  steps into it. Left closes it, then goes to the parent row. Closing a folder
  that held the whole selection selects the folder.
- A folder being read shows one `Loading…` row. A failure shows its message.
  Neither row can be selected, and the arrow keys step over them. Close and open
  the folder, or press F5, to try again.
- Enter, a double click and Ctrl+Enter act on the row's own folder. A file in
  an open folder is checked against that folder's current listing first.
- Typing jumps to any visible row. Sorting applies inside each folder.
- The status bar counts the folder's own items and then the ones shown inside
  open folders: `4 items (3 more shown inside 2 open folders)`.
- Open folders are remembered per folder, for 64 folders, until the window
  closes. They come back with Back, a tab switch, an evicted tab and a change of
  view. Closing a folder keeps what was open below it. A folder that was deleted
  or replaced by a link is forgotten. Up to 96 are remembered below one folder,
  the ones opened longest ago leave first. When more come back than may be open
  at once, the rest stay closed, are forgotten, and a notice says so once.

Links, junctions, mount points and online-only folders have no chevron and are
never read in place, also when asked for. `app/tree/validate.rs` decides.

## How it works

`app/tree.rs` runs the branches: one `PaneListing` per open folder, so reads,
watches, timeouts, quarantine and permits are those of any other listing. One
runtime per window serves the active tab. `app/tree/live.rs` hosts it. It keeps
the runtime in step with the active pane (`sync_tree`, after every listing,
input and remap step), polls it on `Msg::Tree` and the `tree` timer, and
reopens remembered folders as their parents arrive. Travel, another view,
another tab, a retired drive and closing cancel every branch at once. Late wakes
carry a scope and a branch number and are dropped.

`details/tree.rs` holds the rows. A `Frame` owns handles to the committed
snapshots and rebuilds the projection when asked. While a frame is installed,
every row index in Details is a projected row; without one it is a row of the
pane's own listing. A new frame moves selection, cursor and scroll by native
path, on the Details worker above 256 selected rows. It waits while Details
still owns the old rows. A press on rows that moved but have not been painted is
ignored and disarms Enter. A rescan that leaves every name in its place moves
nothing: input goes on, and only a changed size, date or attribute asks for a
paint. Folders over 10,000 items are not compared and count as moved. When an
open folder fails or loses its connection, a
cursor inside it moves to the folder without selecting it, so Enter opens
nothing that nobody chose. A deleted file leaves no cursor, as in Details.

A tab or a Back bookmark stores nested rows by relative path. They return as
their folders load, unless the user has chosen another row or scrolled since.
Leaving again before that keeps the ones still missing, cursor included.
The top row is stored whether it is nested or not: a row of the folder itself
may only fit at the top once the open folders have their rows again.
Up to 256 selected rows are restored that way; above that, only the ones in the
folder itself.

Limits: 24 open folders and 16 levels per Tree, four local loads at a time. The
toolkit allows 64 folder watches in the whole process, and every local watch is
renewed each 30 s, with the old and the new one alive together. 24 folders use
48 at worst and leave 16 for the pane and other tabs. A local folder whose watch
could not be registered is read again every 30 s, and each time tries for a
watch once.

On a share the runtime starts every read of an open folder: the first one, the
catch-up after its watch starts, the reconnect, live changes and F5. The pane
only says that a read is due (`PaneListing::set_managed`, `read_due`,
`start_due_read`). `TreeRuntime::schedule` is the one place that starts them.
They go one at a time, first loads before the rest, because a server admits two
operations across the whole process and the pane, other tabs and address
completion need the other. A read that was cancelled, as when its folder is
closed, counts until its worker ends (`HeldReads`), because it still holds its
permit. A worker that has not ended after 15 s is no longer waited for. That is
kept per read, so it never frees the permit of a later one, and the time also
runs while another tab or view is in front.

While the pane has lost its connection its open folders wait, so the folder on
screen returns first and the open ones follow. They also let the pane finish a
read. When the pane reads again at once, because somebody keeps writing to the
share, one branch read goes beside each of its reads.

A full server is asked again every 200 ms: a first load gives up with an error
after 15 s, a later read keeps its turn and does not use up its one reconnect.
During quarantine nothing is read. A folder whose own read timed out shows its
message until F5. A folder that nobody has tried yet shows that the server
cannot be reached and is read once the quarantine is over, without any input.
A tab shown meanwhile keeps its saved cursor, selection and scroll until its
folders have answered. A folder that timed out or lost its connection has not. A share folder
without a watch is not polled. F5 and focus gain read it.

Accessibility: the list is a tree and rows are tree items with level, expanded
state and Expand/Collapse actions. Positions count all visible rows, as in
Details, because the Windows adapter reads the set size from the container.
`Loading…` and error rows are plain labels.

## Tests

`routing/tabs_live/tree.rs` drives the production router, painter, workers and
session store on temporary folders. `details/tree_live_tests.rs` covers rows in
every branch state, `app/tree/tests.rs` the runtime with fake readers, including a slow share with
a real root listing that is driven by wakes and deadlines alone. Two of
them need a drive letter and report a skip elsewhere: drive retirement, and
permits and quarantine on a drive classified as a share. No real share, UIA
client, physical mouse or IME was used.

On Linux three runtime tests cannot pass, because `C:\` and UNC paths have no
components there: drive retirement, ineligible names and the quarantined UNC
root.

Set `MDFILE_TREE_LIVE` to a PNG path and run
`cargo test --locked -p mdfile --bin mdfile chevron_toggles_in_place` for a
picture of the live view.

## Not done

- **Expand all and Collapse all** (PLAN 3.6). They belong to the palette.
- **Reveal in tree** (Ctrl+Shift+E) means the sidebar's folder tree.
- **Remembered open folders after a restart**, and the view remembered per
  folder (PLAN 2.1). The view belongs to the tab, as for Details and Grid.
- File operations on nested rows. Nothing in Tree writes to disk.

## Projection and Look A specimen

`mdfile_core::treelist::Projection` flattens borrowed, independently sorted
listings into entry spans and inline status rows. The 100,000-row collapsed
fixture uses one span; projection construction calls neither `entry` nor
`row_of` on the source. Expansion adds spans around the supplied folder
candidates. Loading and error markers have no entry identity.

The headless renderer uses the Details painter for rows, columns, selection
and hover. Tree names use a 16 px indent per depth, with a disclosure slot
for folders. Name-column painting clips to the visible padding box of the
Name cell inside the body viewport (matching CSS `overflow: hidden` with
`padding: 0 10px` on `.row>div`), while eliding entry and status text
against the inner content box and skipping drawing and shaping for invisible
Name cells. Tree hit rectangles and disclosure hit geometry intersect the
Name cell with the body's interactive band area so they never escape the
viewport or cover the vertical overlay scrollbar. Details paint and hit
behavior remain unchanged.

## Windows visual verification

The five Tree rendering tests (mockup 06 geometry and ink, inline failed
status and inert status rows, deep indent and hidden dimming, horizontal/
narrow/vertical viewport hit clipping and zero shaping on invisible Name
cells, and deep status clipping/elision), three Skin tests, and 38 Details
tests passed offline. Fresh disposable headless Chrome captures of mockup
06 and production Painter output at 1280 × 800 logical px matched as
follows:

| Theme | 100% | 125% | 150% |
|---|---:|---:|---:|
| Light | 96.789% | 97.118% | 97.426% |
| Dark | 96.842% | 97.138% | 97.461% |

These are exact pixel percentages for the pane masking only the 22 entry
rows' timestamps in the Date modified column, leaving `Loading…` row 15's
empty Date column and the empty region below row 22 compared. `Loading…`
ink matched its bounds at 125%; at 100% it was 1 device pixel left of the
reference, and at 150% its lower bound was 1 device pixel lower. Other
differences include font rasterization and outline antialiasing. No native
pointer or UIA test was run.

To reproduce using a disposable Windows profile and the installed Chrome:

```powershell
$out = New-Item -ItemType Directory -Force target/tree-review
$env:MDFILE_TREE_RENDERS = $out.FullName
cargo test --locked --offline -p mdfile --bin mdfile tree_tests
python -B tools/compare_tree.py $out.FullName --chrome 'C:/Program Files/Google/Chrome/Application/chrome.exe'
```

These figures are from the headless slice. The live view uses the same row
painter; only links and online-only folders lost their chevron since.
