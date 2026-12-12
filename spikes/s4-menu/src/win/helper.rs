//! The helper process's loop: a single-threaded apartment with a hidden window (it parents what
//! the handlers show, receives the popup's menu messages, and is where requests arrive as posted
//! messages); a reader thread turns stdin lines into those messages; answers go to stdout.
//! NOT COMPILED HERE (Linux): checked by hand against windows 0.62.2.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage, RegisterClassExW, TranslateMessage, MSG, WM_APP, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

use super::{mem, shell};
use crate::protocol::{decode, encode, BuildTimes, Line, Request, Response};
use crate::session::ms;
use crate::tree::Menu;

const CLASS: PCWSTR = w!("S4MenuHelperWindow");
const WM_REQUEST: u32 = WM_APP + 1;
const WM_STDIN_CLOSED: u32 = WM_APP + 2;

/// Lines read from stdin, waiting for the window thread.
static QUEUE: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The hidden window, for the reader thread to post to.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// The menu kept between build and release (expand and invoke use it).
    static KEPT: RefCell<Option<shell::Built>> = const { RefCell::new(None) };
    /// A request is being handled: a nested message loop (the popup, a command's modal dialog)
    /// must not start the next one; the outer loop picks it up afterwards.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// The popup's owner window when it is owned by the main window (`foreign_owner`).
    static POPUP_OWNER: Cell<isize> = const { Cell::new(0) };
}

fn say(r: &Response) {
    let out = std::io::stdout();
    let mut o = out.lock();
    let _ = writeln!(o, "{}", encode(r));
    let _ = o.flush();
}

pub fn run() -> i32 {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr.is_err() {
            eprintln!("helper: CoInitializeEx: {hr}");
            return 1;
        }
        let win = match create_window(None) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("helper: window: {e}");
                return 1;
            }
        };
        WINDOW.store(win.0 as isize, Ordering::SeqCst);
        std::thread::spawn(reader);
        say(&Response::Ready { pid: std::process::id(), mem: mem() });
        let mut msg = MSG::default();
        // GetMessage returns -1 on error, 0 on WM_QUIT
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // release the shell's objects while the apartment still exists
        KEPT.with(|k| *k.borrow_mut() = None);
        drop_popup_owner();
        let _ = DestroyWindow(win);
    }
    0
}

fn reader() {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        QUEUE.lock().unwrap_or_else(|p| p.into_inner()).push_back(line);
        post(WM_REQUEST);
    }
    // the driver went away: so does the helper
    post(WM_STDIN_CLOSED);
}

fn post(m: u32) {
    let h = HWND(WINDOW.load(Ordering::SeqCst) as *mut _);
    unsafe {
        let _ = PostMessageW(Some(h), m, WPARAM(0), LPARAM(0));
    }
}

unsafe fn create_window(owner: Option<HWND>) -> Result<HWND, String> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(PCWSTR::null()).map_err(|e| e.to_string())?.into();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: CLASS,
            ..Default::default()
        };
        // 0 the second time (already registered): fine
        RegisterClassExW(&wc);
        CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, w!("S4 helper"), WS_POPUP, 0, 0, 0, 0, owner, None, Some(inst), None).map_err(|e| e.to_string())
    }
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_REQUEST => {
            drain(h);
            LRESULT(0)
        }
        WM_STDIN_CLOSED => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => match shell::forward_menu_msg(m, w, l) {
            Some(r) => r,
            None => unsafe { DefWindowProcW(h, m, w, l) },
        },
    }
}

/// Handle every queued request, one at a time, on the window thread.
fn drain(win: HWND) {
    if BUSY.with(|b| b.replace(true)) {
        return;
    }
    loop {
        let next = QUEUE.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
        let Some(line) = next else { break };
        let req = match decode::<Request>(&line) {
            Line::Msg(r) => r,
            Line::Noise(s) | Line::Bad(s) => {
                eprintln!("helper: not a request: {s}");
                continue;
            }
        };
        let quit = matches!(req, Request::Quit { .. });
        let resp = handle(win, req);
        say(&resp);
        if quit {
            unsafe { PostQuitMessage(0) };
            break;
        }
    }
    BUSY.with(|b| b.set(false));
}

fn drop_popup_owner() {
    let h = POPUP_OWNER.with(|p| p.replace(0));
    if h != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(h as *mut _));
        }
    }
}

