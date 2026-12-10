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
//! `cargo run --bin twice [-- thread]`, under `xvfb-run` on a headless Linux.

use std::time::{Duration, Instant};

use mdshared_ui::gfx::{Painter, Rect, rgb};
use mdshared_ui::host::{self, App, Config, Cx, Event};

struct Win {
    label: &'static str,
    life: Duration,
}

impl App for Win {
    type Message = ();

    fn start(&mut self, cx: &mut Cx<'_, ()>) {
        eprintln!("[{}] started, window {:?}", self.label, cx.window().id());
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

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "twice".into());
    let cfg = |t: &str| Config::new(t).size(400.0, 300.0).background(true);
    match mode.as_str() {
        "thread" => {
            let second = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                eprintln!("[second] calling host::run on another thread");
                let r = std::panic::catch_unwind(|| {
                    host::run(
                        cfg("second"),
                        Win {
                            label: "second",
                            life: Duration::from_millis(500),
                        },
                    )
                });
                match r {
                    Ok(r) => eprintln!("[second] host::run returned {r:?}"),
                    Err(e) => eprintln!(
                        "[second] host::run panicked: {}",
                        e.downcast_ref::<String>()
                            .cloned()
                            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                            .unwrap_or_default()
                    ),
                }
            });
            let r = host::run(
                cfg("first"),
                Win {
                    label: "first",
                    life: Duration::from_millis(1500),
                },
            );
            eprintln!("[first] host::run returned {r:?}");
            let _ = second.join();
        }
        _ => {
            let r = host::run(
                cfg("first"),
                Win {
                    label: "first",
                    life: Duration::from_millis(500),
                },
            );
            eprintln!("[first] host::run returned {r:?}");
            let r = host::run(
                cfg("second"),
                Win {
                    label: "second",
                    life: Duration::from_millis(500),
                },
            );
            eprintln!("[second] host::run returned {r:?}");
        }
    }
}
