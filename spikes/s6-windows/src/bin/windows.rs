//! S6, part 2: several windows in one process, on one winit loop, with the toolkit's pure pieces.
//!
//! What a W1b host would do, in small: one `ApplicationHandler`, a map from winit's `WindowId`
//! to each window's own state (window, softbuffer surface, bitmap, `Animator`, damage, timer),
//! one `Gfx` shared by every window (its caches kept once; the toolkit enumerates fonts once per
//! thread either way), events routed by the window id, a window opened at run time from a message sent through the loop's proxy (as
//! "Win+E: new window" would arrive from the single-instance pipe), a window closed while the
//! others keep running, the loop's one wake-up the earliest of every window's deadlines, and
//! the process ending when the last window closes.
//!
//! `cargo run --release --bin windows [-- --gfx-per-window] [-- --seconds N]`.
//! Prints a log line per step and the resident memory (VmRSS) at each.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};

use mdshared_text::Bitmap;
use mdshared_ui::anim::{Animator, Easing, Motion};
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect, rgb};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

/// What reaches the loop from other threads.
#[derive(Debug)]
enum Msg {
    /// Open a window (the pipe's "new window").
    Open(&'static str),
    /// Close the oldest window still open, as its close button would.
    CloseOldest,
    /// Close every window: the process ends with the last one.
    CloseAll,
}

/// One window's own state: everything the toolkit's host now keeps once, per `Host`.
struct Win {
    name: &'static str,
    order: u32,
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    bmp: Bitmap,
    /// Only with `--gfx-per-window`: the window's own fonts and caches, as `host::run` keeps
    /// them today. Otherwise the loop's one `Gfx` draws every window.
    own_gfx: Option<Gfx>,
    anim: Animator,
    scale: f32,
    /// The bar slides from one side to the other each time this comes.
    flip_at: Instant,
    on: bool,
    /// The animator's deadline from the last frame.
    anim_at: Option<Instant>,
    dirty: bool,
    frames: u64,
    events: u64,
    colour: u32,
}

struct Loop {
    gfx: Option<Gfx>,
    gfx_per_window: bool,
    wins: HashMap<WindowId, Win>,
    opened: u32,
    started: Instant,
    pending: Vec<&'static str>,
    /// Things that went wrong (a buffer or present error, a window that never drew): the
    /// process exits with 1 when any happened, so `run.sh` sees it.
    errors: u32,
}

fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        })
        .unwrap_or(0)
}

impl Loop {
    fn log(&self, what: &str) {
        eprintln!(
            "[{:6.0} ms] {what} | windows open: {} | VmRSS {} KiB",
            self.started.elapsed().as_secs_f64() * 1000.0,
            self.wins.len(),
            rss_kib()
        );
    }

    fn open(&mut self, el: &ActiveEventLoop, name: &'static str) {
        let n = self.opened;
        self.opened += 1;
        let attrs = Window::default_attributes()
            .with_title(format!("s6 {name}"))
            .with_decorations(false)
            .with_visible(true)
            .with_inner_size(LogicalSize::new(360.0, 220.0))
            .with_position(LogicalPosition::new(20.0 + 380.0 * f64::from(n), 20.0));
        let window = Rc::new(el.create_window(attrs).expect("window"));
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer context");
        let surface = softbuffer::Surface::new(&context, window.clone()).expect("surface");
        let colours = [0x1f6feb, 0x2da44e, 0xbf3989, 0xd4a72c];
        let own_gfx = self.gfx_per_window.then(Gfx::new);
        let id = window.id();
        self.wins.insert(
            id,
            Win {
                name,
                order: n,
                scale: window.scale_factor() as f32,
                window,
                surface,
                bmp: Bitmap::new(1, 1),
                own_gfx,
                anim: Animator::new(),
                flip_at: Instant::now() + Duration::from_millis(400 + 150 * u64::from(n)),
                on: false,
                anim_at: None,
                dirty: true,
                frames: 0,
                events: 0,
                colour: colours[n as usize % colours.len()],
            },
        );
        self.log(&format!("opened window {name} as {id:?}"));
    }

    fn close(&mut self, el: &ActiveEventLoop, id: WindowId, why: &str) {
        if let Some(w) = self.wins.remove(&id) {
            if w.frames == 0 {
                self.errors += 1;
                eprintln!("error: window {} closed without drawing a frame", w.name);
            }
            self.log(&format!(
                "closed window {} ({why}); it drew {} frames and had {} events",
                w.name, w.frames, w.events
            ));
        }
        if self.wins.is_empty() {
            self.log("last window closed: the loop exits");
            el.exit();
        }
    }

