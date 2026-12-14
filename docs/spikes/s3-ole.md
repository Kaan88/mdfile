# S3: OLE drag and drop inside the toolkit's loop

**Status: built and smoke-started on Windows.** Deferred, inline and patched deferred all
opened and registered the spike’s drop target. The owner verified drag-in in Deferred and drag-out in Deferred and Patched. The desk study
uses the toolkit and winit source. §5 records what was verified on Windows.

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

### Linux reading notes (2026-12-12)

The parallel review at `745a073` also found no `Config` switch or raw attribute hook for
winit’s target (`host.rs:550–567`). Disabling it ends the host’s `FileHovered` and `FileDropped`
events on that window (`host/run.rs:1404–1424` and `host/file_drop.rs`). mdfile would supply
those updates through its own `IDropTarget`.

The review traced the drawing path to the private `Host::frame` (`host/run.rs:937–1080`)
and `draw_place_present` (:411–430). `Cx` exposes neither the bitmap nor the surface,
and an inline call holds the host’s mutable app and rendering state. The review considered a
host-owned `Cx::drag(data, effects, feedback)` or a lower-level `Cx::paint_now(...)` that would
lift drawing out of `Host::frame`. It suggested a Win32 timer or `DragOver` to drive an
animation if needed. These were preliminary alternatives to the pump approach described in
[s3-drag-out.md](s3-drag-out.md).

## 2. What the spike is

