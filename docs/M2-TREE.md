# M2 Tree: projection and Look A specimen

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
behavior remain unchanged. The renderer does not expand folders or process
input.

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

Live branch reads, safe cancellation and drive retirement, projected
selection and input routing, remembered expansion, and the third view
button remain separate work.
