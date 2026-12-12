//! PROPOSED host additions: what the spike calls and the toolkit's host (745a073) does not have.
//! Each item says what the host would do, and what stands in for it here.
//!
//! The list as a toolkit branch could take it is in docs/spikes/s3-ole.md. In short:
//!
//! 1. `Config::os_drag_and_drop(bool)`: winit's `with_drag_and_drop(false)` at window creation.
//! 2. `Cx::hwnd()`: the window's `HWND` (today: `raw-window-handle` on `Cx::window()`).
//! 3. `Cx::run_modal(f)`: run `f` (a system loop such as `DoDragDrop`) from the message pump,
//!    outside every handler, and send what it returns back as a message. Stopgap: `defer.rs`.
//! 4. The host asks the window for a frame itself at the end of a call into the application when
//!    damage is waiting (today only `about_to_wait` does, and it does not run during a system
//!    loop). Stopgap: `frame_please` in app.rs.
//! 5. Only if a drag must run inside a handler: `Cx::modal(f)` and `Cx::frame_now_handle()`
//!    (draw a frame now, from inside `f`'s callbacks). The spike's `--inline` mode uses the
//!    trait below, whose stand-ins do nothing, to show what happens without them.

use std::ffi::c_void;

use mdshared_ui::host::Cx;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Ole::RevokeDragDrop;

use crate::hooks::FrameNow;

/// PROPOSED 1, `Config::os_drag_and_drop(false)`. The host builds the window's attributes in
/// `resumed` (run.rs:1440-1455, inside a `#[cfg(windows)]` block that already uses
/// `WindowAttributesExtWindows::with_undecorated_shadow`); one more line there,
/// `attrs.with_drag_and_drop(false)`, keeps winit from calling `OleInitialize` and
/// `RegisterDragDrop` for the window (winit window.rs:1167-1196).
///
/// STOPGAP, works on the host as it is: winit has registered its own target by the time
/// `App::start` runs, and `RegisterDragDrop` on a window that has one fails with
/// `DRAGDROP_E_ALREADYREGISTERED`; so take winit's off first. Its handler stays alive but
/// unregistered, which is harmless (winit revokes again at WM_DESTROY, event_loop.rs:1262, and
/// the call just fails).
pub fn release_winit_drop_target(hwnd: HWND) {
    // SAFETY: a plain call on our own window; failing (nothing registered) is fine.
    let _ = unsafe { RevokeDragDrop(hwnd) };
}

/// PROPOSED 2, `Cx::hwnd() -> Option<isize>`. The host has this as `run::hwnd` (run.rs:308,
/// `pub(super)`); `Cx::window()` (cx.rs:361) gives the winit window, so the application can
/// read it itself with `raw-window-handle`, as here.
pub fn hwnd<M: 'static>(cx: &Cx<'_, M>) -> Option<HWND> {
    match cx.window().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// PROPOSED 5, `Cx::modal` and `Cx::frame_now_handle`: the in-handler route, kept for the
/// `--inline` comparison and as the answer if `run_modal` (3) turns out not to work.
///
/// `modal(f)` is for a call that runs a system loop on the UI thread and does not return until
/// the user is done (`DoDragDrop` here; a native menu or dialog in other cases). The host:
///
/// - marks itself "in a modal call", so `FrameNow::call` is honoured only then (draw the damage,
///   present, run `presented`, nothing else: no timers, no `Event`s, no `message`s);
/// - when `f` returns, does what a lost window focus does for the input it cannot have seen:
///   `Event::PressLost` for every button it told the application was down (the drag loop took
///   the release), `Event::PointerLeave` if the pointer is outside, damage for the whole
///   window, and the messages and wakes that were buffered meanwhile run on the next turn.
///
/// `frame_now_handle()` returns a clone-able, not-`Send` [`FrameNow`] to keep in the OLE
/// objects. Its draw needs the application's `draw`, which the host calls with `&mut App`
/// while `f` runs inside `App::event` with the same `&mut self` live; see the note on
/// aliasing in the docs page (the three ways to make that sound).
///
/// STOPGAP here: `modal` just runs `f`, and `frame_now_handle` gives the do-nothing handle that
/// counts its calls. After `f` the application resets its own press state (`Source::finished`).
pub trait CxModal {
    fn modal<R>(&mut self, f: impl FnOnce() -> R) -> R;
    fn frame_now_handle(&mut self) -> FrameNow;
}

impl<M: 'static> CxModal for Cx<'_, M> {
    fn modal<R>(&mut self, f: impl FnOnce() -> R) -> R {
        f()
    }

    fn frame_now_handle(&mut self) -> FrameNow {
        FrameNow::stopgap()
    }
}
