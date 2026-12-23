# M2 Grid: headless Look A slice

`crates/mdfile/src/gridview` is a sibling of Details, live since the M2 preview.
`Layout` wraps `mdshared_ui::grid::Grid` at the existing `cd17c64e` pin. Construct it
from the pane rectangle, size, displayed count and scroll. Pass the current
listing's `row(i)` as a closure and borrow its owner's `Selection` in `Style`.
`hit` and `navigate` return displayed indices; `navigate` also reveals the
target. The owner applies modifiers and selection changes. Consecutive
`resize` calls retain the original first visible item (including a gap
offset) until `scroll_to` or reveal/navigation establishes a new position.
If the viewport is shorter than one cell, reveal always aligns its top.
Absolute scroll uses f64; the toolkit handles hits and visible rows relative
to the first intersected pitch. A narrow Huge regression checks row 80,000
at y=95, the single visible pixel of the next row and the final reveal.

Mockup 04's rendered CSS wins over its 140 px note. Medium uses a 96 px
square slot in a **112 × 150** cell, 8 px gaps, horizontal/vertical pane
padding 14/12 px, and two centered 12.5 px lines. The first cell starts at
(254, 96); eight fit across. The two selected cells start at (974, 96) and
(1094, 96); hover starts at (374, 254). Small, large and huge provisionally
use 64, 144 and 192 px slots with the same padding and label allowance.

Only intersecting cells borrow rows. Folders, other kinds, offline files,
placeholders and all reparse kinds bypass `Thumbnails::request`. The provider
gets a transient index, borrowed entry and target device edge. It can lend
a `Picture`, report pending (45% icon), or fall back to the drawn type icon
on failure or unsupported type. The fake builds one scene at a time from
`kit.js` geometry and colors. No file reads or decoding for thumbnails.
The one-device-pixel outline leaves transparent interiors clear. A separate
transparent RGBA fixture checks page, selection and selected-plus-hover
backgrounds; hover takes precedence as in `kit.css`.

The 100,000-entry test uses a generated row callback, one select-all run,
and counts row reads and provider calls at an intermediate offset and the
end for every size (at most 77 per paint at 1280 × 800). This checks work
per viewport. It does not measure private commit. Scroll controls and the
50 MB private-commit trial remain open.

## Thumbnails

The live Grid passes [the controller](M2-THUMB-CACHE.md) as its provider.
PNG and JPEG files of up to 4,000,000 bytes and 4,000,000 pixels in a local
folder get a picture; a failed, refused or unsupported file keeps its type
icon. Not shown: cloud folders, network folders, FAT and exFAT volumes, and
folders opened under another spelling than on disk
([reader limits](M2-THUMB-READER.md#remaining-limits)).

## Local comparison, 2026-12-15

Six refreshed Painter bitmaps against cached headless Chrome `04-grid.html` captures,
Look A, drawn icons, 1280 × 800 logical px. The temporary reference page
omits **only the View popup** (`over:menu`); this exposes every cell for
comparison. Chrome uses a new disposable profile per capture. No chrome,
sidebar or status bar included. Pane is `[240,1280) × [84,774)` including
empty space. Cells combines all twenty 112 × 150 rectangles. Pictures and
labels use the full cell width at relative y `[8,104)` and `[110,143)`;
pending and failed are individual picture bands for indices 15 and 16.
Numbers are percentages of exact RGB matches, except `>16` (pane pixels
whose largest absolute channel difference exceeds 16).

| Theme / scale | Pane | >16 | Cells | Pictures | Labels | Pending | Failed |
|---|---:|---:|---:|---:|---:|---:|---:|
| Light 100% | 97.757 | 0.989 | 95.209 | 96.973 | 87.216 | 87.872 | 96.596 |
| Light 125% | 97.438 | 1.136 | 94.524 | 95.882 | 87.605 | 88.625 | 96.560 |
| Light 150% | 97.887 | 1.079 | 95.487 | 96.520 | 90.057 | 88.976 | 97.073 |
| Dark 100% | 97.916 | 1.112 | 95.549 | 97.536 | 87.082 | 95.945 | 97.182 |
| Dark 125% | 97.574 | 1.174 | 94.813 | 96.389 | 87.448 | 96.810 | 96.833 |
| Dark 150% | 98.074 | 0.846 | 95.887 | 97.192 | 89.923 | 97.698 | 98.189 |

Differences concentrate in text edges and placement (`Edited` is one device
pixel high at 125%), SVG versus Zeno antialiasing, rounded thumbnail borders
and opacity rounding. The pending wrapper raises the icon by two device
pixels in Chrome; the fixture matches its ink bounds at all three scales.
The comparator reports inclusive device-pixel bounds relative to the pending
band, treating pixels differing from its top-left background as ink:
`35,17..76,74`, `44,22..95,93`, `53,27..114,112` in both themes.
Pending mean absolute RGB channel error is 0.052–0.207 out of 255 across
the six crops. These are headless pane comparisons, not live-window captures.

## Reproduce

PowerShell, with Pillow, NumPy and local Chrome. Use a fresh shell:

```powershell
$out = New-Item -ItemType Directory "$env:TEMP/opencode/grid-$([guid]::NewGuid())"
$env:MDFILE_GRID_RENDERS = $out.FullName
$env:MDFILE_NO_STATE = $env:MDFILE_SKIP_DISCOVERY = $env:MDFILE_SKIP_NET_TESTS = '1'
function FreshProfile {
    $env:LOCALAPPDATA = (New-Item -ItemType Directory "$out/$([guid]::NewGuid())").FullName
    $env:APPDATA = (New-Item -ItemType Directory "$env:LOCALAPPDATA/roaming").FullName
}
FreshProfile
cargo test --offline --locked -p mdfile --bin mdfile gridview
FreshProfile
cargo clippy --offline --locked -p mdfile --bin mdfile --tests -- -D warnings
python -B tools/compare_grid.py $out.FullName --chrome "C:\Program Files\Google\Chrome\Application\chrome.exe"
```

Omit `--chrome` to reuse the reference PNGs. Ten tests passed and Clippy
passed with warnings denied.
## Status-bar view buttons

The two available views use the 24 × 20 logical px buttons, 10 px gap and
8 px right inset from Look A. Tree will occupy the third slot when it is
available. The routed tests exercise a normal click, enter during a held
press, resizing before release, title-only redraws, modal accessibility and
requests left over from a previous view.

The production Painter rendered both view states in light and dark at 100%,
125% and 150%. The 12 button-strip comparisons to mockups 03 and 04 (Tree
slot hidden, Grid popup closed) gave 82.020–90.323% exact pixels and mean
absolute RGB error of 0.678–1.624 per channel on a 0–255 scale. The sample
covers the two buttons and their gap, excluding the status label and free
space. Remaining differences are concentrated in glyph antialiasing and
rounded edges. This comparison does not exercise physical UIA or pointer
input.

Set `MDFILE_STATUS_RENDERS` to an existing scratch directory and run
`cargo test --locked -p mdfile status_view_buttons_use_look_a_geometry_at_supported_scales`
to export the 12 production strips as full-window PNGs.