    fn draw(&mut self, id: WindowId) {
        let shared = &mut self.gfx;
        let Some(w) = self.wins.get_mut(&id) else {
            return;
        };
        let size = w.window.inner_size();
        let (dw, dh) = (size.width.max(1), size.height.max(1));
        if w.bmp.width != dw || w.bmp.height != dh {
            w.bmp = Bitmap::new(dw, dh);
            let _ = w
                .surface
                .resize(NonZeroU32::new(dw).unwrap(), NonZeroU32::new(dh).unwrap());
        }
        let now = Instant::now();
        w.anim.begin_frame(now);
        let (lw, lh) = (dw as f32 / w.scale, dh as f32 / w.scale);
        let t = w.anim.toggle(
            "bar",
            w.on,
            Motion::tween(Duration::from_millis(300), Easing::Linear),
        );
        let gfx = match (w.own_gfx.as_mut(), shared.as_mut()) {
            (Some(g), _) => g,
            (None, Some(g)) => g,
            (None, None) => unreachable!(),
        };
        {
            let mut p = Painter::new(&mut w.bmp, gfx, w.scale);
            p.fill(Rect::new(0.0, 0.0, lw, lh), rgb(0xf6f8fa));
            p.fill(Rect::new(0.0, 0.0, lw, 36.0), rgb(w.colour));
            p.text(
                Face::Semibold,
                14.0,
                12.0,
                18.0,
                &format!("Window {} (#{})", w.name, w.order + 1),
                rgb(0xffffff),
                lw - 24.0,
            );
            p.text(
                Face::Ui,
                13.0,
                12.0,
                60.0,
                &format!("frame {}  ·  one process, one loop", w.frames + 1),
                rgb(0x24292f),
                lw - 24.0,
            );
            let track = Rect::new(12.0, 90.0, lw - 24.0, 24.0);
            p.rbox(track, 6.0, rgb(0xd0d7de));
            let knob_w = 80.0;
            let x = track.x + t * (track.w - knob_w);
            p.rbox(Rect::new(x, track.y, knob_w, track.h), 6.0, rgb(w.colour));
        }
        w.anim_at = w.anim.end_frame();
        let errors = &mut self.errors;
        let mut buf = match w.surface.buffer_mut() {
            Ok(b) => b,
            Err(e) => {
                *errors += 1;
                eprintln!("buffer: {e}");
                return;
            }
        };
        for (dst, px) in buf.iter_mut().zip(w.bmp.pixels.chunks_exact(4)) {
            *dst = u32::from(px[0]) | u32::from(px[1]) << 8 | u32::from(px[2]) << 16;
        }
        if let Err(e) = buf.present() {
            *errors += 1;
            eprintln!("present: {e}");
        }
        w.frames += 1;
        w.dirty = false;
    }
}

impl ApplicationHandler<Msg> for Loop {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.opened > 0 {
            return;
        }
        self.log("resumed, no window yet");
        if !self.gfx_per_window {
            self.gfx = Some(Gfx::new());
            self.log("the one shared Gfx made");
        }
        for name in std::mem::take(&mut self.pending) {
            self.open(el, name);
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, msg: Msg) {
        self.log(&format!("message {msg:?}"));
        match msg {
            Msg::Open(name) => self.open(el, name),
            Msg::CloseOldest => {
                if let Some(id) = self
                    .wins
                    .iter()
                    .min_by_key(|(_, w)| w.order)
                    .map(|(id, _)| *id)
                {
                    self.close(el, id, "message");
                }
            }
            Msg::CloseAll => {
                let ids: Vec<_> = self.wins.keys().copied().collect();
                for id in ids {
                    self.close(el, id, "message");
                }
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(w) = self.wins.get_mut(&id) else {
            // An event for a window already closed: winit can still deliver one.
            return;
        };
        w.events += 1;
        match event {
            WindowEvent::CloseRequested => self.close(el, id, "close requested"),
            WindowEvent::Resized(_) => w.dirty = true,
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                w.scale = scale_factor as f32;
                w.dirty = true;
            }
            WindowEvent::Focused(f) => {
                let name = w.name;
                self.log(&format!("window {name} focus {f}"));
            }
            WindowEvent::RedrawRequested => self.draw(id),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        for w in self.wins.values_mut() {
            if now >= w.flip_at {
                w.on = !w.on;
                w.flip_at = now + Duration::from_millis(1000);
                w.dirty = true;
            }
            if w.anim_at.is_some_and(|t| now >= t) {
                w.dirty = true;
            }
            if w.dirty {
                w.window.request_redraw();
            }
            for t in [Some(w.flip_at), w.anim_at].into_iter().flatten() {
                next = Some(next.map_or(t, |n| n.min(t)));
            }
        }
        // One wake-up for the whole loop: the earliest of every window's deadlines.
        el.set_control_flow(match next {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let gfx_per_window = args.iter().any(|a| a == "--gfx-per-window");
    let seconds: u64 = args
        .iter()
        .position(|a| a == "--seconds")
        .and_then(|i| args.get(i + 1)?.parse().ok())
        .unwrap_or(5);
    let started = Instant::now();
    eprintln!(
        "s6 windows: gfx {}; VmRSS at start {} KiB",
        if gfx_per_window { "per window" } else { "shared" },
        rss_kib()
    );
    let event_loop = EventLoop::<Msg>::with_user_event().build().expect("loop");
    let proxy: EventLoopProxy<Msg> = event_loop.create_proxy();
    // The script, from another thread as the pipe and the workers would send it.
    std::thread::spawn(move || {
        let step = Duration::from_millis(seconds * 1000 / 5);
        std::thread::sleep(step);
        let _ = proxy.send_event(Msg::Open("C"));
        std::thread::sleep(step * 2);
        let _ = proxy.send_event(Msg::CloseOldest);
        std::thread::sleep(step * 2);
        let _ = proxy.send_event(Msg::CloseAll);
    });
    let mut app = Loop {
        gfx: None,
        gfx_per_window,
        wins: HashMap::new(),
        opened: 0,
        started,
        pending: vec!["A", "B"],
        errors: 0,
    };
    event_loop.run_app(&mut app).expect("run");
    eprintln!("s6 windows: the loop returned after {:?}", started.elapsed());
    // A, B and C must all have opened and drawn, with no drawing errors.
    if app.opened != 3 || app.errors > 0 {
        eprintln!(
            "s6 windows: FAIL ({} windows opened of 3, {} errors)",
            app.opened, app.errors
        );
        std::process::exit(1);
    }
    eprintln!("s6 windows: PASS");
}
