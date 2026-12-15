# M1 task 14 — folder pages, 2026-12-15

Windows build 26300, toolkit `cd17c64e`, headless Chrome 158.0.8127.108.
`test.ps1` passed format, Clippy, no-default-features and 178 reported tests
(the black-hole test returns early under `MDFILE_SKIP_NET_TESTS=1`).

`app/pages/tests.rs` drives the production listing with a fake reader and clock at
149/150, 1,999/2,000 and 14,999/15,000 ms and supplies a permission error. The
disconnection test reclassifies a temporary local folder in memory, injects watch
loss, and checks the last scan, a queued activation, Retry and the narrow pane.
The recovery worker uses a fake dispatcher in unit tests; the platform tests only
validate arguments and check local directory/file metadata. No ACL changes, remote
reads, Explorer/Settings launches or association changes. Physical input, screen
reader output and live shell/SMB behaviour remain unverified.

## Look A comparison

Production Painter against [mockup 17](../mockups/17-offline-share.html), drawn
icons, 1,280 × 800 logical pixels at 1×, 1.25× and 1.5×. The comparison script
selects each window separately in a temporary copy in thumb mode. Each cell is
**exact RGB agreement (%) for pane / content**. Pane includes x=240..1279,
y=84..773 plus the first 320 px of status. Content is a tighter crop to avoid
counting blank background: connecting (620,350)–(900,510), offline
(545,335)–(975,525), lost (240,84)–(1280,325), exclusive right and bottom.

| State | Theme | 100% | 125% | 150% |
|---|---|---:|---:|---:|
| Connecting | Light | 99.428 / 93.750 | 99.428 / 93.746 | 99.495 / 94.754 |
| Connecting | Dark | 99.434 / 93.806 | 99.427 / 93.726 | 99.504 / 94.730 |
| Offline | Light | 99.011 / 91.442 | 99.145 / 92.630 | 99.186 / 92.985 |
| Offline | Dark | 99.007 / 91.405 | 99.144 / 92.619 | 99.185 / 92.975 |
| Lost | Light | 97.983 / 94.349 | 98.223 / 95.025 | 97.906 / 94.100 |
| Lost | Dark | 97.978 / 94.333 | 98.211 / 94.987 | 97.898 / 94.075 |

At 1× the connecting globe ink (743–776, 362–395), Cancel (728–791,
473–500), offline button group (608–911, 485–512) and lost header rule
(y=154) match. Differences include rasterization, a one-pixel horizontal
offset in offline explanatory text, semibold versus bold in the banner,
and device-pixel borders. Lost includes real temporary file dates (scores
vary slightly), generic Details icons and natural sorting of Photos archive
before Series. The fixture injects the mockup's time and error text; the app
uses the last successful scan time and actual listing error, or an explicit
deadline explanation if the system never replied. Empty and denied PNGs are
also generated; mockup 17 has no corresponding windows. These are pane
renders, not live desktop screenshots.

## Reproduce locally

From the worktree in a disposable PowerShell session with Pillow and NumPy:

```powershell
$out = New-Item -ItemType Directory -Force target/page-review
$env:MDFILE_PAGES_SPECIMEN = $out.FullName
$env:MDFILE_SKIP_NET_TESTS = $env:MDFILE_NO_STATE = '1'
$env:CARGO_NET_OFFLINE = 'true'
$env:CARGO_HOME = (Resolve-Path ~/.cargo)
$env:RUSTUP_HOME = (Resolve-Path ~/.rustup)
$dir = New-Item -ItemType Directory (Join-Path $env:TEMP "pages-$([guid]::NewGuid())")
$env:APPDATA = $env:LOCALAPPDATA = $env:USERPROFILE = $env:HOME = $dir.FullName
$env:XDG_CONFIG_HOME = $env:XDG_DATA_HOME = $env:TMP = $env:TEMP = $dir.FullName
./test.ps1
python -B tools/compare_pages.py $out.FullName --chrome "C:\Program Files\Google\Chrome\Application\chrome.exe"
```

Omit `--chrome` to reuse references. The render-only filter is
`cargo test --locked -p mdfile --bin mdfile mockup_17_painter_and_actions`.
The fixture creates the mockup's 418,204 KiB placeholder only when exporting.

## Integration

- `Details::pane_rect` supplies both the header and page bounds. Feed the
  sidebar's live reservation here in place of `skin.sidebar_w` when combining
  with task 11. `layout_below` reserves the warning bar above the header.
- Keep `pages.observe` after polling, refresh and remote recovery; `scanned_at`
  advances on successful scans only. Retry uses the existing refresh and
  history path. Back is offered when a visit exists. The list stays inert
  during Quiet and disconnection. Retain `Activation::matches` before task 12
  dispatches any file or folder.
- Page actions use the last painted rectangles, current generation and phase,
  behind history/address input. Tab, Shift+Tab and arrows move focus; Enter
  or Space invokes. Shell actions require explicit selection. The worker uses
  the shared stat deadline and quarantine. Explorer requires a validated,
  stat-able directory; ambiguous paths (including commas and percent signs)
  and unverified targets fail closed with status feedback.
