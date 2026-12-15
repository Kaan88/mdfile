# M1 task 11 — Pinned and Drives

Windows, 2026-12-15. Product pin `cd17c64e688f657828323b0e5916266d1f011577`.
Read the toolkit CHANGES delta from `4a1f32b4`: volumes, pane/chrome metrics,
file-manager glyphs and marquee/header APIs. The host starts with winit's drop target off.

## Integration

- `Sidebar::layout(window)` is the reserved rectangle. Use its right edge as the
  Details origin and the same rectangle for input. At 1280×800 it is `(0,84,240,690)`.
  Below 700 logical px wide, automatic hiding leaves the saved Ctrl+B choice intact.
  The address popup paints last. Tab/F6 enters or leaves the sidebar; arrows, Home,
  End and Page keys move focus; Enter/Space invokes. AccessKit exposes headings as
  expanders and rows as buttons with stable pin/letter IDs and scroll-into-view.
- `Places` holds the process feed, shared classifier, known-folder paths and storage.
  `Sidebar` owns the window's focus, pointer, geometry and scroll. After first present,
  a worker resolves the seven fixed aliases without verifying their destinations.
  Home goes to Profile pending M2. Clicks use `MdfileApp::navigate`; a click before
  resolution uses PathBar's asynchronous alias route. No history writes here.
- Under `%LOCALAPPDATA%\mdfile`, `volumes.ini` is the toolkit's bounded display-only
  cache. `sidebar.state` is six bytes: `1:` then `0` or `1` for hidden, Pinned closed,
  Drives closed, then LF. Task 13 can import `Preferences` from `SidebarStore::load`.
  Saves coalesce on a worker and finish after the window loop. `MDFILE_NO_STATE=1`
  disables these files. Empty enumeration retains previous rows; re-enumeration backs
  off to 30 s. Local batch launch gets three retries (250/500/1000 ms).
- F4 fast enumeration gives kind and letter, **not** the UNC target. Only local
  drives get background metadata probes. Windows letters without a known local
  classification use the shared per-letter remote budget. Confirmed UNC identities
  would share the direct server key; automatic discovery does not obtain them.
  Consequently two unresolved letters can represent one server. F4's detached
  deadline probes cannot own the network permit until OS exit, so a click uses the
  normal admitted listing only. No separate remote capacity fetch.
- Only an explicit network `Arrived` for the current letter still present as remote
  requests `recover_remote`. The pane applies quarantine and its existing deadlines.
  Generic changes, UNC-only shell notifications and free-space updates do not prove a
  reconnect. Real hotplug, remapping, UIA clients and redirected shares need owner checks.

## Look A comparison

Chrome headless, actual `docs/mockups/03-details.html?thumb=1&look=a&icons=own&theme=light`
with `.win` set to each theme. CDP viewport 1280×800, device scale 1, 1.25 and 1.5;
PNG sizes 1280×800, 1600×1000, 1920×1200. The same DOM rectangle above was measured
at every scale. First pin y=115, pitch 29, Drives y=318, drive rows y=347/390/433,
icons x=18, text and 118×3 meters x=42, free text x=168. The fixture selects Videos.

Compared the production sidebar painter on a headless bitmap with the browser PNG,
without resampling. Full crop x=[0,240), y=[84,476) covers both sections. Matching
crop omits y=[260,318): mockup Projects/mdfile vs first-run Music/Videos. Multiply
edges by scale and round to nearest even. MAE is mean absolute RGB channel difference
out of 255. Exact counts pixels with all channels equal. The lower mockup sections
(Network, Recent, Folders) and the rest of the window are outside this task.

| Theme | Scale | Full MAE | Full exact | Matching MAE | Matching exact |
|---|---:|---:|---:|---:|---:|
| Light | 100% | 1.529 | 93.91% | 0.855 | 94.10% |
| Light | 125% | 2.965 | 93.13% | 2.545 | 93.57% |
| Light | 150% | 1.703 | 94.20% | 1.015 | 94.71% |
| Dark | 100% | 1.550 | 93.88% | 0.917 | 94.08% |
| Dark | 125% | 2.701 | 93.08% | 2.270 | 93.52% |
| Dark | 150% | 1.635 | 94.16% | 0.972 | 94.67% |

Remaining differences include glyph antialiasing, free-space rounding and fractional
pixel snapping, especially a one-device-pixel baseline difference on some 125% rows.
This checks the renderer, not live monitor DPI transitions or a native window capture.

To export the six fixture PNGs, set `MDFILE_SIDEBAR_RENDERS` to an existing absolute
directory and run `cargo test --locked -p mdfile --bin mdfile look_a_scales_and_themes`.
The final `test.ps1` run passed with `MDFILE_NO_STATE=1` and `MDFILE_SKIP_NET_TESTS=1`
(136 tests plus the self-skipping network case). An earlier run inadvertently left
the latter unset and the existing TEST-NET-1 black-hole test ran for 15 s. Sidebar
tests use injected rows, events, temporary files and fake operations.
