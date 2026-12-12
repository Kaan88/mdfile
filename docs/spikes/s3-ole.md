# S3: OLE drag and drop inside the toolkit's loop

**Status: prepared, not run.** Nothing in this page has been seen on Windows. What was done is a
desk study, a spike program in `spikes/s3-ole/` (steps for the run are in its README), and 32
unit tests of its platform-free logic that pass on Linux. The Windows modules `ole.rs` and
`defer.rs` have not been through a compiler (the `windows` crate does not build off Windows);
the rest of the spike was checked against the real toolkit on Linux with those two stubbed.

Task (PLAN.md §9, S3): in a copy of `app_skeleton`, winit's drop off, `OleInitialize`, our own
`IDropTarget` with position, `DoDragDrop` of two files to and from Explorer, a row lit under the
pointer. Done when both directions work, the window repaints during the drag, and we know what
the host had to expose. Risk 3 of the plan is behind it: a modal system loop on the UI thread.

Toolkit at `745a073` (paths below are under `crates/mdshared-ui/src/`). winit 0.30.13 is not in
`ref/`; it was read from Cargo's copy, paths under `platform_impl/windows/`.

## 1. Desk study

**How the host's loop runs.** `host::run` builds winit's `EventLoop` and calls `run_app`
(`host/run.rs:147`), control flow `Wait` (`:187`). An event reaches the application through
`window_event` (`:1626`) → `reduce` → `App::event`; a message from a thread through
`Proxy::send` (`host.rs:851`) → `user_event` (`:1577`) → `App::message`. Asking for a redraw
only records damage (`Cx::request_redraw`, `cx.rs:123`). The damage becomes a real frame in
`about_to_wait` (`run.rs:1774-1779`, `window.request_redraw()`), which winit sends when the pump
is about to sleep; then `RedrawRequested` (`:1166`) calls `frame` (`:1187`, `:937`) and, for an
expose, `present_all`. winit 0.30 on Windows holds back events that arrive during the
`RedrawRequested` handler (the host's own comment, `:1189-1196`).

**What the host does about files today.** winit's own drop target stays on. Its events are
`HoveredFile`, `DroppedFile`, one per file, with no position (`host.rs:381-384`: "winit does not
give one, and on Windows the system runs its own loop during the drag"). `Config::file_drop_points`
(`host.rs:730`, `host/file_drop.rs`) batches the files of a drop and reads the cursor at the
drop, which is as good as it gets without a target of our own. There is no `OleInitialize`,
`RegisterDragDrop` or `DoDragDrop` anywhere in the toolkit, Sprawl or markdown-viewer-rs. The one
piece of prior art is Sprawl's `DROPFILES` writer for the clipboard (`sprawl/crates/sprawl/src/win32.rs:384`).

**winit's own target** (`window.rs:1167-1196`): when `drag_and_drop` is true, which is the
default (`platform_impl/windows/mod.rs:49`), window creation calls `OleInitialize` and
`RegisterDragDrop`, and panics on `RPC_E_CHANGED_MODE` (`:1175`). Its handler (`drop_handler.rs`)
ignores the point (`:79-118`, `_pt`), answers `DROPEFFECT_COPY` always, and `QueryInterface` is
`unimplemented!()` (`:53-60`). It is revoked at `WM_DESTROY` (`event_loop.rs:1262`). The switch is
`WindowAttributesExtWindows::with_drag_and_drop(false)` (`platform/windows.rs:566`); the host
builds its attributes inside a `#[cfg(windows)]` block that already uses that trait
(`run.rs:1440-1456`, `with_undecorated_shadow`), so the host needs one line and a `Config` flag.
Without the flag, taking winit's target off from outside works too: `RevokeDragDrop`, then ours.

**COM apartment.** winit's own thread-local `CoInitializeEx(APARTMENTTHREADED)` (`window.rs:1440`)
and the toolkit's taskbar code (`taskbar/win.rs:76`, which tolerates `RPC_E_CHANGED_MODE`) are
both STA; `OleInitialize` is STA and returns `S_FALSE` when already initialised, so `register`
treats any success as ready. Only a multithreaded `CoInitializeEx` on the UI thread would break
it (`RPC_E_CHANGED_MODE`); none is in the toolkit's host path (`directwrite.rs:365` in an example
is not). Unchecked: `rfd` and a future WebView2 on the UI thread.

**Drop target callbacks.** For a drag from another process (Explorer), OLE calls our
`IDropTarget` by a message to the thread's OLE window. winit's pump wakes on any input
(`event_loop.rs:751-757`, `QS_ALLINPUT`), takes the message with `PeekMessageW` and
`DispatchMessageW` (`:408-421`), so the callback runs from the pump, **outside** any handler:
the host is not borrowed, nothing is held back. A callback cannot reach `&mut App`, so it writes
a shared view and sends a message through `Proxy`; the message arrives as the next loop turn.
So for a drag **in**, no "draw a frame now" is needed (inference from the source; to be seen).

**`DoDragDrop`'s own loop** (the drag **out**, and our own rows as target of it). Called from
`App::event`, it runs inside winit's event handler. Then (a) every event winit receives is
buffered until the handler returns (`event_loop/runner.rs:160-166`, `:208-222`): user events
(`event_loop.rs:2533-2540`, a placeholder is buffered), resizes, everything; (b) `WM_PAINT` is
not turned into `RedrawRequested`: winit notices it is inside a handler, marks the window,
validates it and posts another paint request (`event_loop.rs:1276-1296`), which the nested loop
may dispatch again at once (a CPU cost to measure); the guard is what keeps `RedrawRequested`
from reaching the already-taken handler, which would panic (`runner.rs:232`, "event handler is
re-entrant"); (c) the host's `about_to_wait` does not run, so damage is never turned into a
redraw request. Result expected: a frozen window until the drop, then everything at once. The
host's own comment about `RedrawRequested` holding events back is the same mechanism.

**How a frame could be drawn from inside a callback.** `Host::frame` (`:937`) needs the host and
the application, both borrowed by the call that started the drag (`Host::call`, `:511`:
`f(&mut self.app, &mut cx)`). A callback that draws would alias them: it needs `unsafe` (new
files with `unsafe` must be listed in `.github/unsafe-allowed.txt`) and a token that says "the
host is inside a modal call". Three ways out, in the order the spike prefers:

1. **Do not run `DoDragDrop` inside a handler.** winit does this for its own window drag:
   `drag_window` does not start the system's move loop, it posts `WM_NCLBUTTONDOWN`
   (`window.rs:492-519`), so the loop starts from the pump. Likewise the application hands the
   host a closure (`Cx::run_modal`); the host runs it from the pump, via winit's
   `with_msg_hook` (`platform/windows.rs:212-244`; the hook sees every message before it is
   dispatched, outside the handler) and a private thread message. While the closure's nested
   loop runs, winit dispatches the window's messages to the host live, as it does in the
   system's own size and move loops: `user_event`, `RedrawRequested` and `frame` all run, with
   the host unborrowed. No `unsafe`, no aliasing. The result comes back as a message. The spike
   stands in for the hook with a window subclass (`defer.rs`). One more host change is needed
   (item 4 below): damage becomes a frame only at `about_to_wait`, so the host must also ask for
   the redraw at the end of `call` when damage is waiting (the spike does it by hand in
   `frame_please`).
2. **Own the pump while a drag runs** (the plan's fallback, risk 3). The toolkit already has a
   host that drives winit with `pump_app_events` (`host/gtk_loop.rs:12`, `:56`). On Windows the
   same would put `DoDragDrop` at the top of the loop, with the host in a `RefCell` the callbacks
   borrow to pump. Sound in safe Rust, but it changes the run loop on Windows for every
   application.
3. **A "draw a frame now" entry** (`FrameNow`), called from the callbacks inside a
   handler-run `DoDragDrop`: needs the `unsafe` re-entry above. The spike has the hook points
   (`Hooks::frame_now`, called after each OLE call and from `QueryContinueDrag`), and a stand-in
   that does nothing and counts its calls, only to show with `--inline` what is lost without it.

## 2. What the spike is

`spikes/s3-ole/`, its own Cargo project (toolkit by git at the pinned rev; Windows-only
dependencies). `cargo test` (any system): `rows` (hit test), `effect` (Ctrl copies, Shift moves,
Alt or Ctrl+Shift links, the source's allowed set, the default), `drag` (the drop target's state
over `DragEnter`, `DragOver`, `DragLeave`, `Drop`, with the rows to repaint), `source` (the drag
threshold; the press given up after `DoDragDrop`), `hdrop` (`DROPFILES` built and read back,
including bad blocks), `coords`. Windows: `ole.rs` (`OleInitialize`, `IDropTarget` with
`#[implement]`, `IDataObject` with `CF_HDROP` and a private "own drag" format, `IDropSource`,
`DoDragDrop`), `defer.rs`, `app.rs`, `hooks.rs`, `proposed.rs`. Two modes: `Deferred` (way 1,
the default) and `--inline` (the baseline).

## 3. Proposed host additions (a short list for a toolkit branch)

| # | Addition | Why | Spike's stopgap |
|---|---|---|---|
| 1 | `Config::os_drag_and_drop(bool)`, default on; off calls `with_drag_and_drop(false)` (`run.rs:1454`) | winit's target answers COPY at no position and panics on a foreign apartment; ours needs the window free | `RevokeDragDrop` after the window exists (`proposed::release_winit_drop_target`); works, leaves winit's handler alive but unregistered |
| 2 | `Cx::hwnd() -> Option<isize>` (the host has `run::hwnd`, `run.rs:308`, `pub(super)`) | `RegisterDragDrop`, `ScreenToClient` | `raw-window-handle` on `Cx::window()` (`cx.rs:361`); no change needed |
| 3 | `Cx::run_modal(f) -> ()`: run `f` from the pump outside every handler, send its result back as a message; afterwards the host does what a lost focus does for input it cannot have seen (`PressLost` for held buttons, the pointer state, damage for the whole window). Windows via `with_msg_hook` and a thread message; elsewhere the closure runs after the handler returns | `DoDragDrop`, and later a native menu or dialog, must not run inside winit's handler | `defer.rs`: a window subclass and a posted message |
| 4 | At the end of `Host::call` (and `user_event`), when damage is waiting and no frame is asked for, ask the window for one, instead of leaving it to `about_to_wait` | `about_to_wait` does not run while a system loop runs; messages arrive and nothing draws | `frame_please` in `app.rs`: `cx.window().request_redraw()` in each message handler (it also makes the host present the whole window each time, an expose) |
| 5 | Only if a drag must run inside a handler: `Cx::modal(f)` and a `FrameNow` handle that draws the damage and presents, honoured only inside `modal` | the aliasing re-entry above | None: no-op stand-ins that count (`proposed::CxModal`, `hooks::FrameNow`) |
| 6 | Optional, for the host to own the target: `host/ole.rs` registers the `IDropTarget` itself and sends `Event::DragEnter/Over/Leave/Drop` with the point, keys, allowed effects and an owned list of paths; the application answers the effect. It would replace `file_drop_points` on Windows | the application writes no COM; every application gets positions | The spike's `ole.rs` is that code on the application's side; it moves into the host unchanged |

Items 1, 2, 4 are small. 3 is the real piece. Items 1, 3 and 4 are now worked out as a
toolkit patch, checked against winit's source: see `s3-drag-out.md`. If the run shows way 1 does not keep the window
alive (the nested loop does not dispatch paints or user messages to winit), 5 or the owned pump
(way 2) is the answer, and the plan's wording for risk 3 stands.

## 4. What is unchecked

- Everything on Windows: no build, no run. `ole.rs` and `defer.rs` never compiled.
- Whether `DoDragDrop`'s loop dispatches `WM_PAINT` and the thread's user message to winit at
  all (way 1 rests on it), and how often, and the CPU cost of the inline baseline.
- That a drag from another process calls our target from the pump with the host unborrowed (read
  from the source, not seen), and that `ticks`/`frames` keep moving during it.
- Position at 125%, 150%, 200% and on a monitor left of the primary (`ScreenToClient` and the
  scale are used as `file_drop_points` does, but never run).
- winit capturing the mouse on the press, then `DoDragDrop` taking it; whether a stray release
  or hover arrives afterwards (the app gives its press up by hand).
- Explorer's acceptance of a data object with only `CF_HDROP` and a private format: no shell ID
  list, no `Preferred DropEffect`, no drag image (`IDragSourceHelper`), no `CF_FILEDESCRIPTOR`.
  A move to the same drive: Explorer does the move itself; "moved" is not reported back (PLAN
  §3.7 wants a move reported as a copy until the move has completed).
- Right-button drags and their menu; Esc (coded in `QueryContinueDrag`, not seen); several
  windows; drags from an elevated process; very large drops; non-file data and virtual files.
- Toolkit rules the host change would meet: the unsafe allow-list for any new file with
  `unsafe`; the `file_drop_points` path staying as it is with the new flag off.
- `with_msg_hook` as the host's way in (way 1's host form): not tried; the spike used a window
  subclass instead.

## 5. Result (to fill in after the Windows run)

Date, machine, Windows build, display scale, Explorer elevated or not:

| # | Check | Deferred (default) | `--inline` | Notes |
|---|---|---|---|---|
| 1 | Builds without changes (else: the errors) | | | |
| 2 | In from Explorer, two files: row lit under the pointer, moves with it | | | |
| 3 | Effect word follows Ctrl, Shift, Alt | | | |
| 4 | Leaving the window puts the light out; Esc before the drop | | | |
| 5 | Drop on a row; drop on the empty space: both files logged, names right | | | |
| 6 | Window repaints during the drag in (`ticks`, `frames` advance) | | | |
| 7 | One file, a folder, accented and emoji names | | | |
| 8 | Text or a non-file from an editor or browser: no light, no drop | | | |
| 9 | Out to an Explorer folder, same drive and other drive (Ctrl copies): both files arrive | | | |
| 10 | Out to the desktop: both files arrive | | | |
| 11 | Out to a text editor, a mail window, a browser upload | | | |
| 12 | Out onto our own rows: rows light during the drag, or only after | | | |
| 13 | Frames drawn during a drag out (log line) | | | |
| 14 | Ticks that arrived during a drag out (log line) | | | |
| 15 | CPU use of the process during a long drag out | | | |
| 16 | After a drag: no stuck press or hover; click, caption buttons work | | | |
| 17 | Esc during a drag out cancels (`cancelled` in the log) | | | |
| 18 | Position right at 150% and 200%; on a second monitor | | | |
| 19 | From an elevated program | | | |
| 20 | `OleInitialize` result (`RPC_E_CHANGED_MODE` or fine); our target registered | | | |

Verdict (both directions work / the window repaints during the drag / what the host had to
expose), and what changes in PLAN.md: *to be written after the run.*
