# Look A title tabs — headless handoff

`crates/mdfile/src/tabstrip/` is compiled under `cfg(test)` only. Toolkit pin
`cd17c64e`. The fixture uses real core `TabId`s and the toolkit `Painter`.

## Host contract

- Keep one `Input` per window. Borrow an ordered slice of `Tab { id, label, icon }`
  with unique live IDs and toolkit glyph paths. Build `Strip::new` with the current
  active ID, skin and logical window width. IDs are window-local; never transfer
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
  Changed ID order cancels release. No tear-off or file-drop processing.
- Resolve returned commands against the live owning window. `New` means Home.
  On `Context(id)` show `MENU` in order; use `action` both to determine enabled
  rows and again at selection, passing current reopen availability. Move to new
  window is disabled. For `Overflow` list `all()` including hidden tabs; retain
  IDs and use `select` against a fresh strip. Popup presentation belongs to the host.
- Tabs start at 180 px (07 top), shrink evenly and show only icons below the
  toolkit's label threshold. At 36 px reserve the overflow slot and keep the
  active tab in view. PLAN §3's equal widths take precedence over the second
  illustration's special 150 px active tab and 38 px neighbors.

## Visual check, 2026-12-15

Mockup `07-tabs.html`, first window, drawn icons, Windows headless Chrome with
disposable profiles and local resources. The helper removes `over:tmenu` in a
temporary copy since its shadow reaches above y=40. Each PNG is 1280×800 logical;
both crops use x=[50,988), y=[0,40), covering five tabs and the plus slot.
The fixture includes the active second and hovered fourth tabs. These are strip
renders, not whole-window or popup comparisons.

| Theme | Scale | Exact RGB | Max channel error >16 | Active exact | Hover exact |
|---|---:|---:|---:|---:|---:|
| Light | 100% | 92.284% | 3.324% | 94.528% | 91.361% |
| Light | 125% | 93.789% | 4.598% | 95.625% | 92.759% |
| Light | 150% | 93.956% | 4.781% | 95.778% | 92.907% |
| Dark | 100% | 92.417% | 3.417% | 94.403% | 91.403% |
| Dark | 125% | 93.744% | 4.350% | 95.741% | 92.795% |
| Dark | 150% | 93.907% | 4.596% | 95.728% | 92.753% |

Differences include text rasterization, fractional rounding and the toolkit's
12.5 px icon inset versus CSS 12 px. At 100% the label baseline correction
reduced light pixels over 16 from 6.927% to 3.324%.

Reproduce in a fresh PowerShell with Pillow and NumPy. Omit `--chrome` to reuse
the six local references. The output directory holds images only.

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
