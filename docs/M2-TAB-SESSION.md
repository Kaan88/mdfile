# M2 tab sessions

`mdfile_core::session::TabSession` is the complete in-memory settings value.
`decode(text, validate)` takes the M1 pure placement predicate. `set_tabs`
validates and copies an ordered `&[TabDescriptor]` and zero-based active
index. `encode()` returns the complete settings text. These operations do
no I/O. Folder names use `FolderPath`'s Unicode strings exactly, with
literal `%` and no environment lookup, lossy conversion or target probe.
Names outside that model cannot be supplied by a descriptor.

The existing `Store` exposes the value via `session()` and queues changes
via `set_tabs`. For startup, pass the saved strip directly to the window:

```rust
let saved = store.session();
window.restore_tabs(saved.tabs().iter().cloned(), saved.active_index(), explicit);
```

`WindowState` supplies fresh identities, appends any explicit folder and
chooses the foreground tab. Only `take_listing_changes` can request its
listing. On capture use each tab's active pane descriptor in strip order
and `window.active_index()`. IDs, residencies, closed tabs, selection,
scroll, history and other runtime state have no records.

`snapshot().window.tab` projects the active folder, or `None` for Home
or an empty first run. A legacy `set_committed(Some(tab))` replaces the
whole strip even when the active visit matches. `None` preserves it.
Until full strip integration, the single-pane host uses `fits_single_visit()`
to skip visit and sort writes for multiple tabs, Home or a non-Details view.
Placement and process preferences remain independent. Store setters publish
only after queue acceptance; a disconnected writer leaves the current and
pending sessions intact. Acceptance does not guarantee durability.

## Settings format

Keep [M1](M1-SESSION.md) v1 for no saved visit (empty strip, index 0)
or a single Details folder (index 0). Other strips use `[mdfile-v2]`
with the same `open`, `[window]`, `placement`, `[end]` and final LF.
After placement come `tabs=N` and `active=I` in canonical decimal,
then exactly N records, including duplicates:

- `view=home` alone, or
- `view=details|grid|tree`, `sort=name|size|modified:asc|desc`
  (one column and direction), then `folder=` with the M1 canonical path.

Require 1–256 tabs and `I < N`. The 64 KiB file reserves 8192 bytes
for placement and 128 for framing and preferences, leaving 57,216 bytes
for tab records including LFs. M1's 32 KiB and 256-segment folder limits
still apply. An invalid file fails as a unit. An invalid strip changes
neither the current settings nor the queued save.

The headless `twenty_tabs_restore_in_order_without_loading_either_dead_share`
regression round-trips 20 descriptors including two offline UNC tabs and
checks that only the active local folder produces a load request. It never
executes the request.
