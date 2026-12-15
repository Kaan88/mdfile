# M1 task 14 — folder pages, 2026-12-15

Windows build 26300, toolkit `cd17c64e`, headless Chrome 158.0.8127.108.
The standalone pages gate reported 183 tests. On `m1/browse-pages` at
`798052b`, `test.ps1` passed 308 tests with one ignored. At `f283fff`, the same
gate passed 320 tests with one ignored, including formatting, Clippy and
no-default-features checks. The joined gate ignores the
manual SMB test and disables discovery, persistence and network tests.

`app/pages/tests.rs` drives the production listing with a fake reader and clock at
149/150, 1,999/2,000 and 14,999/15,000 ms and supplies a permission error. The
disconnection test reclassifies a temporary local folder in memory, injects watch
loss, and checks the last scan, a queued activation, Retry and the narrow pane.
It inspects a 64-row snapshot with wheel, thumb, Home/End and AccessKit
scroll/focus actions before reconnecting. The accessible list reports 64 items
but only materializes the viewport and an optional off-screen cursor.
The recovery worker uses a fake dispatcher in unit tests; the platform tests only
validate arguments and check local directory/file metadata. No ACL changes, remote
reads, Explorer/Settings launches or association changes. Physical input, screen
reader output and live shell/SMB behaviour remain unverified.

## Look A comparison

Fresh `f283fff` Painter exports against cached Chrome references for
[mockup 17](../mockups/17-offline-share.html), drawn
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
| Lost | Light | 97.990 / 94.371 | 98.226 / 95.033 | 97.887 / 94.046 |
| Lost | Dark | 97.995 / 94.382 | 98.214 / 94.995 | 97.885 / 94.038 |

At 1× the connecting globe ink (743–776, 362–395), Cancel (728–791,
473–500), offline button group (608–911, 485–512) and lost header rule
(y=154) match. Differences include rasterization, a one-pixel horizontal
offset in offline explanatory text, semibold versus bold in the banner,
and device-pixel borders. Lost includes real temporary file dates (scores
vary slightly), task 12 drawn Details icons and natural sorting of Photos archive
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
$env:MDFILE_SKIP_DISCOVERY = $env:MDFILE_SKIP_NET_TESTS = $env:MDFILE_NO_STATE = '1'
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

- `m1/browse-pages` joins `95c4c5e` and `2617d06`. `layout_content` reserves
  the live sidebar and disconnected banner for paint, input and AccessKit.
  The `joined_pages` routing tests check button positions at 699/700/1280 px,
  Ctrl+B during a press, address and history modality, and cancellation before
  repaint. Drive retirement invalidates page targets, recovery work and the
  scan stamp. A stale wake cannot overwrite status or restore a retired visit.
  The existing session policy still writes only installed Ready visits.
- The second join takes `22c1e1d` on top of `c88a9e6`. Explorer recovery
  checks the drive feed's per-letter retirement token before validation and
  again immediately before launch. The paused fake tests both outcomes before
  any UI wake. As with file activation this cannot prevent changes after that
  final check. The routing tests also exercise a fast visit that replaces a
  rendered file list before the next frame, with separate pre/post paint
  fake dispatchers. Windows composition Enter and Tab remain with PathBar.
- `3ff52c8` cancels both paused preflights before shutdown persistence.
  `85cf045` integrates `867f1b3` sidebar reconciliation. `3617c07` preserves
  composition across same-generation reflow and remapping, cancels held
  commands on keyboard takeover and removes implicit Retry after retirement.
  With `49edf7a`, invoking snapshot paging does not reclaim focus, rearm a
  disarmed selection or supersede a requested target. The regressions use
  the shared dispatcher and fake final handoffs.
- Keep `pages.observe` after polling, refresh and remote recovery; `scanned_at`
  advances on successful scans only. Retry uses the existing refresh and
  history path. Back is offered when a visit exists. Quiet stays inert;
  disconnection allows read-only inspection under the banner. Tab focuses
  Retry; Enter on a stale row cannot activate it. Retain `Activation::matches`
  before task 12 dispatches any file or folder.
- Ctrl+L submits UNC roots and explicit UNC directories directly to the
  listing. Drive letters take that route only when `drive_known(letter)`
  confirms live classification. Missing/uncertain letters retain the bounded
  per-letter stat. A live network drive without a confirmed server uses a
  bounded letter lane; a confirmed mapping shares permits and quarantine
  with its UNC server. Production-construction tests inject volume rows,
  saturate the server before listing admission and inject reader failures.
  Tests cover saturated letter permits, classified drives, a quarantined UNC
  root, a stalled read and injected denial. Ambiguous addresses keep inline
  errors and file selection.
- The review regressions first reproduced an idle pane after Retry → Cancel
  and a stuck resize after a background scan emptied a folder. Cancelling
  a retry of another folder now reloads the bookmarked origin once; Escape
  during that return still stops the read. The painted page blocks subsequent
  input until redraw. Empty transitions cancel resize and thumb captures.
  Leaving a dimmed snapshot also cancels a held thumb before the replacement
  frame, even when the reconnected listing has rows. Tests cover both axes
  and releases before and after redraw. Synchronous F5 quarantine clears
  header focus; End then reaches the last disconnected row.
- `accesskit_windows` 0.35.3 does not deliver container scroll requests.
  Disconnected lists expose two additional buttons on the scrollbar, Previous
  page and Next page, with Click (UIA Invoke) when enabled. Paging preserves
  Retry focus, and materialization remains viewport plus one cursor. The tests
  inspect AccessKit trees and route synthetic actions, not live Windows UIA.
- Page actions use the last painted rectangles, current generation and phase,
  behind history/address input. Tab, Shift+Tab and arrows move focus; Enter
  or Space invokes. Shell actions require explicit selection. The worker uses
  the shared stat deadline and quarantine. Explorer requires a validated,
  stat-able directory; ambiguous paths (including commas and percent signs)
  and unverified targets fail closed. A note below the buttons and an accessible
  description state the limitations before invocation. `Listing.RecoveryStatus`
  announces the remaining quarantine on Retry, pending reconnect/open and
  worker feedback politely. A presentation-only `page-status` timer redraws
  at quarantine expiry; the Retry toast is capped at that deadline too.
  Fake-clock draws at 0, 29.999 and 30 seconds verify expiry without a read.
  The page label describes a skipped request and a past timeout throughout.
  `denied-narrow-{100,125,150}.png` checks the wrapped Explorer note with Back
  and stacked buttons at 640×420 with a 375 px sidebar.
