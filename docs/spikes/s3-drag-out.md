# S3 follow-up: starting a drag out without freezing the window

**Status: built and smoke-started on Windows.** The [S3 result](s3-ole.md#5-windows-result)
records the startup probe. The interactive conditions in §4 still need the owner. The desk study
predicted that `DoDragDrop` inside a host callback would freeze the window until the drop. The
patch uses `Cx::run_modal` to start the drag from the message pump (way 1). It is in
`spikes/s3-ole/host-patch/run-modal.patch`, against `745a073`.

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

1. **A window subclass.** The winit hook sees only the messages
   winit's own pump takes (the toolkit's `handover.rs` notes the same limit). A thread message
   dispatched by any other loop, such as a size or move loop in progress, would be lost. A
   message to the window is run by whichever loop dispatches it. The first call to
   `run_modal` installs the Windows subclass with `SetWindowSubclass`. On
   `WM_NCDESTROY`, it removes its own callback with `RemoveWindowSubclass` and
   forwards destruction with `DefSubclassProc`, preserving the rest of the chain.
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
scratch copy and not in `ref/`. It touches 5 files and adds about 615 lines, about 550 of them in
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

The Windows release build compiles the Windows branch, and the startup probe dispatches a closure
through it. The nested OLE drag still needs the owner.

The spike’s patched manifest, `spikes/s3-ole/patched/Cargo.toml`, points at the local toolkit
checkout. `Mode::Deferred` queues through `Cx::run_modal`. `Event::ModalDropped` and a refused
queue clear the spike’s drag state. `Msg::DragEnded` carries counts taken around the OLE call.
The patched variant uses the host’s damage and press-loss handling. Build and drag commands
are in the [spike README](../../spikes/s3-ole/README.md).

## 4. What the Windows run decides

The inline run provides a baseline for frames and message delivery. The patched run
checks the host-driven redraw path. Way 1 holds only if all of these are seen in
`Deferred` mode.

1. **Frames keep coming during the drag.** Look for fresh frames across at least two
   hovered rows. The interval sampler marks at least four seconds at the same
   `DragEnter` or `DragOver` screen position over a lit row. It reports new frames
   and ticks and how many intervals painted. The runner allows one 500 ms interval
   without a fresh frame. The sampler sends no messages or redraw requests to the host.
2. **Proxy messages arrive live.** The same samples show the worker's ticks arriving
   during `DoDragDrop`. The drag summary also counts only ticks handled inside the call.
3. **The highlight follows the pointer over the window's own rows**, drag in and out of the
   same window, frame by frame.
4. **With the patched toolkit and without `frame_please`**: the spike's `mdshared-ui` pointed
   at the patched checkout (`path = ...`), its `Mode::Deferred` on `cx.run_modal`, and every
   `frame_please` call removed, so the frames come from the host's own redraw request.
5. **With the ticks turned off.** Repeat with `--no-ticks` and
   `MDSHARED_MODAL_TRACE=1`. Require a host log line that it requested redraw while the
   modal work was still queued, then a fresh presentation of that numbered frame before
   `DoDragDrop` returns. Row highlights must still follow the pointer, and the
   sampler and drag summary must show zero worker ticks. A skip for that frame
   because a paint was already requested makes the check inconclusive. Retry after
   the press repaints. A Proxy-triggered highlight paint cannot replace the queued request.

Then:

- **All five hold.** Way 1 holds. Offer the patch to the toolkit (with its `docs/CHANGES.md`
  entry), and PLAN.md risk 3 can say "solved by `run_modal`".
- **1–3 fail with the spike's own `defer.rs`.** The nested loop does not dispatch to winit.
  Way 2 (own the pump) or way 3 (`FrameNow`) from `s3-ole.md` is next, and the plan's wording
  for risk 3 stands.
- **1–3 hold but 4 or 5 fails.** The idea holds and the patch is wrong: fix it before offering
  it.
