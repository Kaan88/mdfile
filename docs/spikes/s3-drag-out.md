# S3 follow-up: starting a drag out without freezing the window

**Status: designed and prototyped, not run.** This page follows `s3-ole.md`. That page found
that `DoDragDrop`, called from inside one of the host's callbacks, should freeze the window
until the drop. Its preferred fix is to start the drag from the message pump instead (way 1,
`Cx::run_modal`). This page does three things:

- checks way 1 against winit 0.30.13's source;
- tightens the host design;
- gives a working patch for the toolkit (`spikes/s3-ole/host-patch/run-modal.patch`, against
  `745a073`).

Nothing here was seen on Windows.

## 1. Way 1 checked against winit's source

Paths are under winit 0.30.13's `src/platform_impl/windows/`.

- **Why a drag inside a callback freezes.** `runner.rs` `call_event_handler` takes the
  handler out while it runs. `should_buffer()` is "the handler is out". `send_event` buffers
  every event while it is out. The `WM_PAINT` arm (`event_loop.rs:1276`) sends
  `RedrawRequested` only when it is not. So a system loop started inside a callback gets no
  input, no user events and no frames until it returns. This confirms `s3-ole.md`.
- **Why the same loop started from the pump does not freeze.** The pump
  (`dispatch_peeked_messages`, `:389`) dispatches with the handler in place. Code run from
  inside that dispatch sees `should_buffer() == false`, as do the messages its own nested
  loop dispatches. So:
  - `WM_PAINT` becomes `RedrawRequested` and the host draws;
  - a `Proxy` message (`USER_EVENT_MSG_ID` on the thread target window, `:2533`) reaches
    `user_event` live.

  This is the state the system's size and move loops already run in.
- **Mouse capture is fine.** winit counts its captures. When another window takes capture
  (`DoDragDrop` does), `WM_CAPTURECHANGED` resets the count to 0 (`:1927`). So no capture is
  left stuck after a drag.
- **What still goes stale.**
  - The release of the pressed button never reaches winit (the drag loop takes it).
  - Modifier changes during the drag may not reach winit, because OLE reads the keys itself.
  - `about_to_wait` does not run until the loop ends. Damage is not turned into a redraw, and
    timers and animations do not fire.
- **Not checked, and not checkable from the source.** Does `DoDragDrop`'s own loop dispatch
  posted and paint messages to our window? Way 1 rests on this. Windows' own windows repaint
  during an OLE drag, which suggests it does, but only the run on Windows can show it (row 13
  of the S3 result table).

## 2. The host design, tightened

`Cx::run_modal(f: impl FnOnce() -> M + 'static) -> bool` runs `f` once the current callback
has returned, outside every host callback. What `f` returns goes to `App::message`.

Three changes from the sketch in `s3-ole.md` §3:

1. **A chained window procedure, not `with_msg_hook`.** The hook sees only the messages
   winit's own pump takes (the toolkit's `handover.rs` notes the same limit). A thread message
   dispatched by any other loop, such as a size or move loop in progress, would be lost. A
   message to the window is run by whichever loop dispatches it. The procedure is chained
   with `SetWindowLongPtrW`, as `handover.rs` and `snap` already do, the first time
   `run_modal` is used. An application that never calls it is unchanged.
2. **A guard against running inside a callback.** The host counts its own callbacks: each
   `ApplicationHandler` method takes a `Busy` guard. Sometimes the message is dispatched while
   a callback is running, for example by a loop that something started inside a callback.
   Then it is posted again rather than run. So the work never runs where it would freeze the
   window.
3. **Frames during the loop do not cost an expose.** The spike's stopgap, `frame_please`,
   calls `window.request_redraw()` itself. The host then counts the frame as one the system
   asked for and presents the whole window, every time. The host form asks only while
   `run_modal`'s work runs, and it sets `requested` first, so a frame draws and presents the
   damage only.

When the work returns, the host sends itself `Wake::ModalEnded` before the result:

- `PressLost` for each press it told the application of (the macOS menu path already does
  this, with `menu_closed`);
- damage for the whole window.

`Config::os_drag_and_drop(false)` (item 1 of `s3-ole.md` §3) is in the same patch. It is one
line at window creation.

**Left out on purpose:**

- Timers and animations during the loop. `about_to_wait` would have to be split so that its
  timer half can run from a `WM_TIMER`. A drag needs none of it, because the drop target's
  light is driven by messages. Worth doing if a native menu or dialog later needs animation
  behind it.
- Modifier resync after the loop.
- A `Cx::hwnd()`.

## 3. The prototype

`spikes/s3-ole/host-patch/run-modal.patch` applies to markdown-shared-rs at `745a073`, in a
scratch copy and not in `ref/`. It touches 5 files and adds about 340 lines, 280 of them in the
new `host/modal.rs`:

| File | Change |
|---|---|
| `host/modal.rs` (new) | `Cx::run_modal`, `Busy`, `running()`, the chained procedure and the re-post guard (Windows); off Windows the work runs at the end of the call; 3 unit tests |
| `host/run.rs` | `Busy` in `resumed`, `user_event`, `window_event`, `about_to_wait`; `after()` asks for the frame while the work runs and hands queued work to the pump; `Wake::ModalEnded`; `with_drag_and_drop` |
| `host.rs` | `mod modal`, `Wake::ModalEnded`, `Config::os_drag_and_drop` |
| `host/cx.rs` | `Shared::modal` |
| `.github/unsafe-allowed.txt` | `host/modal.rs` (it has `unsafe` for the Win32 calls) |

**Verified here (Linux):**

- `cargo check` and `cargo clippy -p mdshared-ui --features host`: clean.
- `cargo fmt`: applied.
- `cargo test -p mdshared-ui --features host --lib host::`: 386 passed, the 3 new ones among
  them.

**Not verified:**

- The `#[cfg(windows)]` half of `modal.rs`, and the `with_drag_and_drop` line, have not been
  compiled. No cross-compile was done, per the repo rules.
- Nothing has run on Windows.

**How the spike would use it.** In `app.rs`, `Mode::Deferred` becomes:

```rust
let queued = cx.run_modal(move || {
    Msg::DragEnded(ole::start_drag(&[a.as_str(), b.as_str()], hooks).map(|r| r.describe()))
});
```

This replaces `defer::run_later`, `frame_please` and the hand-made press reset. The snippet follows PR #3's `app.rs`. After PR #5, `Msg::DragEnded` also carries the `During` counts snapshotted inside the closure, and that stays as it is. Point the spike's `mdshared-ui`
dependency at the patched checkout with `path = ...` for that run. Until the S3 run shows way 1
works, the spike keeps its own `defer.rs` (same idea, a window subclass). A failure there
then cannot be blamed on the patch.

## 4. What the Windows run decides

- **Row 13 of the S3 table shows frames during a drag out in `Deferred` mode.** Way 1 holds.
  Offer the patch to the toolkit (with its `docs/CHANGES.md` entry), and PLAN.md risk 3 can
  say "solved by `run_modal`".
- **No frames.** The nested loop does not dispatch to winit. Way 2 (own the pump) or way 3
  (`FrameNow`) from `s3-ole.md` is next, and the plan's wording for risk 3 stands.
