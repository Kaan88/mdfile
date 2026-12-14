//! Runs a closure on the UI thread from the message pump, outside every handler of the host:
//! the STOPGAP for PROPOSED host item 3 (`Cx::run_modal`, proposed.rs).
//!
//! Why: `DoDragDrop` runs its own message loop and does not return until the drag ends. Called
//! from inside `App::event` it runs inside winit's event handler; winit then holds back every
//! event that comes during it and does not draw (winit runner.rs:208-222, event_loop.rs:1276-1296;
//! docs/spikes/s3-ole.md). Called from the pump, outside the handler, the same loop dispatches
//! its messages to winit's window procedure, which hands them to the host live, as it does for
//! the system's own move and size loops. winit's own `drag_window` does exactly this: it posts
//! `WM_NCLBUTTONDOWN` so the system's modal loop starts from the pump (window.rs:492-519).
//!
//! How: the window is subclassed (`SetWindowSubclass`; the subclass procedure sees a message
//! before winit's window procedure does). A private message is posted; when the pump dispatches
//! it, the subclass procedure takes the closure and runs it. The host would do the same with
//! winit's `with_msg_hook` (platform/windows.rs:225) and a thread message, with no subclass.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

const WM_RUN_LATER: u32 = WM_APP + 0x53;
const SUBCLASS_ID: usize = 0x53_0001;

thread_local! {
    static PENDING: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_RUN_LATER {
        crate::diagnostics::catch("deferred window subclass", || {
            // Taken out before it runs: the closure itself runs a nested message loop.
            let pending = PENDING.with(|p| p.borrow_mut().take());
            if let Some(f) = pending {
                f();
            }
        });
        return LRESULT(0);
    }
    // SAFETY: the next procedure of the chain, with the message as it came.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// The window's subclass, removed when dropped.
pub struct Installed {
    hwnd: HWND,
}

impl Drop for Installed {
    fn drop(&mut self) {
        // SAFETY: the pair of `install`, on the window's own thread; fails harmlessly when the
        // window is already gone.
        let _ = unsafe { RemoveWindowSubclass(self.hwnd, Some(subclass), SUBCLASS_ID) };
    }
}

/// Subclasses `hwnd` (once). `None` when the system refuses.
pub fn install(hwnd: HWND) -> Option<Installed> {
    // SAFETY: a window of this thread; the procedure is a plain function.
    unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, 0) }
        .as_bool()
        .then_some(Installed { hwnd })
}

/// Runs `f` on this thread when the pump next dispatches the window's messages, outside the
/// handler that is running now. Only one may be waiting: `false` if one is, or the post failed.
pub fn run_later(hwnd: HWND, f: Box<dyn FnOnce()>) -> bool {
    let taken = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if p.is_some() {
            return false;
        }
        *p = Some(f);
        true
    });
    if !taken {
        return false;
    }
    // SAFETY: a plain post to our own window.
    let posted = unsafe { PostMessageW(Some(hwnd), WM_RUN_LATER, WPARAM(0), LPARAM(0)) }.is_ok();
    if !posted {
        PENDING.with(|p| p.borrow_mut().take());
    }
    posted
}