fn handle(win: HWND, req: Request) -> Response {
    match req {
        Request::Build {
            id,
            paths,
            cmf,
            icons,
            stall_ms,
            crash,
        } => {
            // the old menu goes first: one menu at a time, as in mdfile
            KEPT.with(|k| *k.borrow_mut() = None);
            let mem_before = mem();
            let mut times = BuildTimes::default();
            let t = Instant::now();
            match shell::build(&paths, win, cmf, stall_ms, crash, &mut times) {
                Err(message) => Response::Error { id, during: "build".into(), message },
                Ok(b) => {
                    let tw = Instant::now();
                    let items = shell::walk(&b, b.menu, icons);
                    times.walk_ms = ms(tw.elapsed());
                    times.total_ms = ms(t.elapsed());
                    let menu = Menu {
                        paths,
                        taken: b.taken,
                        cmf,
                        has_cm2: b.c2.is_some(),
                        has_cm3: b.c3.is_some(),
                        items,
                    };
                    KEPT.with(|k| *k.borrow_mut() = Some(b));
                    Response::Tree {
                        id,
                        menu,
                        times,
                        mem_before,
                        mem_after: mem(),
                    }
                }
            }
        }
        Request::Expand { id, path, icons } => KEPT.with(|k| match k.borrow().as_ref() {
            None => Response::Error {
                id,
                during: "expand".into(),
                message: "no menu built".into(),
            },
            Some(b) => match shell::expand(b, &path, icons) {
                Ok(filled) => Response::Submenu { id, path, filled },
                Err(message) => Response::Error { id, during: "expand".into(), message },
            },
        }),
        Request::Invoke { id, cmd } => KEPT.with(|k| match k.borrow().as_ref() {
            None => Response::Error {
                id,
                during: "invoke".into(),
                message: "no menu built".into(),
            },
            Some(b) => {
                let t = Instant::now();
                match shell::invoke(b, win, cmd) {
                    Ok(verb) => Response::Invoked { id, cmd, verb, ms: ms(t.elapsed()) },
                    Err(message) => Response::Error { id, during: "invoke".into(), message },
                }
            }
        }),
        Request::Popup {
            id,
            paths,
            cmf,
            x,
            y,
            owner,
            foreign_owner,
            invoke,
        } => {
            KEPT.with(|k| *k.borrow_mut() = None);
            drop_popup_owner();
            // own: the helper's hidden window. foreign: a window of ours owned by the main
            // window (input queues attached), to compare focus and dismissal
            let owner_win = if foreign_owner && owner != 0 {
                match unsafe { create_window(Some(HWND(owner as isize as *mut _))) } {
                    Ok(h) => {
                        POPUP_OWNER.with(|p| p.set(h.0 as isize));
                        h
                    }
                    Err(e) => {
                        return Response::Error {
                            id,
                            during: "popup".into(),
                            message: format!("owned window: {e}"),
                        }
                    }
                }
            } else {
                win
            };
            let mut times = BuildTimes::default();
            match shell::build(&paths, owner_win, cmf, 0, false, &mut times) {
                Err(message) => Response::Error { id, during: "popup".into(), message },
                Ok(b) => {
                    let (chosen, got_foreground, open_ms) = shell::popup(&b, owner_win, x, y);
                    let verb = chosen.and_then(|c| shell::verb_for(&b, c));
                    let mut invoked = false;
                    if let (Some(c), true) = (chosen, invoke) {
                        match shell::invoke(&b, owner_win, c) {
                            Ok(_) => invoked = true,
                            Err(e) => eprintln!("helper: popup invoke: {e}"),
                        }
                    }
                    // kept (with its owner window) until the next request replaces it, so a
                    // command that works on after InvokeCommand returns still has both
                    KEPT.with(|k| *k.borrow_mut() = Some(b));
                    Response::PopupDone {
                        id,
                        chosen,
                        verb,
                        invoked,
                        got_foreground,
                        open_ms,
                    }
                }
            }
        }
        Request::Release { id } => {
            KEPT.with(|k| *k.borrow_mut() = None);
            drop_popup_owner();
            Response::Released { id }
        }
        Request::Quit { id } => {
            KEPT.with(|k| *k.borrow_mut() = None);
            drop_popup_owner();
            Response::Bye { id }
        }
    }
}
