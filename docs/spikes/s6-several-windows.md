# S6 several windows: the blockers, by reading

**Status:** done by reading the code; **no second window was opened.** Read 2026-12-12: the
toolkit at the pin `745a073`, `crates/mdshared-ui/src/host.rs` and `host/` (citations below are
under `crates/mdshared-ui/src/`). Opening two windows would need a display (and, for the numbers
that matter, Windows), and the reading already shows it can't work without host changes.

## Why one window today

The host says so itself: "Deliberately not here: tabs and several windows" (`host.rs:172`), and
roadmap row W1b (open, size L, high risk) holds the work. What stops a second window:

| Where | What | Kind |
|---|---|---|
| `host/run.rs:131-147` | `run` builds the one `EventLoop` and runs it; documented "once per process" (winit allows one loop per process) | Hard: both windows must share one loop |
| `host/run.rs:61-112` | `Host` holds one app, one `win`, one `Shared`, one `Gfx`, animator, timers and input state; no map by window id | Hard |
| `host/run.rs:1430` | `resumed` returns if a window exists; windows are made only from the start-up `Config` | Hard: nothing can open a window later |
| `host/run.rs:1626-1680` | `window_event` ignores which window an event is for | Hard |
| `host/cx.rs:758` | `Cx::exit` ends the loop: closing a window ends the process | Hard |
| `host.rs:417-530` | No `App` method is told which window | Hard (API) |
| `host.rs:836-853` | `Proxy` messages from workers carry no window | Hard (API) |
| `host/run.rs:1685-1789` | `about_to_wait` computes one deadline and one `ControlFlow` | Hard: must become the earliest over all windows |
| `platform.rs:495`, `608` | The motion and contrast watches are process statics "replaced by each watch"; each `resumed` registers again | Hard: a second window would steal the first one's wake |
| Surface, bitmap, shadow, a11y adapter and tree, `Shared`, animator, timers, cursor, drops | Per-window state | Duplicate per window |
| `Gfx` (fonts, glyph caches) | One per host | Share one (cheaper) or duplicate |

## W1b, sized (S ≈ a day, M ≈ a few days)

1. **M** Split `Host` into the loop part (app, proxy, system watches) and a per-window state keyed by window id (`host/run.rs`).
2. **S** A window id given to every `App` method and on `Cx`. Recommended: one `App` with window ids rather than one `App` per window, because mdfile's queue and undo history are shared.
3. **M** `Cx::open_window(Config)`, made in the next handler that has the active loop, with its own start and hidden first frame.
4. **S** `Cx::close_window()`; `exit` keeps meaning "end the loop", with an option to end when the last window closes.
5. **S** Worker messages addressed to a window, or app-wide with the app routing them.
6. **S** Route window events and redraws by id.
7. **S** One deadline over all windows; timers fired per window.
8. **S** Register the motion and contrast watches once per loop and fan out.
9. **M** One accessibility adapter and tree per window, with window ids on its wake-ups.
10. **S** Decide shared or per-window `Gfx`, and `release_when_hidden` per window.
11. **M** `run_gtk` (Linux) with several windows: its pump, children, input method and focus.
12. **M** Tests, an example with two windows, and the docs (host, PORTING, CATALOGUE, ROADMAP).

About 7 S + 5 M: **roughly four to five weeks of agent work**, which agrees with the roadmap's L.
It is toolkit work, so it goes on a toolkit branch that mdfile pins (PLAN §6, row 16). Nothing
found makes it impossible; PLAN's order (a second process per window until M6, W1b at M6's start)
still holds.

## Not run

Opening two windows in one process, on any system. The first real check is task 12's example.
