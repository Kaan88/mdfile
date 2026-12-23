# Command palette

`app/palette_ui.rs` hosts the toolkit's `palette::Palette` over the live window
(PLAN §3.6, mockup 12). `app/palette_ui/catalogue.rs` is the table: name, key,
synonyms, group, availability and ranking. Ctrl+Shift+P, F1 and the ⋯ button in
the bar open it. The button stands in for the ⋯ menu's "Find a command…" until
that menu exists.

## What it lists

| Group | Commands |
|---|---|
| Go | Back, Forward, Up, Refresh, Go to folder… |
| Tabs | New, Duplicate, Close, Close others, Close to the right, Reopen closed, Next, Previous |
| View | Details, Grid, Grid: small/medium/large/huge, Sort by name (A to Z, Z to A), date (newest, oldest first) and size (largest, smallest first), Show hidden items, Toggle sidebar, Reset column widths |
| Select | All, None, Invert |
| File | Open in new tab (one selected folder, as Ctrl+Enter) |
| Places | "Go to …" for each pin and each resolved drive of the sidebar |

An empty box lists up to five recent commands (this session only), then every
group with what can run now first. A command that cannot run stays, dimmed, with
the reason before its key: the toolkit row has one slot at the right. Commands
whose feature does not exist are not listed.

Typing ranks with `mdshared_app::fuzzy`. The toolkit ranks labels only, so
`search` scores the labels and the synonyms itself and hands over a literal list,
best match first. A synonym matches from the start of any of its words; a label
that holds the same word wins. Spaces around the query and extra ones between its
words do not count, and typing one keeps the chosen row. As in the toolkit's own
ranking, there are no group headers while a query is typed. Mockup 12 draws them.

Every key printed beside a command works without the palette, and a test compares
the two. Two keys were missing and are added here: **Ctrl+H** (hidden items; ignored
in the address field and during composition, focus stays put) and **Ctrl+A in Grid**.
F1 no longer means Details. F2 still means Grid until Rename arrives.

A sort command gives the order it names whatever the order was before. Clicking a
column header still turns the order round.

**Hidden items** are a setting of the window. Every tab, new or old, and every later
folder follows it, and turning it off also clears what Back would have brought back.
Going to a hidden item still shows hidden items for that one visit without changing
the setting; the visit itself remembers that, so Esc on a later load brings the folder
back as it was, and Ctrl+H ends it for good. The setting can change while a folder is
loading, on Home and on an error page. It is not saved: `settings.ini` holds
the tabs, the window's place and one process-wide preference, so a window setting would
need a new field in its format.

## Ownership

- The card is modal. Opening it cancels presses, hover, queued travel, address
  work and composition underneath. The palette itself never opens a file.
- The key that closed the card, or ended a press on the ⋯ button, does nothing more
  while it is held (`spent_key`), whatever has the focus by then. Pressed again, it is
  an ordinary key.
- When the card closes, Enter works on the selected row or page button if it did
  before the card opened and the tab, the folder read and the user's own input there
  are unchanged. Otherwise it waits for a fresh row gesture. The three Select commands
  count as such a gesture, like Ctrl+A. A file is stricter: after the card, Enter opens
  one only once the user has moved to or clicked a row, so a second Enter meant for the
  card starts no program.
- A held status-bar view button gives up its press before the palette sees
  the key; the matching release is swallowed.
- Clicks wait for a paint that covers the whole card and its edit menu. Commands
  chosen by name do not wait for the pane's paint barrier, except Open in new tab,
  which acts on the selected row.
- Rows follow the window while the card is open (`schedule_details`, drive updates,
  and once more when the card is drawn). If the highlighted row stops being
  available, the toolkit moves the highlight. The same happens when the best match of
  a query cannot run. `displaced` remembers the row that was meant: Enter does nothing
  until the user chooses a row, and the row gets the highlight back when it can run.
  The first Down chooses the row the highlight is on. Any other step, a hover that moves
  the highlight, a press on a row, wherever it ends, and a screen reader's focus choose
  too. A mouse press ends when the rows change under it.
- A press on the ⋯ button that does not open the card changes nothing: the focus stays
  where it was, and Enter does there what it did before.
- Only plain Enter chooses. Losing the window's focus closes the card and forgets held
  buttons, whose releases may go elsewhere.
- A drive that changed while the card was open blocks commands and places that
  would land on it ("drive changed"), until the card is reopened.
- Row IDs are fixed per command, known folder and drive letter (1000 + alias,
  2000 + letter), so reordering never redirects an accessibility action.
- View commands share `select_view` with the status-bar buttons. Grid size belongs
  to the tab, as with Ctrl+wheel. Places run the sidebar's own action.

**Adding a command:** a variant in `CommandId` with a new number, a line in `ALL`,
the compiler-checked `group`, `label` and retired-drive matches, `command_availability`
and `run_command`. Number 29 is kept for the Tree view, 26 for sorting by type.

## Not here yet (PLAN §3.6)

| Missing | Why |
|---|---|
| Tree, Expand all, Collapse all, Reveal in tree, Toggle folder tree | Live Tree is a separate branch |
| Home in the same tab | Only New tab reaches Home today |
| Recent folders | Nothing records them |
| Sort by type | The listing sorts Kind, not the shown extension |
| Group by, check boxes, status bar toggle, density | No such feature |
| Select by pattern, same extension, same day | No such feature |
| Open | Only a live Enter or double-click on the row may open a file |
| Everything else under File, all of Queue and Undo | File operations are not wired to the window |
| Split, panes, New window | M3 and M6 |
| Search, Ctrl+P | M4 |
| Settings, key editor, theme, default handler, About, Open in Explorer, terminal | No such feature. The table's keys are fixed until the key editor; it is not yet `commands::Keymap` |

Recent commands are not saved across restarts.

## Differences from mockup 12

The card, box and rows are the toolkit's: 640 wide at (320, 96), 50 px box, 34 px
rows. It has no "Commands" label at the right of the box, prints "Enter to choose"
and "Esc to close" in the footer, and puts the reason at the right instead of after
the name. `look_a_12` checks the geometry and writes twelve renders (empty and "co",
light and dark, 100/125/150%) when `MDFILE_PALETTE_RENDERS` names a folder. There
is no pixel comparison with Chrome: the mockup lists the finished product's commands.

## Verification (Linux, 2026-12-23)

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings
cargo check --locked -p mdfile --no-default-features
cargo test --locked -p mdfile --bin mdfile
cargo test --locked -p mdfile --bin mdfile --features measure-m1
```

Each fix from the two reviews was also taken out on its own to see its test fail.

The Windows runs on `4b47e72` and `d751b45` failed in tests, not in the app. Three
hidden-item tests used a name with a leading dot, which hides a file only on Unix; the
fixtures now set the hidden attribute on Windows (`hide`). The fourth,
`retired_back_slot_cannot_restore_selection_scroll_or_hidden_view`, changed the pane
behind the history's back; it now goes to a hidden target, as the app does.

`completed_selection_survives_paused_remap_at_switch_and_expiry` and
`page_review_empty_refresh_cancels_resize_and_scroll_capture` fail in some runs
on Linux, with and without this work; the other tests passed. The tests drive the
production router, painter and AccessKit tree with a headless host. Not exercised:
a physical IME, a screen reader, native capture, a real drive arriving or leaving,
and the shell lookup of a pin that has not resolved.
