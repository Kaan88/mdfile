//! S6, part 1: what happens when an application asks the toolkit's host for a second window.
//!
//! The host has no "open another window" call, so the only ways to get a second one from
//! outside are to call `host::run` again. Two modes:
//!
//! - `twice` (default): run a window, let it exit after a moment, then call `host::run` again
//!   in the same process (a "new window" after the first closed).
//! - `thread`: while the main thread runs the first window, a second thread calls
//!   `host::run` (a "new window" while the first is open).
//!
//! Each mode checks its own result and exits with 1 when it is not the expected one: the first
//! window must have started (its `App::start` ran) and its `host::run` must return `Ok`, and the
//! second call must fail with `RecreationAttempt` without ever starting a window. In `thread`
//! mode the second thread waits for the first window's `start` before it calls `host::run`, so a
//! first run that failed to initialize cannot pass for "the loop already exists" (winit marks
//! the loop as created before the platform part succeeds).
//!
//! `cargo run --bin twice [-- thread]`, under `xvfb-run` on a headless Linux.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use mdshared_ui::gfx::{Painter, Rect, rgb};
use mdshared_ui::host::{self, App, Config, Cx, Event};
use winit::error::EventLoopError;

struct Win {
    label: &'static str,
    life: Duration,
    /// Set once `start` runs: the window exists and the loop is running.
    started: Arc<AtomicBool>,
    /// Told once `start` runs, for a thread waiting on this window.
    ready: Option<Sender<()>>,
}

impl Win {
    fn new(label: &'static str, life_ms: u64) -> (Win, Arc<AtomicBool>) {
        let started = Arc::new(AtomicBool::new(false));
        let win = Win {
            label,
            life: Duration::from_millis(life_ms),
            started: started.clone(),
            ready: None,
        };
        (win, started)
    }
}

impl App for Win {
    type Message = ();

    fn start(&mut self, cx: &mut Cx<'_, ()>) {
        eprintln!("[{}] started, window {:?}", self.label, cx.window().id());
        self.started.store(true, Ordering::SeqCst);
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(());
        }
        cx.timer_at("quit", Instant::now() + self.life);
    }

    fn event(&mut self, cx: &mut Cx<'_, ()>, event: Event) {
        if event == Event::CloseRequested {
            cx.exit();
        }
    }

    fn draw(&mut self, cx: &mut Cx<'_, ()>, p: &mut Painter, _damage: Rect) {
        let (w, h) = cx.size();
        p.fill(Rect::new(0.0, 0.0, w, h), rgb(0x203040));
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, ()>, name: &str) {
        if name == "quit" {
            eprintln!("[{}] exiting", self.label);
            cx.exit();
        }
    }
}

fn cfg(t: &str) -> Config {
    Config::new(t).size(400.0, 300.0).background(true)
}

/// What a `host::run` call gave: its result, or the panic's message.
type Outcome = Result<Result<(), EventLoopError>, String>;

fn run_caught(label: &'static str, win: Win) -> Outcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host::run(cfg(label), win))).map_err(
        |e| {
            e.downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default()
        },
    )
}

/// Checks one call: prints it, and gives false when it is not what was expected.
fn check(label: &str, out: &Outcome, started: bool, want_first: bool) -> bool {
    eprintln!("[{label}] host::run gave {out:?}; window started: {started}");
    let ok = if want_first {
        matches!(out, Ok(Ok(()))) && started
    } else {
        matches!(out, Ok(Err(EventLoopError::RecreationAttempt))) && !started
    };
    if !ok {
        let want = if want_first {
            "Ok(()) with the window started"
        } else {
            "Err(RecreationAttempt) with no window started"
        };
        eprintln!("[{label}] UNEXPECTED: wanted {want}");
    }
    ok
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "twice".into());
    let pass = match mode.as_str() {
        "thread" => {
            let (ready_tx, ready_rx) = mpsc::channel();
            let second = std::thread::spawn(move || {
                // Wait until the first window has really started, not for a guessed delay.
                if ready_rx.recv_timeout(Duration::from_secs(20)).is_err() {
                    eprintln!("[second] the first window never started: not calling host::run");
                    return false;
                }
                eprintln!("[second] first window is running; calling host::run on another thread");
                let (win, started) = Win::new("second", 500);
                let out = run_caught("second", win);
                check("second", &out, started.load(Ordering::SeqCst), false)
            });
            let (mut win, started) = Win::new("first", 1500);
            win.ready = Some(ready_tx);
            let out = run_caught("first", win);
            let first_ok = check("first", &out, started.load(Ordering::SeqCst), true);
            let second_ok = second.join().unwrap_or(false);
            first_ok && second_ok
        }
        "twice" => {
            let (win, started) = Win::new("first", 500);
            let out = run_caught("first", win);
            let first_ok = check("first", &out, started.load(Ordering::SeqCst), true);
            let (win, started) = Win::new("second", 500);
            let out = run_caught("second", win);
            let second_ok = check("second", &out, started.load(Ordering::SeqCst), false);
            first_ok && second_ok
        }
        other => {
            eprintln!("unknown mode {other:?}: use `twice` or `thread`");
            false
        }
    };
    eprintln!("s6 twice ({mode}): {}", if pass { "PASS" } else { "FAIL" });
    std::process::exit(if pass { 0 } else { 1 });
}
