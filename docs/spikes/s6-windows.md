# S6 several windows in one process

M0 spike S6, PLAN.md §9 and risk 12. Test code is in [spikes/s6-windows](../../spikes/s6-windows/).
Toolkit pin `745a07306ab5717c1e06f831bb4e309eddabc6df`. Windows run on 2026-12-13, following
the 2026-12-10 Linux run and the 2026-12-12 host review.

**Result.** Windows and Linux both reject a second `host::run` with winit's `RecreationAttempt`.
One winit event loop can run several real windows using the toolkit's painting and animation
pieces. W1b needs a toolkit host refactor, sized **L (4–5 weeks)**, and **M (about 3 weeks)** of
mdfile integration if M1–M5 keep app and window state separate.

## Windows run

Windows 11 Pro 26H2, build **26300.10248**, one enumerated monitor at **100% (96 DPI)** with
a 3440×1392 px primary work area,
Rust 1.100.0 x86_64 MSVC. From the spike directory, `./run.ps1` runs `cargo build --release`,
locates the release binaries using Cargo metadata, then runs both `twice` modes and both `windows`
modes with approximately five-second window runs. The final review rerun exited 0 and saved one
log per invocation and the platform record under `target/s6-results/20261212-232334-999`
(UTC timestamp).

**Build fixes.** The original spike built on Windows with zero compile fixes and the toolkit pin
stayed the same. The new probe's first build needed two fixes. The `#[cfg(windows)]` resize
assignment was moved into a block because a gated assignment expression requires an unstable
feature. `Backdrop` was imported from its public `mdshared_app::backdrop` module because the
platform module's import is private. The lockfile adds direct references to already-locked
packages for the Windows probes. A preliminary attempt to write the AppUserModelID per HWND
ended with `0xC0000374`. The final probe sets the ID at process startup and checks inheritance
on every window. The review changes built on the first attempt.

