# M2 Tree: projection and Look A specimen

`mdfile_core::treelist::Projection` flattens borrowed, independently sorted
listings into entry spans and inline status rows. The 100,000-row collapsed
fixture uses one span; projection construction calls neither `entry` nor
`row_of` on the source. Expansion adds spans around the supplied folder
candidates. Loading and error markers have no entry identity.

The headless renderer uses the Details painter for rows, columns, selection
and hover. Tree names use a 16 px indent per depth, with a disclosure slot
for folders. The Name column clips both deep indents and their hit rectangles.
The renderer does not expand folders or process input.

## Windows visual verification

At `e7bffe1`, the three Tree rendering tests and 38 Details tests passed.
Fresh disposable headless Chrome captures of mockup 06 and production
Painter output at 1280 × 800 logical px matched as follows:

| Theme | 100% | 125% | 150% |
|---|---:|---:|---:|
| Light | 96.757% | 97.089% | 97.400% |
| Dark | 96.811% | 97.110% | 97.436% |

These are exact pixel percentages for the pane excluding the date column
below the header. `Loading…` ink matched its bounds at 125%; at 100% it
was 1 device pixel left of the reference, and at 150% its lower bound was
1 device pixel lower. Other differences include font rasterization and
outline antialiasing. No native pointer or UIA test was run.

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
