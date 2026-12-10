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
   Then the work stays queued, marked, and the message is posted once more when the outermost
   `Busy` ends. It is not posted again at once: a nested loop would take it again at once,
   ahead of the input and paints it needs to end (posted messages come first), and spin. So
   the work never runs where it would freeze the window, and never starves the loop.
3. **Frames during the loop do not cost an expose.** The spike's stopgap, `frame_please`,
   calls `window.request_redraw()` itself. The host then counts the frame as one the system
   asked for and presents the whole window, every time. The host form asks only while
   `run_modal`'s work runs, and it sets `requested` first, so a frame draws and presents the
   damage only.

After review (PR #6):

4. **One slot, from accept to end.** `run_modal` answers false while work is queued, waiting
   for its message, or running. Before, the slot was free between the hand-over to the pump
   and the run, so a second request in the same input event (`App::raw`, then `App::event`)
   replaced the first.
5. **Scheduled before it answers.** `run_modal` chains the procedure and posts the message
   itself, and answers false if either fails, so `true` is never a promise it cannot keep.
   Once it has answered true, exactly one answer follows: the work's message, or
   `Event::ModalDropped` (new) if the work goes unrun after all (the window went, or the
   deferred post failed), or the work's panic.
6. **Queued work asks for frames too.** `after()` asks for the frame while work is queued as
   well as while it runs: the message can be dispatched before `about_to_wait`, and damage
   from the call that queued the drag would wait for the drop.
7. **A panic does not abort.** The work catches its own panic inside the window procedure,
   where it cannot unwind, keeps it, and sends `Wake::ModalPanicked`. The host raises it again
   from that callback, where winit catches it and raises it from `run`, as with any callback.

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
scratch copy and not in `ref/`. It touches 5 files and adds about 615 lines, about 500 of them in
the new `host/modal.rs` (half of those are tests):

| File | Change |
|---|---|
| `host/modal.rs` (new) | `Cx::run_modal`, `Busy`, `running()`, `occupied()`, the one slot, the chained procedure, the deferred re-post (Windows), the caught panic; off Windows the work runs at the end of the call; 9 unit tests |
| `host/run.rs` | `Busy` in `resumed`, `user_event`, `window_event`, `about_to_wait`; `after()` asks for the frame while work is queued or runs; `Wake::ModalEnded`, `ModalDropped`, `ModalPanicked`; `with_drag_and_drop` |
| `host.rs` | `mod modal`, the three `Wake`s, `Event::ModalDropped`, `Config::os_drag_and_drop` |
| `host/cx.rs` | unchanged (an earlier version kept the work in `Shared`) |
| `.github/unsafe-allowed.txt` | `host/modal.rs` (it has `unsafe` for the Win32 calls) |

**Verified here (Linux):**

- `cargo check` and `cargo clippy -p mdshared-ui --features host`: clean.
- `cargo fmt`: applied.
- `cargo test -p mdshared-ui --features host --lib host::`: 392 passed, the 9 of `modal`
  among them. The new ones cover review findings 1 (a second request refused while the first
  is queued or running), 2 (a message during a callback waits for the outermost end, and is
  not posted again by inner ones), 3 (work dropped unrun says so once) and 5 (the kept panic).
  Finding 4 (the redraw condition) has no test of its own.
- `git apply --check` of the patch on a clean `745a073`: applies.

**Not verified:**

- The `#[cfg(windows)]` half of `modal.rs`, and the `with_drag_and_drop` line, have not been
  compiled. No cross-compile was done, per the repo rules.
- Nothing has run on Windows.

**How the spike would use it.** In `app.rs`, `Mode::Deferred` becomes:

```rust
let queued = cx.run_modal(move || {
    Msg::DragEnded(ole::start_drag(&[a.as_str(), b.as_str()], hooks).map(|r| r.describe()))
});
if !queued {
    self.run = None; // not started: free for the next drag (PR #5's rule)
}
```

and `Event::ModalDropped` also clears `self.run`, so a drag that never starts cannot hold it
for good. This replaces `defer::run_later`, `frame_please` and the hand-made press reset. The snippet follows PR #3's `app.rs`. After PR #5, `Msg::DragEnded` also carries the `During` counts snapshotted inside the closure, and that stays as it is. Point the spike's `mdshared-ui`
dependency at the patched checkout with `path = ...` for that run. Until the S3 run shows way 1
works, the spike keeps its own `defer.rs` (same idea, a window subclass). A failure there
then cannot be blamed on the patch.

## 4. What the Windows run decides

Row 13 alone is not enough: an incidental repaint (the system's own, after an expose) can count
a frame while the application's messages are still held back, and the spike as it stands asks
for its frames itself (`frame_please`), around the host code under test. Way 1 holds only if
all of these are seen, in `Deferred` mode:

1. **Frames keep coming during the drag**, not one or two: the frame counter rises steadily
   while the pointer moves over the window and while it stays still, for a drag of at least
   five seconds.
2. **Proxy messages arrive live**: the worker's ticks rise during the drag, not in a burst at
   the drop.
3. **The highlight follows the pointer over the window's own rows**, drag in and out of the
   same window, frame by frame.
4. **With the patched toolkit and without `frame_please`**: the spike's `mdshared-ui` pointed
   at the patched checkout (`path = ...`), its `Mode::Deferred` on `cx.run_modal`, and every
   `frame_please` call removed, so the frames come from the host's own redraw request.
5. **With the ticks turned off**: the same drag with the worker's 100 ms tick disabled, so
   no message wakes the loop by chance, and the highlight still follows. This is the test of
   the redraw request for damage asked for in the call that queues the drag (review finding 4).

Then:

- **All five hold.** Way 1 holds. Offer the patch to the toolkit (with its `docs/CHANGES.md`
  entry), and PLAN.md risk 3 can say "solved by `run_modal`".
- **1–3 fail with the spike's own `defer.rs`.** The nested loop does not dispatch to winit.
  Way 2 (own the pump) or way 3 (`FrameNow`) from `s3-ole.md` is next, and the plan's wording
  for risk 3 stands.
- **1–3 hold but 4 or 5 fails.** The idea holds and the patch is wrong: fix it before offering
  it.
