//! The driver's stand-in for mdfile's main window, for the fallback test: right-click in it and
//! the HELPER shows the native popup over it. The window never waits for the helper (requests
//! are written and answers polled on a timer), as mdfile's UI thread must not.
//! NOT COMPILED HERE (Linux): checked by hand against windows 0.62.2.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowRect, LoadCursorW, PostQuitMessage, RegisterClassExW,
    SetTimer, SetWindowTextW, TranslateMessage, CW_USEDEFAULT, IDC_ARROW, MSG, WM_ACTIVATE, WM_CONTEXTMENU, WM_DESTROY, WM_KEYDOWN, WM_TIMER, WNDCLASSEXW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::protocol::{Request, Response};
use crate::session::{ms, Helper, Incoming};
use crate::watch::{Policy, Verdict, Watch};

const CLASS: PCWSTR = w!("S4MenuMainWindow");
const TITLE: &str = "S4 main window: right-click = Windows menu from the helper · K kill helper · R restart · S stalled build · Esc quit";

struct App {
    helper: Helper,
    paths: Vec<String>,
    cmf: u32,
    foreign_owner: bool,
    invoke: bool,
    deadline: Duration,
    /// The request in flight, its name, and the deadline rules it is under.
    pending: Option<(u64, &'static str, Watch)>,
    t0: Instant,
    /// This window, once created.
    main: isize,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn log(t0: Instant, s: &str) {
    println!("[{:>7.0} ms] {s}", ms(t0.elapsed()));
}

pub fn run(helper: Helper, paths: Vec<String>, cmf: u32, foreign_owner: bool, invoke: bool, deadline: Duration) -> Result<(), String> {
    println!("{TITLE}");
    println!(
        "popup owner: {}; choosing an entry {}",
        if foreign_owner {
            "a helper window owned by this window"
        } else {
            "the helper's own hidden window"
        },
        if invoke { "RUNS it (test files only)" } else { "is only reported" }
    );
    let t0 = Instant::now();
    APP.with(|a| {
        *a.borrow_mut() = Some(App {
            helper,
            paths,
            cmf,
            foreign_owner,
            invoke,
            deadline,
            pending: None,
            t0,
            main: 0,
        })
    });
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(PCWSTR::null()).map_err(|e| e.to_string())?.into();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // COLOR_WINDOW + 1
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(6 as *mut _),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let h = CreateWindowExW(
            Default::default(),
            CLASS,
            &HSTRING::from(TITLE),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            900,
            500,
            None,
            None,
            Some(inst),
            None,
        )
        .map_err(|e| e.to_string())?;
        with_app(|app| app.main = h.0 as isize);
        SetTimer(Some(h), 1, 50, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if let Some(app) = APP.with(|a| a.borrow_mut().take()) {
        app.helper.quit();
    }
    Ok(())
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_CONTEXTMENU => {
            // screen coordinates; (-1, -1) from the keyboard (Shift+F10, the Menu key)
            let (mut x, mut y) = ((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32);
            if x == -1 && y == -1 {
                let mut r = RECT::default();
                let _ = unsafe { GetWindowRect(h, &mut r) };
                (x, y) = (r.left + 40, r.top + 80);
            }
            with_app(|app| ask_popup(app, h, POINT { x, y }, 0));
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match w.0 as u32 {
                0x1B => {
                    let _ = unsafe { DestroyWindow(h) };
                }
                0x4B => with_app(|app| {
                    let pid = app.helper.pid;
                    app.helper.kill();
                    app.pending = None;
                    log(app.t0, &format!("K: helper {pid} killed (if a popup was open, did it close? is this window still usable?)"));
                }),
                0x52 => with_app(|app| match app.helper.restart(Duration::from_secs(10)) {
                    Ok(()) => {
                        app.pending = None;
                        unsafe {
                            let _ = SetWindowTextW(h, &HSTRING::from(TITLE));
                        }
                        log(app.t0, &format!("R: helper restarted, pid {} ready in {:.0} ms", app.helper.pid, app.helper.start_ms));
                    }
                    Err(e) => log(app.t0, &format!("R: restart failed: {e}")),
                }),
                0x53 => with_app(|app| {
                    log(app.t0, "S: injecting a stall before the popup appears");
                    ask_popup(app, h, POINT::default(), 30_000);
                }),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            with_app(poll);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active = w.0 & 0xFFFF != 0;
            with_app(|app| log(app.t0, if active { "main window activated" } else { "main window deactivated" }));
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, w, l) },
    }
}

/// Run `f` on the app state. Skipped when it is already in use (a message delivered while a
/// handler is running, which none of them should cause: they never wait).
fn with_app(f: impl FnOnce(&mut App)) {
    APP.with(|a| {
        if let Ok(mut g) = a.try_borrow_mut() {
            if let Some(app) = g.as_mut() {
                f(app);
            }
        }
    });
}

fn ask_popup(app: &mut App, main: HWND, at: POINT, stall_ms: u64) {
    if !app.helper.alive {
        log(app.t0, "the helper is not running (R restarts it)");
        return;
    }
    if app.pending.is_some() {
        log(app.t0, "a request is still in flight");
        return;
    }
    // the helper is another process: without this it may not take the foreground, and its popup
    // would not close on a click outside
    let allowed = unsafe { AllowSetForegroundWindow(app.helper.pid) }.is_ok();
    let id = app.helper.next_id();
    let req = Request::Popup {
        id,
        paths: app.paths.clone(),
        cmf: app.cmf,
        x: at.x,
        y: at.y,
        owner: main.0 as isize as i64,
        foreign_owner: app.foreign_owner,
        invoke: app.invoke,
        stall_ms,
    };
    let sent = Instant::now();
    match app.helper.send(&req) {
        Ok(()) => {
            app.pending = Some((id, "popup build", Watch::new(Policy::menu(app.deadline), sent)));
            log(app.t0, &format!("popup asked at ({}, {}); AllowSetForegroundWindow: {allowed}", at.x, at.y));
        }
        Err(e) => menu_unavailable(app, &e),
    }
}

fn menu_unavailable(app: &App, reason: &str) {
    unsafe {
        let _ = SetWindowTextW(HWND(app.main as *mut _), w!("S4 — Windows menu unavailable · R to restart"));
    }
    log(app.t0, &format!("Windows menu unavailable: {reason} (R restarts the helper)"));
}

/// On the timer: take what the helper sent, and apply the deadline of what is in flight.
fn poll(app: &mut App) {
    for _ in 0..64 {
        let Some(inc) = app.helper.try_recv() else { break };
        match inc {
            Incoming::Msg(resp, at) => {
                let Some((id, state, watch)) = app.pending.as_mut() else { continue };
                if Some(*id) != resp.id() || watch.answered(at).is_none() {
                    continue;
                }
                if matches!(resp, Response::PopupReady { .. }) {
                    *state = "popup tracking";
                    *watch = Watch::new(Policy::NONE, at);
                    log(app.t0, "popup built; native tracking started");
                    continue;
                }
                if matches!(resp, Response::PopupTrackingEnded { .. }) {
                    *state = "popup completion";
                    *watch = Watch::new(Policy::menu(app.deadline), at);
                    continue;
                }
                if matches!(resp, Response::PopupInvoking { .. }) {
                    *state = "invoked command";
                    *watch = Watch::new(Policy::invoke(app.deadline), at);
                    continue;
                }
                app.pending = None;
                let fg_is_main = unsafe { GetForegroundWindow() }.0 as isize == app.main;
                match resp {
                    Response::PopupDone { chosen, verb, invoked, got_foreground, open_ms, .. } => log(
                        app.t0,
                        &format!("popup closed after {open_ms:.0} ms: chosen {chosen:?} verb {verb:?} invoked {invoked}; helper got the foreground first: {got_foreground}; this window is foreground now: {fg_is_main}"),
                    ),
                    Response::Error { message, .. } => menu_unavailable(app, &message),
                    other => log(app.t0, &format!("{other:?}")),
                }
            }
            Incoming::Noise(s) => log(app.t0, &format!("(not protocol) {s}")),
            Incoming::Eof(_) | Incoming::WriteFailed(_) => {
                app.helper.kill();
                app.pending = None;
                menu_unavailable(app, "the helper pipe closed");
            }
        }
    }
    if let Some((_, what, watch)) = app.pending.as_mut() {
        match watch.poll(Instant::now()) {
            Verdict::Kill => {
                let what = *what;
                app.helper.kill();
                app.pending = None;
                menu_unavailable(app, &format!("{what} exceeded {} ms; helper killed", app.deadline.as_millis()));
            }
            Verdict::Warn => log(app.t0, "the invoked command is still running"),
            Verdict::Wait(_) => {}
        }
    }
}
