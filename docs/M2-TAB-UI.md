# Live Look A title strip

`app/tab_ui.rs` connects [the strip](M2-TABSTRIP.md) to the live window. The
first frame and the M1 measurement path retain their static title. After
startup, painting uses the window's ordered descriptors, including Home and
unloaded folders. Labels are leaf names (the displayed root for roots).
Painting and opening a menu do not inspect the filesystem.

The host routes title presses before pane input and excludes strip hits from
caption drag and double-click. The toolkit owns native button delivery; the
app retains one logical gesture, including motion outside the row. Keyboard
input, capture loss, resize, scale, blur and close cancel it. A cancelled
gesture or dismissed popup still consumes its release. Reorder resolves the
destination ID to its pre-removal index. All mutations use `tab_command`,
including existing Ctrl+T/W/Shift+T and Ctrl+(Shift+)Tab shortcuts.
Consumed title and menu presses tell the host to forget the click, so the
next press on exposed drag space cannot complete a maximize double-click.

Enter during a title gesture cancels it without reaching the selected file.
The title gate tracks painted ID order, active ID and width independently
of the pane. A switch, reorder, membership change, resize or scale change
blocks both edges of new strip clicks until the painter covers the full
title. A content-only clip or an accessibility layout cannot release it.

Right-click opens the six-row context menu. Move to new window is disabled.
Both menus are placed and clipped below the title. Overflow lists **all**
tabs under a non-selectable count heading. The heading scrolls with the
list so the active tab can be shown initially. Wheel scrolling clears the
highlight. After scrolling or requesting a keyboard or accessible reveal,
hover and pointer selection wait for a paint covering the entire popup.
A clipped draw can reposition the rows but cannot enable a stale click.
Use the mouse, wheel, Up/Down, Enter or Escape. Both menus
retain stable IDs and recheck choices against live state. They dismiss
composition, block pane commands and take the accessible tree until closed.

AccessKit exposes visible tabs (Click and ShowContextMenu), painted close
buttons, plus and overflow. Visible tabs report absolute positions in the
whole set. On Windows `accesskit_windows` 0.35.3 does not dispatch
ShowContextMenu. Expand the **Tab menu: [active label]** virtual menu button
to open the active tab's commands. It also accepts Click from other clients.
Shift+F10 and Menu stay with the focused row; Ctrl+Shift+A is reserved for
tab search. Focus stays with the content outside a popup.
The host checks toolkit acceptance, current hit geometry and popup identity.
Because the strip's cells are private, the accessible layout measures the
first visible cell with `hit` and uses `chrome::tab_rects_with` for equal
cells. If the strip gains variable-width cells, expose its rectangles instead.

## Verification (Windows, 2026-12-15)

With temporary APPDATA and LOCALAPPDATA and `MDFILE_NO_STATE`,
`MDFILE_SKIP_NET_TESTS`, `MDFILE_SKIP_DISCOVERY` set to `1`:

```powershell
cargo test --locked --offline -p mdfile --bin mdfile
cargo test --locked --offline -p mdfile --bin mdfile --features measure-m1
cargo check --locked --offline -p mdfile --no-default-features
cargo clippy --locked --offline -p mdfile --bin mdfile --tests --no-deps -- -D warnings
```

232 default and 243 measurement-enabled tests passed. `routing::title`
uses the production title and content painters, event router, AccessKit tree
and a headless host. Cases include a drag over a selected local file with
fake dispatch, disabled and enabled menu clicks, stale popup actions, late
composition text and selecting tab 1 from tab 40 at 640 px. The host tests
do not exercise native capture, a physical IME, a screen reader or startup
timings. File drops, split/search descriptors, moving tabs between windows
and the mockup's search-tabs affordance are outside this slice.
