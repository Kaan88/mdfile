# S6: several windows in one process

Spike S6 of M0 (PLAN.md §9; risk 12 in §8). Code: `spikes/s6-windows/` (throwaway). Toolkit read
at the pinned commit `745a073`. Date: 2026-12-10.

**Result.** A second `host` window cannot be had from outside the toolkit: `host::run` makes
winit's event loop, and winit allows one per process. But the same loop can run several windows
with the toolkit's pure pieces, and that was shown on Linux. W1b is a refactor of `host/run.rs`
plus a small API, not new technology. Sized below: toolkit **L** (M + 2×S), mdfile **M** (3×S,
tasks 5–7) once task 4 is done in M1–M5; counted with task 4 it would be L.

## What was run, and what was not

Run (Linux container, Xvfb 1180×280, release build, `sh spikes/s6-windows/run.sh`). The script
unsets `WAYLAND_DISPLAY` and `WAYLAND_SOCKET` (winit prefers Wayland when they are set, so the
windows could open on a real desktop instead of Xvfb), checks every step's exit status and exits
1 naming the failed steps. Each binary checks its own result and exits 1 when it is not the
expected one. Checked by simulating each failure (no `xvfb-run`, each of the four steps failing):
the script exits 1 every time.

- `twice`: `host::run` called a second time after the first window exited returns
  `Err(RecreationAttempt)`. Called from a second thread while the first window is open: the
  same error. Measured, both modes. Each mode asserts that the first window really started
  (its `App::start` ran) and its `host::run` returned `Ok`, and that the second call gave
  `RecreationAttempt` without starting a window. In the thread mode the second thread waits for
  a signal from the first window's `start`, not a fixed delay: winit marks the loop as created
  before the platform part succeeds, so a first run that failed to initialize would also make
  the second call give `RecreationAttempt`. (This happened once here: with `libxkbcommon-x11`
  missing the first run panicked, and the checks reported it as a failure.)
- `windows`: one winit loop, a map `WindowId → window state` (window, softbuffer surface,
  bitmap, its own `Animator`, its damage and timer), **one `Gfx` shared by every window**
  (`Painter::new(bmp, gfx, scale)` takes it per draw). Windows A and B open at start; C opens
  at 1 s from a message sent through the loop's proxy by another thread (how "Win+E: new window"
  would arrive); A closes at 3 s and B and C keep animating; the loop exits when the last window
  closes. The loop's one wake-up is the earliest deadline of all windows. Measured: it works;
  A, B and C drew 58, 96 and 76 frames. Screenshot: `s6-windows.png` (three windows, one process).
- Memory (VmRSS, one run each, small text, so only a rough sign): with three windows open,
  15.0 MiB with one shared `Gfx`, 18.2 MiB with a `Gfx` per window as `host::run` keeps it today:
  3.2 MiB less with one shared `Gfx` in this run (a rerun after the review fixes gave 14.8 and
  17.8 MiB). Nothing here says how the difference grows with real content. Font enumeration is
  already shared per thread by the toolkit (`mdshared-text/src/fonts.rs:3`), so a `Gfx` per
  window repeats only its caches and font context clone, not the enumeration.

Not run: anything on Windows. Not tested: DWM shadow and corners per window, snap layouts,
UI Automation with two windows, native children, composition layers, the background mode, OLE
drop targets, focus moving between two windows, the window-procedure subclasses. The blockers
below come from reading the code, not from running it on Windows. The sizes are estimates.

## Blockers (file:line at `745a073`, in `crates/mdshared-ui/src/` unless named)

1. **One event loop per process.** `host/run.rs:134-153` builds the `EventLoop` inside `run`;
   winit refuses a second (`winit-0.30.13/src/event_loop.rs:69,118`, never reset off the web).
   The doc says so: `host.rs:172`, `host/run.rs:131-132`. This is the hard one: a window per
   thread does not help either (measured).
2. **The host holds one of everything.** `host/run.rs:62-115`: `win: Option<Win>` (66), `gfx`
   (67), `anim` (68), `timers` (70), `st: Shared` (79, which holds damage, deadlines, focus,
   size, IME, children, presents, layers: `host/cx.rs:31-96`), `cursor` (81), `frost` (82),
   and the pointer, clicks, held buttons and drops. `resumed` makes a window only if there is
   none (`host/run.rs:1431`).
3. **Events are not routed by window.** `window_event` ignores the `WindowId` except to check a
   press (`host/run.rs:1626-1640`); every method starts `let Some(win) = self.win.as_mut()`
   (`host/run.rs:555, 675, 805, 911, 941, 979, 1133, 1631`). The accessibility event drops
   `e.window_id` (`host/run.rs:1608`).
4. **The API has no window identity.** `App` (`host.rs:417-530`) and `Cx` (`host/cx.rs:98-112`)
   have no window key, no "open a window" and no "close this window"; `Cx::exit`
   (`host/cx.rs:758`) ends the whole loop (`host/run.rs:1572, 1582, 1621, 1678, 1763`). `Wake`
   (`host.rs:806`) and `Proxy` (`host.rs:836`) carry no target window.