`spikes/s3-ole/` is a standalone Cargo project. Its default manifest pins the toolkit by git,
and `patched/Cargo.toml` uses a local path to the same revision with the host patch applied.
`cargo test` covers `rows` (hit test), `effect` (Ctrl copies, Shift moves,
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
| 1 | `Config::os_drag_and_drop(bool)`, default on; off calls `with_drag_and_drop(false)` (`run.rs:1454`) | winit's target answers COPY at no position and panics on a foreign apartment; ours needs the window free | `RevokeDragDrop` after the window exists (`ole::register`); works, leaves winit's handler alive but unregistered |
| 2 | `Cx::hwnd() -> Option<isize>` (the host has `run::hwnd`, `run.rs:308`, `pub(super)`) | `RegisterDragDrop`, `ScreenToClient` | `raw-window-handle` on `Cx::window()` (`cx.rs:361`); no change needed |
| 3 | `Cx::run_modal(f) -> bool` queues `f` outside the host callbacks and sends its result back as a message. After it returns the host sends `PressLost` and damages the whole window. The patch chains the Windows window procedure and posts a window message. Elsewhere the closure runs after the handler returns. | `DoDragDrop` needs to run while winit's handler can dispatch events. | `defer.rs` uses a window subclass and a posted message. |
| 4 | At the end of `Host::call` (and `user_event`), when damage is waiting and no frame is asked for, ask the window for one, instead of leaving it to `about_to_wait` | `about_to_wait` does not run while a system loop runs; messages arrive and nothing draws | `frame_please` in `app.rs`: `cx.window().request_redraw()` in each message handler (it also makes the host present the whole window each time, an expose) |
| 5 | Only if a drag must run inside a handler: `Cx::modal(f)` and a `FrameNow` handle that draws the damage and presents, honoured only inside `modal` | the aliasing re-entry above | None: no-op stand-ins that count (`proposed::CxModal`, `hooks::FrameNow`) |
| 6 | Optional, for the host to own the target: `host/ole.rs` registers the `IDropTarget` itself and sends `Event::DragEnter/Over/Leave/Drop` with the point, keys, allowed effects and an owned list of paths; the application answers the effect. It would replace `file_drop_points` on Windows | the application writes no COM; every application gets positions | The spike's `ole.rs` is that code on the application's side; it moves into the host unchanged |

Items 1, 2, 4 are small. 3 is the real piece. Items 1, 3 and 4 are now worked out as a
toolkit patch, checked against winit's source: see `s3-drag-out.md`. If the run shows way 1 does not keep the window
alive (the nested loop does not dispatch paints or user messages to winit), 5 or the owned pump
(way 2) is the answer, and the plan's wording for risk 3 stands.

## 4. Checks that need a drag

- Whether the nested OLE loop dispatches paints and `Proxy` messages to the host during a
  drag out, including time spent stationary, and the CPU cost of the inline baseline.
- Explorer interoperability, correctness of row hit-testing at different scales
  and monitor positions, and pointer, button and modifier state when a drag finishes.
- Explorer’s handling of the spike’s `CF_HDROP` and private format. The spike offers no shell
  ID list, `Preferred DropEffect`, drag image or `CF_FILEDESCRIPTOR`. The owner’s checklist
  uses Copy-only drags into the spike’s fresh Explorer folder. Native move completion and
  the behavior of other shell payload formats remain untested.
- Right-button drags, non-file and virtual data, elevated sources, multiple windows
  and very large drops.

## 5. Windows result

**2026-12-13, owner’s PC.** Windows 11 26H2, build 26300.10248, Rust 1.100.0
(`x86_64-pc-windows-msvc`). The spike reported **100%** display scale on all four starts.
Explorer’s elevation was not checked. Each release started in the existing Windows session
with a two-second, non-activating startup timer.

**Builds and tests.** The original Win32 source needed no compile fixes. After the repaint fix,
rebuilt both manifests with `cargo build --release --locked`. The pinned
`cargo test --locked` and patched `cargo test --manifest-path patched/Cargo.toml --release --locked`
each passed 37 unit tests. The Windows tests cover exclusive fixture creation, incoming file
contents, disjoint outgoing pairs, destination collision refusal, delayed copy detection, clearing OLE output and
hover on coordinate failure, and reporting a four-second stationary interval. The
COM tests call the target recursively without input and force a COM callback panic
in a child with disconnected stderr. They verify `RPC_E_CALL_REJECTED` and recovery
for the nested call, and `E_UNEXPECTED`, a panic log with location and backtrace,
and continued execution for the panic. The patched manifest also passed the separate
no-input `modal-redraw` test described below. The updated
`host-patch/run-modal.patch` passed the forward check against the clean toolkit index
at `745a073` and the reverse check against the patched working files.
The patched toolkit rerun passed all 394 tests selected by
`cargo test --release --locked -p mdshared-ui --features host --lib host::`.

**Review fixes.** Each run owns fresh `incoming`, `source` and `destination` directories under a
`%TEMP%\s3-ole-<pid>-<time>` root. The spike rejects reparse points along the temp
path and in the fixture, and creates source files with `CREATE_NEW`. It offers only
Copy unless started with `--allow-move`. Interactive runs open the incoming folder
with `in-echo.txt` and `in-foxtrot.txt` and the empty destination in Explorer.
The spike checks both names before the OLE call and again at release, then verifies
both originals after the call. Close requests wait for queued or running outbound work,
and the outbound call holds a reference to the successful OLE registration. OLE reads
window DPI in the callback with `GetDpiForWindow`. Each callback with an effect output
sets it to `DROPEFFECT_NONE` before converting the point and clears hover if conversion fails.

The spike logs the observed destination when matching copies appear in the dedicated
folder. A background verifier polls the exact filenames and contents for up to two
seconds after `DoDragDrop` returns and sends no UI wake. The runner checks again at close
for late Explorer copies. The documented Shell
data formats report the drop effect or target class, so the spike only identifies
destinations supported by file evidence in the dedicated folder. The checklist asks
the owner to match the address bar to the logged path and cancel any replace prompt.
[Microsoft Shell clipboard formats](https://learn.microsoft.com/en-us/windows/win32/shell/clipboard#formats-for-communication-between-source-and-target)

The spike owns its run log and redirects toolkit stderr to the same append handle.
The runner tails the file while watching the process. Explorer launches with handle
inheritance disabled. A nonzero exit is logged as a crash with its exit code, and
the runner continues to the next launch. Separate session mutexes guard the runner
and the spike, including direct or orphaned spike processes. All fixtures stay
in the temporary folders. The runner records their paths in the logs and lists
them at the end for optional manual deletion.

The patched host removes its own subclass at `WM_NCDESTROY` and forwards destruction
through the chain. It logs when it requests redraw while modal work is queued and when
the request is skipped because a paint is already pending. The runner calls the skipped
case inconclusive and asks for a retry after the press repaints. The 500 ms sampler
uses the OLE pointer position to mark at least four seconds over a stationary
highlighted row and reports the frames and ticks in that interval. The patched host
routes redraws with `frame_please` compiled out.

### Startup observations

All four reruns logged `Win32 visible=true`, `first present OK`, `focused=false` and
closed on the timer with exit code 0. `owner-run.ps1 -DryRun` ran all four from the
repo root, verified different temporary roots with two exact incoming files, six
exact outgoing files and empty destinations, and retained and reported every
recorded fixture path.
Both patched starts logged the host’s queued redraw before the no-op closure ran.
The filtered dry run selected just `Patched` and `Patched-no-ticks`.
Dry run leaves Explorer unopened and all drag verdicts inconclusive. Fixture tests
and sample logs exercised the positive, stalled, skipped-paint and missing-evidence
verdict paths. The post-fix dry run also verified that both the runner and spike
mutex checks refuse a second runner before it creates its first log.
A direct release launch with its stderr pipe closed still produced a complete
file log and exited cleanly on the timer. A direct duplicate refused to start
with exit code 2 before creating fixtures or registering OLE.

| Release and arguments | OleInitialize | winit target | Spike `RegisterDragDrop` / `RevokeDragDrop` | Deferred startup probe |
|---|---|---|---|---|
| Pinned, `--seconds 2` | `0x00000001` (S_FALSE) | Revoked, `0x00000000` | `0x00000000` / `0x00000000` | `SetWindowSubclass` returned 1, closure ran and Proxy delivered the result |
| Pinned, `--inline --seconds 2` | `0x00000001` (S_FALSE) | Revoked, `0x00000000` | `0x00000000` / `0x00000000` | Inline mode |
| Patched, `--seconds 2` | `0x00000000` (S_OK) | Disabled in host config | `0x00000000` / `0x00000000` | `Cx::run_modal` accepted, closure ran and Proxy delivered the result |
| Patched, `--no-ticks --seconds 2` | `0x00000000` (S_OK) | Disabled in host config | `0x00000000` / `0x00000000` | Same probe completed with worker ticks off |

### Owner run and crash diagnosis

The owner’s first deferred log, `s3-owner-Deferred-20261213-040620-1987675-96608.log`,
records five incoming drops, including a two-file drop and a drop on the blank
area. Highlights followed the rows and frames and Proxy ticks continued.
Each `Drop` returned `DROPEFFECT_NONE` as intended for a target that only logs.
The first runner did no outbound drags. Inline, patched and patched-no-ticks
closed without drags.

The second deferred spike (PID 111388) was reported to crash when the owner
dragged from its window. The Application event at 04:09:46 named
`ucrtbase.dll` 10.0.26100.10248 at offset `0xa527e`, exception `0xc0000409`,
fail-fast parameter 7. The x64 dump
`%LOCALAPPDATA%\CrashDumps\s3-ole.exe.111388.dmp` was unwound with
`tools/dump-stack.cpp` using DbgHelp and the matching release executable and PDB.
The faulting thread was **67828**. Relevant frames, innermost first:

~~~text
ucrtbase!+0xa527e … VCRUNTIME140 … panic_unwind::imp::throw_exception
std::panicking::panic_handler → core::panicking::panic_fmt
std::io::stdio::_eprint (+0xa5, std/src/io/stdio.rs:1327)
alloc::rc::Rc<s3_ole::ole::Registered>::drop_slow (+0x48)
mdshared_ui::host::run::run<s3_ole::app::Spike> (drop glue while unwinding)
… std::panicking::resume_unwind → std::panic::resume_unwind
winit::platform_impl::windows::event_loop::EventLoop::run
mdshared_ui::host::run::run<s3_ole::app::Spike> → s3_ole::app::main
~~~

The dump contains two copies of the panic message
`failed printing to stderr: The pipe is being closed. (os error 232)`.
The fatal print is the `RevokeDragDrop` status line in `Registered::drop`.
Winit was already resuming an earlier panic. The first print's call site
has unwound out of the captured stack. The dump does not show a `RefCell`
borrow panic, a COM callback on the faulting stack, or the release collision
check. The empty runner log had never flushed a buffer. A probe with the
old `StreamWriter` reproduced a zero-byte file when the writer exited
abruptly after buffering 790 characters. The dump establishes that the
pipe reader was gone. It cannot establish why the runner stopped reading.

The spike now logs straight to its run file, and a panic hook records the
message, location and forced backtrace there. Its diagnostic and destructor
writes ignore I/O errors. All implemented OLE interface methods contain Rust
panics at the COM boundary and return a failure HRESULT. The target accepts
callbacks while its own outbound drag is running, rejects overlapping target
callbacks explicitly, and releases view borrows before calling COM or app
hooks. The unpatched window subclass also contains panics before returning
to Win32.

For PLAN and toolkit work, treat source-to-own-target callbacks as a normal
part of a modal OLE drag. The host must leave app state available only
through short, non-overlapping borrows or queued messages. FFI boundaries and
teardown need non-panicking diagnostics even without a terminal.

### Owner repaint run and lost paint

The owner’s runner logs end in `-34916.log` and begin between 18:40 and 18:43
on 2026-12-13. The results below use the conditions in
[the drag-out acceptance checklist](s3-drag-out.md#4-what-the-windows-run-decides).

| Launch | What the logs establish |
|---|---|
| Deferred | Three Copy drags, 851–932 ms, presented 9–14 new frames and processed 7–8 Proxy ticks each. All pairs were observed in the fixture destination and the originals were intact. Repeat copies were refused. This establishes live ticks (2) and outgoing highlights (3). Incoming highlights were also observed across the owner runs. The stationary interval for (1) was too short. |
| Inline | Closed without a drag. No interactive baseline. |
| Patched, ticks on | The 7.625 s drag presented 83 new frames and processed 76 ticks. After crossing the rows it sustained 5–6 of each per 500 ms sample during the hold. This establishes (2), outgoing highlights in (3), and host-managed paint in (4). Frame cadence passed for the recorded hold. The pointer had left the rows, so the stationary-over-a-lit-row part of (1) remains unmeasured. |
| Patched, no ticks | The first drag presented frames 6 and 7, then idled with no highlight damage. The two subsequent drags delivered Proxy highlights and presented zero frames, and painting stayed stalled between drags. This fails (5) on the old host patch and limits the outbound highlight evidence for (3) to the first drag. |

The first no-ticks drag began at 4.680 s and lasted 9.164 s. Frame 7
was the last presentation. At 16.120 s and again at 28.036 s, the host skipped
the queued request for frame 8 as already pending. The repeated frame number
and the later Proxy events show stale redraw bookkeeping while the event
loop continued delivering messages. Returning from the first drag did not
restore painting.

Before the fix, `Host::after` and `about_to_wait` both gated requests on
`self.requested`. Only the `RedrawRequested` branch cleared the bit.
`Wake::ModalEnded` marked all content dirty and left the old bit in place.
Winit 0.30.13's Windows `request_redraw` uses `RDW_INTERNALPAINT`, a
one-shot paint that can disappear from the queue without an update region.
The modal subclass forwards `WM_PAINT` to Winit through `DefSubclassProc`.
The owner log proves that the pending flag outlived its delivery. It does
not identify the exact native message retrieval that lost the paint.
[Win32 WM_PAINT](https://learn.microsoft.com/windows/win32/gdi/wm-paint)

The initial freeze fix made `Host::request_frame` check `GetUpdateRect`
before treating a paint as pending for windows with the modal subclass.
The fix armed an actual update
region with `InvalidateRect` and also called Winit so that requests made
inside painting can be rearmed by its window procedure. The host still uses
its own damage for rendering. `Wake::ModalEnded` clears the old request and
immediately schedules a full recovery frame for a visible window.

The Windows `modal-redraw` regression runs the actual patched host with no
worker ticks. It requests a frame from a Proxy callback during modal work,
removes that native paint from the spike window, and requires a fresh frame
after modal exit and another after a later redraw request. On the old host
it removed the paint and timed out. With the fix both frames presented.
No test performed a drag or sent mouse or keyboard input. For
`Cx::run_modal`, recovery must be part of modal exit even when the app is
otherwise idle. The owner’s no-ticks retest is recorded below.

Both patched logs reported the Shell's Copy effect, but the fixture
destinations were empty when inspected. The new poll covers delayed copies.
The logs do not establish where the owner’s copies landed.

### Owner retest after the freeze fix (2026-12-14)

The owner ran `owner-run.ps1 -Only 'Patched,Patched-no-ticks'` on Windows 11
26H2. Both logs report 100% display scale. Both runs completed without a
freeze.

| Launch | Result |
|---|---|
| Patched, ticks on | The log records an initial 3.712 s Copy of `alpha.txt` and `bravo.txt`, then a repeat correctly refused because the pair was already in the destination. Two longer Copy drags lasted 8.921 s and 8.146 s and presented 93 and 83 fresh frames. The hold samples ran at about 10 fresh frames per second with live Proxy ticks. All successful copies were verified in the fixture destination and both originals of each pair were intact. |
| Previous patch, ticks off | Both drags dropped as Copy (7.278 s and 8.672 s). Queued frames 24 and 37 both presented on DragEnter inside `DoDragDrop` with zero worker ticks. The window repainted between drags and again on the second drag. The first hold ended at 26 total fresh frames, and the second drag raised the total to 37. The log verified both copied pairs in the fixture destination and all originals intact. |

The ticks-off samples showed zero fresh frames while the pointer sat outside
the spike. With no ticks or highlight changes, no redraw was requested, so
that interval alone cannot distinguish an idle window from a frozen one.
The ticks-on samples show continued presentation during the hold. The
ticks-off proof is the fresh presentation on DragEnter in each drag and the
repaints between them. This passes drag-out condition (5). The logs do not
contain the four-second stationary marker over a lit row required for the
full condition (1).

Logs in the owner's temp directory:

- `s3-owner-Patched-20261214-002251-0891340-16952.log`
- `s3-owner-Patched-no-ticks-20261214-002339-9775785-16952.log`

### Modal redraw refinements (2026-12-14)

The host checks and invalidates the Win32 update region only while
`Cx::run_modal` work is queued or running. When the work starts, the host
checks whether the queued damage still has a pending paint. A new damage
message is unnecessary.

Modal exit still schedules a full host repaint using Winit’s ordinary
redraw request. The host keeps that repaint due until it receives a visible
redraw and retries from `about_to_wait` if an outer native loop consumed
the first paint. When a deferred repost fails on a live window, the host
reports `Event::ModalDropped` and schedules the same recovery from
`about_to_wait`, where it can proceed even if the message queue was full.
Ordinary redraws still avoid full-client Win32 invalidation.

The no-input Windows regression uses a native pump on the test window. It
removes a paint between queueing and entering the modal closure, then
requires a fresh frame before the closure returns. It also tests a lost
paint after new in-modal damage, consumes the first exit repaint in the
outer pump while the app stays idle, and checks that a later ordinary
redraw does not invalidate the native client area. Finally it forces
`PostMessageW` to fail on the live test window, verifies that the work is
reported abandoned, and requires a fresh frame without an app redraw
request after the drop.

Both releases built and each passed 37 unit tests. The patched release also
passed the native-pump regression. All four dry runs passed. A separate
filtered dry run launched the rebuilt patched executable with worker ticks
off at 100% display scale. The patched toolkit passed 394 host tests and
the full workspace suite. The renderer tests used `MDV_ENGINE` to locate
the built engine from the configured Cargo intermediate directory.

The earlier owner logs cover the previous patch. The short no-ticks drag
on the revised release has since been run and passed (2026-12-14, see
"Owner drag on the revised build" below). The command used, from the repository root:

~~~powershell
pwsh -NoProfile -File .\spikes\s3-ole\owner-run.ps1 -Only 'Patched-no-ticks'
~~~

**Open for the toolkit change (re-review, 2026-12-14; not fixed in the spike):** the reviewer
confirmed both earlier should-fixes on the paths the regression exercises, and that the patch file
matches the applied tree. One case remains. When the Win32 message queue is full (the 10,000-message
`PostMessageW` limit), the `ModalStarted` wake can take the last slot. A closure that returns
without pumping then leaves `ModalEnded` in winit's Rust channel while both native posts fail, so the
single wake arrives after `running()` is false and does nothing. If the queued paint was already lost,
`about_to_wait` still sees `requested=true` and skips the repaint. The real toolkit change should
extend the failed-repost recovery to completed work, and test it with the same queue-fill harness
(`toolkit-patched/crates/mdshared-ui/src/host/modal.rs:244`, `host/run.rs:1661`). Nit: the exit test
carries damage from the last in-modal request, so it does not separately prove that `ModalEnded`
damages a clean window (`spikes/s3-ole/patched/tests/modal_redraw.rs:195`, `:219`, `:257`).

**Owner drag on the revised build (2026-12-14, Windows 11 26H2, scale 100%):** `owner-run.ps1 -Only 'Patched-no-ticks'`
on the patch with recovery kept pending until a redraw arrives. Both ticks-off Copy drags presented
fresh frames inside `DoDragDrop`. Alpha + bravo held 8,257 ms (7 fresh frames, first at frame 13), and
charlie + delta held 7,809 ms (5 fresh frames, first at frame 26). The window repainted between and
after the drags. Originals intact; the owner saw no freeze. Log:
`%TEMP%\s3-owner-Patched-no-ticks-20261214-013506-8009437-43704.log`.

### Interactive results

| # | Check | Deferred | Inline | Patched |
|---|---|---|---|---|
| 2 | Two files in from Explorer, row highlights follow pointer | Observed in the first owner run | not run yet (needs the owner) | not run yet (needs the owner) |
| 3 | Ctrl, Shift and Ctrl+Shift or Alt effects | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 4 | Leaving clears the highlight, Esc cancels | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 5 | Drop on a row and blank area, both names logged | Five drops logged, including both areas and the two-file pair | not run yet (needs the owner) | not run yet (needs the owner) |
| 6 | Frames and Proxy ticks during drag in | Observed in the first owner run | not run yet (needs the owner) | not run yet (needs the owner) |
| 7 | One file, a folder and Unicode names | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 8 | Text, virtual or other non-file data | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 9 | Copy the pair into the new Explorer destination | Three pairs observed in the fixture destination | not run yet (needs the owner) | Fixture copies verified with ticks on and off in the retest |
| 10 | Destination names absent at release, originals intact after `DoDragDrop` | Observed. Repeat pairs refused | not run yet (needs the owner) | Observed with ticks on and off. Repeat pair refused with ticks on |
| 11 | A close request delivered during a drag waits for the drag to return | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 12 | Drag over spike rows, highlights follow motion | Observed | not run yet (needs the owner) | Observed with ticks on and off in the retest |
| 13 | Fresh frames on row changes and during a logged four-second stationary interval | Moving frames observed. No four-second interval | not run yet (needs the owner) | Moving and sustained frames observed with ticks. No four-second interval over a lit row logged |
| 14 | Live Proxy ticks during drag out | Observed in all three short drags | not run yet (needs the owner) | Observed throughout the 8.921 s and 8.146 s ticks-on retest drags |
| 15 | CPU use during a long drag out | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 16 | Post-drag hover, click and caption controls | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 17 | Esc cancels drag out | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 18 | Hit-testing at 150%, 200% or on a second monitor | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 19 | Incoming drag from an elevated program | not run yet (needs the owner) | not run yet (needs the owner) | not run yet (needs the owner) |
| 21 | Host redraws during drag with `frame_please` compiled out | — | — | Observed with ticks |
| 22 | With `--no-ticks`, explicit queued host redraw request and matching presentation, plus live row highlights | — | — | On the previous patch, queued frames 24 and 37 both presented inside `DoDragDrop` with zero worker ticks. On the revised patch, both ticks-off Copy drags presented fresh frames inside `DoDragDrop`, and the window repainted between and after the drags. |

The no-ticks retest cleared the repaint freeze. The full Risk 3 acceptance checklist still requires a logged stationary interval over a lit row.
The [owner runner](../../spikes/s3-ole/README.md#guided-owner-run) can select only
the patched launches.