| Check | Observed |
|---|---|
| `twice` after the first exit | First `App::start` ran and `host::run` returned `Ok(())`. Second call returned `Err(RecreationAttempt)` and its app never started. |
| `twice thread` while the first was open | The worker waited for the first app's `start`. The second call returned `Err(RecreationAttempt)` without starting its app. The first exited normally. |
| Open, paint and resize A/B/C | A opened at startup. A worker sent B and C open messages through the event-loop proxy, then sent the resize request and initiated closure. Inspection found three distinct live HWNDs on the same Win32 UI thread and PID. Each window was placed within the primary work area. In both modes, native client pixels matched the first frame at 260×136 px and a new frame at 278×150 px after the resize event. |
| Close one window, then the last | Both runs received winit `WindowEvent::Destroyed` for A at ~3 s, B at ~4 s and C at ~5 s, matched to the corresponding `WindowId`. The secondary `IsWindow` check returned false for all six HWNDs. After A's destruction the probe required new verified readbacks from B and C before closing B, then required another from C after B's destruction before closing C. Both processes exited 0 after C's destruction event. |
| Foreground and keyboard focus | Both final runs observed A → B → C, with outgoing focus loss before incoming focus gain for each handoff. Foreground then moved outside the spike during the shared run. The spike issued no foreground grant or forced activation. |
| DWM | The toolkit's `platform::style_window` and `set_backdrop` were called per HWND. DWM read back A dark/Mica (1/2), B light/system default (0/0), and C dark/Acrylic (1/3), with all backdrop calls successful. |
| Taskbar identity | All three shown HWNDs were unowned and lacked the tool-window style. Readback confirmed process AppUserModelID `Kaan88.Mdfile.SpikeS6` and an empty window-level override on each. This is the shared identity Windows uses for grouping. [Microsoft's AppUserModelID rules](https://learn.microsoft.com/en-us/windows/desktop/shell/appids) |
| DPI transition | **Not run.** All windows reported 96 DPI and the harness found no monitor at a different scale to move the spike windows to. |

[Windows capture](s6-windows-win.png) shows the three client areas from the shared-Gfx run.
The probe uses `GetDC(hwnd)` and a checked `BitBlt` into a private DIB, flushes GDI before
reading it, and restores the original selected bitmap and releases the DCs and DIB. It checks
the dimensions and every RGB pixel against the rendered frame, including the window-specific
header and changing frame counter. The PNG uses only the matching read-back client pixels on
a neutral canvas. The title bars sit outside this capture. Softbuffer 0.4.8 discards its own
Win32 `BitBlt` result (`src/backends/win32.rs:189`), so a successful draw call alone is not
the test evidence.

**Visibility requirement.** The windows start fully within the primary monitor's work area,
with room for their larger sizes after resize. At readback the probe checks that each window is
shown, unminimized and uncloaked, within the current monitor's work area, clear of higher visible
windows, and has an unclipped client DC. Covered, off-screen or clipped clients are reported as
`read-back unavailable`. An RGB difference with visibility confirmed is reported as
`paint mismatch`. The probe retries unavailable frame checks on redraw. An earlier rerun
correctly reported an overlap as unavailable. Both final runs confirmed visibility at the
initial, resized and survivor checks.

**Not run on Windows:** visual Explorer taskbar combination and thumbnails, the foreground grant
from a separate handover launcher, live backdrop transparency through toolkit frost, DWM shadows
and corner behavior, Snap Layouts, the background and handover subclasses, multi-window UI
Automation, live IME and native child focus, OLE drop targets, composition layers, a later-open
failure in the production host and shell registration. The multi-window harness uses winit, softbuffer and the toolkit's drawing
primitives. The `twice` tests exercise the current toolkit host.

### Memory with three painted windows

One sample per mode at about 2.5 s, after all three resized and passed pixel readback and before screenshot
allocation or any close. `GetProcessMemoryInfo` reports `PrivateUsage` (private bytes) and
`WorkingSetSize` (resident working set), both for the spike process. This is a small client workload,
with varying focus and frame timing across runs.

| Mode | Private bytes | Working set |
|---|---:|---:|
| One shared Gfx | 6,584 KiB (6.43 MiB) | 22,672 KiB (22.14 MiB) |
| One Gfx per window | 6,976 KiB (6.81 MiB) | 23,532 KiB (22.98 MiB) |
| Saved by sharing | 392 KiB (0.38 MiB) | 860 KiB (0.84 MiB) |

### Earlier Linux run, 2026-12-10

`run.sh` ran a release build under Xvfb at 1180×280, with both Wayland environment variables
unset to select X11. The runner's failure exit was exercised with missing Xvfb and each failed
step. Both `twice` modes returned `RecreationAttempt` on the second call. The raw winit harness
opened A and B at start and opened C via the worker proxy at 1 s. A closed at 3 s while B and C
kept painting. Exit followed the last close. A/B/C drew 58/96/76 frames in the recorded shared
run. [Linux capture](s6-windows.png). Three-window VmRSS was 15.0 MiB shared and 18.2 MiB
per-window (14.8/17.8 MiB on a rerun after review). Windows sampled a different window geometry
and allocator. In both runs the direction favored sharing. Font enumeration is already cached per
thread (`mdshared-text/src/fonts.rs:3`). Duplicated Gfx instances carry their own font context
clone and caches.

## W1b blockers at the pin

Paths below are under `crates/mdshared-ui/src/` unless indicated. Windows confirms the loop
restriction and exercises the proposed topology. The rest of the host assessment is source review.

| Area | Blocker or design consequence |
|---|---|
| Event-loop ownership | `host/run.rs:131–153` builds the loop inside `host::run`. Winit 0.30.13 permits one per process, including across threads. Use one host loop and create later windows in its active handler. |
| Window state and routing | `host/run.rs:41–115,1430–1435,1626–1680` has one `Win` and a single set of host state. Most events go to that one window regardless of `WindowId`. Windows AccessKit events carry a window ID that the host drops at `1608–1618`. Key per-window state by `WindowId` and preserve the ID through accessibility actions and refreshes. |
| Public API and lifetime | `App`, `Cx` and `Proxy` have no window identity or targeted messages (`host.rs:417–530,806–853`, `host/cx.rs:98–112`). There is no open-later or close-this-window API and `Cx::exit` requests loop exit (`host/cx.rs:758`). Keep one app with window keys, distinguish close from quit and define the last-window behavior. |
| Later-open failure | Startup calls `el.exit()` when native window creation, Windows background setup, or surface creation fails (`host/run.rs:1466–1473,1488–1496,1512–1519`). For a later Ctrl+N or Win+E open, report the error on that request, destroy its partial resources and let the existing windows keep running. Preserve the single-window startup behavior. |
| Scheduling and resources | `about_to_wait` (`host/run.rs:1685–1789`) uses one window's timers, animation and damages. Take the earliest deadline across windows, with independent redraws, hidden first frames and resize turns. Share Gfx for compatible font configurations. Release shared caches after the last visible user hides. Surfaces, bitmaps, animators and accessibility adapters are per window. Windows composition layers currently create devices per window (`host/layers.rs:64`) and are outside mdfile's path. |
| Process notifications | Windows motion and contrast each have one callback slot (`platform.rs:495–510,607–617`). Register once and fan out. Windows theme changes arrive through winit (`host/run.rs:1244`); route those events by their window ID. |
| Windows window-local state | `Frost` tracks the last request, focus, key and marked areas (`frost.rs:230–246`). `WindowSystem` wraps an HWND (`323–337`), and style, backdrop and corners take the target HWND (`platform.rs:854–861,936–979`, `corners.rs:123–137`). Give each window its own `Frost`. The host's `InputMethod` lives in `Shared` (`host/cx.rs:56`) and keeps mutable caret, permission and sent-area state. Sync uses the target winit window (`host/ime.rs:67–145`), and native cancellation acquires that HWND's IMM context (`platform/ime.rs:9–28`). Move this state with the window and route focus, composition and cancellation by ID. |
| HWND lifetime and handover | Snap, background and handover subclasses keep entries by HWND and remove them on `WM_NCDESTROY` (`snap.rs:154–157,375`, `platform/background.rs:60–66,343`, `handover.rs:85–105,198–200`). Background also uses a thread-scoped quiet counter, so test reentrant position changes across windows. `mdshared-app/src/single_mutex.rs:400–413` publishes one current HWND and supports republishing. Removing the handover entry discards that HWND's pending queue. Keep delivery alive when the published window closes, with a process-lifetime endpoint or a tested transfer. |

Native child and layer IDs already use process-wide counters (`host/children.rs:36`,
`host/layers.rs:142`). The async-file-dialog singleton (`platform.rs:57`) can remain process-wide
for mdfile. The clipboard writer already uses a private message-only HWND per writer thread
(`platform/clipboard_owner.rs:19–36`).

## Size and implementation order

PLAN.md §9 sizes are S ≈ one focused week with review, M ≈ two to three, L longer. The 2026-12-12
reading used days for its individual S/M labels. Its **4–5 weeks** and the earlier **toolkit L**
both describe the host-side effort. The earlier **mdfile M** is the separate integration below.
This estimate covers the several-window slice of W1b for Windows 1.0, including regression
coverage for the existing one-window host and a plain Linux winit smoke test. The toolkit's full
W1b roadmap row also covers other platform features. Multi-window GTK pump, IME and child
behavior is separate portability work for the optional `run_gtk` path.

| Work | Owner | Size |
|---|---|---:|
| Split loop state and window state. Route winit and AccessKit events, fold deadlines, share compatible Gfx caches, preserve `host::run(config, app)` for existing callers and handle per-window reveal, resize, close and release. Isolate a later-open failure to that request and clean up the partial window. | Toolkit | M |
| Add a window key on Cx and app callbacks, open and close commands, targeted and app-wide worker messages, per-window named timers, last-close policy and process notification fan-out. | Toolkit | S |
| Add a host example and routing, deadline and lifecycle checks. Inject a failure at each later-open stage (window, background and surface). Verify that the request returns an error, existing windows keep responding and painting, no partial HWND or window state remains and the next open succeeds. Run Windows coverage for DWM, mixed DPI, snap, background, children/IME, subclasses and two UIA trees, plus a plain Linux winit smoke test and host/API docs. | Toolkit | S |
| From M1, keep queue, journal, undo/history, settings and shared caches at process scope. Store tabs, panes, selection, focus and popups by window key. | mdfile | S across M1–M5 |
| When a window is open, apply the new-tab (default) or new-window setting to Win+E. Carry launch intent through handover and route `--open`/`--select` according to their own semantics. Preserve handover across window closure and test foreground grants. | mdfile | S |
| Add New window, Move tab to new window, close vs quit and per-window session/placement restore. | mdfile | S |
| Integrate each window's OLE drop target and shell registration with one taskbar identity. Cover queue/undo across windows and close the window that initiated an operation. | mdfile | S |

Toolkit M + 2×S is **L, 4–5 weeks**. Later-open failure isolation and its acceptance check fit in
the host lifecycle and test tasks already sized M and S. The three M6 mdfile tasks are **M, about 3 weeks** with
the state split done early. Deferring that split puts mdfile's W1b work in **L** and risks more
rework once queue, session and shell features depend on a single window.

**PLAN.md proposals:** Add the state split to M1. Start the toolkit branch alongside M4 or M5 and
make its Windows host checks a dependency of M6 integration. Keep the pre-1.0 second-process
behavior until M6 lands. Update risk 12 and the S6 row with the measured one-loop result and W1b
size. At M6 acceptance, add the cross-window queue/undo and handover-after-close checks and
inject a later-window open failure. Verify the existing windows stay live and the next open works.
Exercise both Win+E settings with a window already open, with new tab as the default. Keep the
Run box and the other launch routes as independent route-matrix cases.
