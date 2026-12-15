# Look A title tabs — headless handoff

`crates/mdfile/src/tabstrip/` is compiled under `cfg(test)` only. Toolkit pin
`cd17c64e`. The fixture uses real core `TabId`s and the toolkit `Painter`.

## Host contract

- Keep one `Input` per window. Borrow an ordered slice of `Tab { id, label, icon }`
  with unique live IDs and toolkit glyph paths. Call `input.layout(skin, width,
  tabs, active)` on every layout, including keyboard activation. Keep the same
  `Input`: it retains the first visible position, scrolling minimally to reveal
  an active tab outside the range or clamping when the range would overrun.
  At 640 px with 40 tabs, selecting 33 from 33–40 leaves 33–40 in place.
  IDs are window-local; never transfer
  capture, popup actions or commands between window keys.
- Paint `pal.title` first. Pass pointer coordinates to `draw` (outside the row on
  leave). Use `hit` before general title-drag routing; a miss belongs to the host.
  `chrome::tab_rects_with` supplies the same body and potential hover-close
  geometry as `draw_tab_with`. The top 6 px, button gaps, logo, at least
  `chrome::DRAG_MIN` before the caption and all caption buttons remain host space.
- On `down` returning true, capture until matching `up`. Send `motion` even outside
  the row. Redraw on hover and gesture changes. Call `cancel` on capture loss,
  Escape, blur, scale/layout invalidation or window teardown. A body drag at
  4 logical px latches until release. Dropping on another visible tab requests
  reorder to that ID's **pre-removal index**, like `WindowState::reorder`.
  Layout cancels capture on changed active ID, first visible position, width or
  ID order. Release native capture when `input.captured()` becomes false.
- Resolve returned commands against the live owning window. `New` means Home.
  On `Context(id)` show `MENU` in order; use `action` both to determine enabled
  rows and again at selection, passing current reopen availability. Move to new
  window is disabled. For `Overflow` list `all()` including hidden tabs; retain
  IDs and use `select` against a fresh strip. Popup presentation belongs to the host.
- Tabs start at 180 px (07 top), shrink evenly and show only icons below the
  toolkit's label threshold. Reserve overflow only when all tabs at 36 px
  **cannot** fit alongside plus. Ten tabs fit exactly at 650 px; at 649 px
  the menu is needed. PLAN §3 takes precedence over 07's second illustration:
  at 1280 px, 990 px available for twenty tabs yields equal 49 px icon-only
  tabs and no overflow. The mockup instead forces nineteen 38 px tabs, a
  150 px active tab and a hovered overflow button. This difference is intentional.

## Visual check, 2026-12-15

Mockup `07-tabs.html`, drawn icons, Windows headless Chrome with disposable
profiles and local resources. The helper removes popup shadows in temporary
copies by clearing `over:tmenu` and `over:omenu`. Each PNG is 1280×800 logical.
All comparisons use matching y=[0,40) strips. Five tabs and adjacent hover
use x=[50,988); the latter moves hover from tab four to tab three, immediately
right of active tab two. Twenty uses the second mockup alone (`b` in place of
`a+b`) and x=[50,1068) to include both layouts' complete button slots.

Exact RGB agreement. The first pair shows the original five-tab row before
and after this fix. Twenty is a layout comparison, not a like-for-like score.

| Theme | Scale | Five `de1a582` | Five now | Adjacent now | Twenty now |
|---|---:|---:|---:|---:|---:|
| Light | 100% | 92.284% | 92.697% | 92.687% | 81.776% |
| Light | 125% | 93.789% | 93.789% | 93.773% | 82.019% |
| Light | 150% | 93.956% | 94.338% | 94.322% | 83.048% |
| Dark | 100% | 92.417% | 92.886% | 92.830% | 81.790% |
| Dark | 125% | 93.744% | 93.744% | 93.736% | 82.148% |
| Dark | 150% | 93.907% | 94.226% | 94.242% | 83.105% |

At 1× the first folder's ink moved from x=[63,76) to [62,75) at a 12 px
inset, matching Chrome. At 125% the quiet separator between tabs four and
five now covers [961,963) instead of just x=962. Tests check icon, label,
close and separator ink in both themes at all three scales. Remaining
differences include text and SVG rasterization and fractional rounding.
Close strokes inherit the tab foreground as in mockup 07. The render tests
check `pal.text` on the active tab and `pal.muted` on the hovered inactive tab.

Reproduce in a fresh PowerShell with Pillow and NumPy. Omit `--chrome` to reuse
the 18 local references. The output directory holds images only.

```powershell
$d = New-Item -Type Directory (Join-Path $env:TEMP ([guid]::NewGuid()))
$env:APPDATA = (New-Item -Type Directory "$d/roaming").FullName
$env:LOCALAPPDATA = (New-Item -Type Directory "$d/local").FullName
$env:MDFILE_NO_STATE = $env:MDFILE_SKIP_NET_TESTS = $env:MDFILE_SKIP_DISCOVERY = '1'
$env:MDFILE_TAB_RENDERS = (New-Item -Force -Type Directory target/tab-review).FullName
try {
    cargo test --locked --offline -p mdfile --bin mdfile tabstrip
    if ($LASTEXITCODE) { throw 'Tab tests failed' }
    python -B tools/compare_tabs.py target/tab-review --chrome 'C:/Program Files/Google/Chrome/Application/chrome.exe'
} finally {
    Remove-Item -Recurse -Force $d
}
```