5. **One window's schedule.** `about_to_wait` (`host/run.rs:1685-1789`) folds one window's
   deadlines into `ControlFlow` and asks one window for a redraw (1779). The "size asked for
   during a frame" turn (`Wake::Turn`, `host/run.rs:1202`) and the hidden first frame
   (`reveal`, 592) are per window but written for one.
6. **Process-wide watchers replaced per window.** `platform::watch_motion_reduced` and
   `watch_contrast` keep one callback, replaced by each call (`platform.rs:495, 608-617`); the
   host calls them in `resumed` (`host/run.rs:1566-1571`). A second window would take the wake
   from the first. The host must register once and tell every window.
7. **Per-window costs to decide.** Each window gets its own `Gfx` (`host.rs:792`, `gfx_for`):
   its own caches and a clone of the thread's font context (the enumeration itself is shared
   per thread); sharing is measured above. With `layers`, each window makes its own Direct3D 11
   and DirectComposition device (`host/layers.rs:64`); mdfile does not use layers, so this can
   wait. `platform.rs:57` allows one async file dialog per process, not per window: acceptable.

Already fine for several windows (read, not run): the snap-layout subclass and the background
subclass keep a list per HWND (`snap.rs:154-157`, `platform/background.rs:60-66`); child ids
and layer ids come from process-wide counters (`host/children.rs:36`, `host/layers.rs:142`);
`Painter` takes the `Gfx` per draw, so one can serve every window on the UI thread.

## Task list for W1b

Sizes as PLAN.md §9: S about a week of focused agent work with review, M two to three.
**T** is toolkit work on a branch of markdown-shared-rs; the rest is mdfile.

| # | Task | Who | Size |
|---|---|---|---|
| 1 | Split `Host` into the process part (loop, proxy, one shared `Gfx` per distinct `Config::fonts` (a window with other fixed fonts needs its own), watchers) and a per-window part (`Win`, `Shared`, `Animator`, cursor, frost, pointer, clicks, drops, a11y, children); a map by `WindowId`; route every winit and AccessKit event by id; one `ControlFlow` from all windows' deadlines; reveal, resize turn and release per window; `Config::release_when_hidden` must not clear a shared `Gfx`'s caches while another window drawing with it is still visible (release only when every window sharing it is hidden). Keep `host::run(config, app)` working unchanged for one-window apps | T | M |
| 2 | The API: a `WindowKey`; `Cx::window_key`, `Cx::open_window(Config)`, `Cx::close_window`; `App::message` and named timers with an optional window; the rule for the last window (end the loop, or stay for a tray); `Cx::exit` still ends all. Fan the contrast, motion and theme watchers out to every window (blocker 6) | T | S |
| 3 | Windows checks with two windows: DWM shadow, corners and dark title mode, snap layouts, background mode, native children, child focus, IME, UIA (two adapters, Inspect and Narrator). An example `host_windows` (two windows, one opened by a message, one closed) run headless on Windows and Linux, and tests for routing, deadlines and close; docs (`host.rs` header, PORTING, ROADMAP W1b row) | T | S |
| 4 | Keep process state apart from window state from M1 on: the queue, journal, undo, history, settings, icon cache, pool and helper are the app's; tabs, panes, focus, selection and popups are a window's, in a map by window key from the first commit. Then W1b plugs in. Retrofitted in M6 instead, this is L | mdfile | S (spread over M1–M5) |
| 5 | Hand-over and Win+E: the running instance takes `--open`/`--select`, and a launch with no arguments (plain Win+E, the taskbar icon), and opens a tab in the last active window or a new window per the setting; hand-over keeps working after the window that was published to `single_mutex` and given `handover::listen` closes (publish and listen on another window, or on a window that lives as long as the process); the launcher grants foreground (`AllowSetForegroundWindow`) so the window comes in front | mdfile | S |
| 6 | Window commands and session: New window (Ctrl+N), Move tab to new window, close window vs quit (with operations running), several windows saved and restored, placement per window (`window_state`), cascade | mdfile | S |
| 7 | Per-window shell integration: OLE drop target per window (S3), a registered shell window per window for "show in folder" (S2), one AppUserModelID so the taskbar groups them; then the two-window tests: an operation started in one window shows and undoes in the other, close the window that started it, UIA script over both | mdfile | S |

Totals: toolkit M + 2×S, about 4 to 5 weeks: L under PLAN.md §9 (L is more than M's two to
three weeks), which matches the roadmap's L. mdfile: tasks 5–7 are 3×S, about three weeks, so M,
provided task 4 is done beforehand in M1–M5 at little cost. With task 4 counted, or retrofitted in
M6, it is about four weeks or more: L.

**For the plan** (suggested, not changed here): M6 is sized M→L and already holds the handler
switch, the installer and the accessibility pass. Starting toolkit tasks 1–3 on a branch
alongside M4 or M5, rather than at the start of M6, keeps 1.0 from waiting on them. Task 4 is a
rule for M1's code, worth one line in M1.
