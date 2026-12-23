# M2 window restore

The app now uses the full [tab session](M2-TAB-SESSION.md). This supersedes
the single-visit bridge in that note and steps 3–4 of [M1](M1-SESSION.md).

## Startup

`Session::open` keeps the 10 ms settings wait, placement validation and
restore before paint. A failed open or disabled state still uses the address
base when there is no argument, with no session writes. A new writable
profile starts on Home. First-frame-only exits skip deferred startup.

After presentation, `Session::restore` hands the ordered descriptors,
active index and lexical CLI folder to `WindowState::restore_tabs`. A CLI
folder gets a new foreground tab even if it duplicates a saved folder.
The absolute OS argument is quoted and percent-escaped for the address
parser so a trailing nonbreaking space cannot redirect it to a sibling.
Unrepresentable input shows an error on Home rather than opening a saved
target. Saved paths never enter address submission or file dispatch.

`take_listing_changes` returns at most one startup load. Only that load
creates a pane, with a residency-specific wake, the saved sort and the
normal 4096-entry batches. The initial 16 ms paint coalescing still starts
from a fresh clock sample. Home creates no listing. Inactive descriptors
start no readers, probes or watchers.

## Writes

Tab commands capture the live order and active index immediately, including
Home and never-loaded folders. Closing a folder with only Home left saves
Home. Reopen adds the restored descriptor under its new identity. Core's
`LastTab` closes the window with its last tab still present for restart.
Closed-tab history and runtime identities never go to disk.

Ready commits use the displayed sort and the tab's selected view. Grid
renders drawn icons. Tree opens live with every folder closed ([Tree](M2-TREE.md)).
Pending sorts and failed navigation leave the previous visit intact.
When a disconnected visit owns interactive rows, a window-local override keeps
the last good descriptor until Ready, even during a reorder. Home departures
and new CLI visits also wait for Ready; an intervening strip edit saves
Home for an unconfirmed new slot. `WindowState::session_tabs` projects
these overrides in live strip order. Duplicate copies the fallback, and
close transfers it to the closed stack offset, including bulk closes.
Reopen moves it to the new ID. Only Ready clears that live tab's fallback;
the source and its copies can finish independently.

`Store::set_tabs` accepts or rejects the entire strip. A rejection reports
the queue error and leaves the previous session intact. Placement still
settles independently; shutdown keeps its 200 ms bound and measurement
error reporting.

## Checks

- `startup_trace::twenty_tabs_load_only_the_foreground_and_append_cli`
  runs the Windows binary with disposable profiles, discovery disabled
  and session tracing. Two inactive `offline.invalid` UNC descriptors
  stay lexical. The pane-creation trace counts zero loads for active Home,
  one for the active local Grid folder and one for the explicit folder
  appended as tab 21. The test decodes the saved strip and placement after
  each exit. This checks lazy admission, not SMB timeout behaviour.
- `restored_strip_commits_installed_sorts_reorder_reopen_and_final_tab`
  exercises the app's routed input host with fake dispatch, real local
  listings and a temporary store. It checks pending and installed sorts,
  failed navigation, reorder, close, reopen, close others and the last-tab
  close, reopening disk state for both Home and a non-Details folder.
- `cli_preserves_trailing_nbsp_when_plain_sibling_exists` launches the
  binary against both siblings and checks their distinct rows and saved paths.
  The `deferred_` routing tests cover a failed CLI file, failed departure
  from Home and simulated watch loss, including duplication, single and
  bulk closes, reopen and independent Ready commits.
