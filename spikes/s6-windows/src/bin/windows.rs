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
//! Windows also accepts `--screenshot PATH` for a capture of the three spike HWNDs.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use mdshared_text::Bitmap;
use mdshared_ui::anim::{Animator, Easing, Motion};
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect, rgb};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

#[cfg(windows)]
#[path = "windows/probe.rs"]
mod probe;

/// What reaches the loop from other threads.
#[derive(Debug)]
enum Msg {
    /// Open a window (the pipe's "new window").
    Open(&'static str),
    #[cfg(windows)]
    Resize,
    #[cfg(windows)]
    Inspect,
    /// Close the oldest window still open, as its close button would.
    CloseOldest,
    #[cfg(not(windows))]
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
    #[cfg(windows)]
    checks: probe::WindowChecks,
}

#[cfg(windows)]
#[derive(Clone, Copy)]
enum CloseProgress {
    Idle,
    Destroying {
        id: WindowId,
        handle: windows::Win32::Foundation::HWND,
        name: &'static str,
        notified: bool,
        deadline: Instant,
    },
    Verifying {
        survivors: usize,
        earliest: Instant,
        deadline: Instant,
    },
}

struct Loop {
    gfx: Option<Gfx>,
    gfx_per_window: bool,
    wins: HashMap<WindowId, Win>,
    opened: u32,
    started: Instant,
    ready: Option<Sender<()>>,
    #[cfg(windows)]
    screenshot: Option<std::path::PathBuf>,
    #[cfg(windows)]
    closing: CloseProgress,
    #[cfg(windows)]
    close_interval: Duration,
    /// Things that went wrong (a buffer or present error, a window that never drew): the
    /// process exits with 1 when any happened, so `run.sh` sees it.
    errors: u32,
}

#[cfg(not(windows))]
fn memory() -> String {
    let rss = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        })
        .unwrap_or(0);
    format!("VmRSS {rss} KiB")
}

#[cfg(windows)]
use probe::memory;

impl Loop {
    fn log(&self, what: &str) {
        eprintln!(
            "[{:6.0} ms] {what} | windows open: {} | {}",
            self.started.elapsed().as_secs_f64() * 1000.0,
            self.wins.len(),
            memory()
        );
    }

    fn open(&mut self, el: &ActiveEventLoop, name: &'static str) {
        let n = self.opened;
        self.opened += 1;
        let attrs = Window::default_attributes()
            .with_title(format!("s6 {name}"))
            .with_decorations(cfg!(windows))
            .with_visible(!cfg!(windows))
            .with_inner_size(LogicalSize::new(360.0, 220.0))
            .with_position(LogicalPosition::new(20.0 + 380.0 * f64::from(n), 20.0));
        #[cfg(windows)]
        let attrs = probe::attributes(el, attrs);
        let window = Rc::new(el.create_window(attrs).expect("window"));
        #[cfg(windows)]
        {
            if let Err(e) = probe::place(&window, n) {
                eprintln!("error: window {name} {e}");
                self.errors += 1;
                el.exit();
                return;
            }
            if let Err(e) = probe::configure(&window, n) {
                eprintln!("error: {name} Windows setup: {e}");
                self.errors += 1;
            }
            window.set_visible(true);
        }
        let context = softbuffer::Context::new(window.clone()).expect("softbuffer context");
        let surface = softbuffer::Surface::new(&context, window.clone()).expect("surface");
        let colours = [0x1f6feb, 0x2da44e, 0xbf3989, 0xd4a72c];
        let own_gfx = self.gfx_per_window.then(Gfx::new);
        let id = window.id();
        #[cfg(windows)]
        let checks = probe::WindowChecks::new(window.inner_size());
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
                #[cfg(windows)]
                checks,
            },
        );
        self.log(&format!("opened window {name} as {id:?}"));
        #[cfg(windows)]
        probe::focus(self, &format!("after opening {name}"));
    }

    fn close(&mut self, _el: &ActiveEventLoop, id: WindowId, why: &str) {
        #[cfg(windows)]
        if !matches!(self.closing, CloseProgress::Idle) {
            eprintln!("error: close requested while a previous close is being verified");
            self.errors += 1;
            return;
        }
        if let Some(w) = self.wins.remove(&id) {
            if w.frames == 0 {
                self.errors += 1;
                eprintln!("error: window {} closed without drawing a frame", w.name);
            }
            #[cfg(windows)]
            {
                self.errors += w.checks.finish(&w);
                self.closing = CloseProgress::Destroying {
                    id,
                    handle: probe::hwnd(&w.window),
                    name: w.name,
                    notified: false,
                    deadline: Instant::now() + Duration::from_secs(2),
                };
            }
            let summary = format!(
                "requested close of window {} ({why}); {} draw calls returned Ok and {} events arrived",
                w.name, w.frames, w.events
            );
            drop(w);
            self.log(&summary);
        }
        #[cfg(not(windows))]
        if self.wins.is_empty() {
            self.log("last window closed: the loop exits");
            _el.exit();
        }
    }

    fn close_oldest(&mut self, el: &ActiveEventLoop) {
        if let Some(id) = self
            .wins
            .iter()
            .min_by_key(|(_, w)| w.order)
            .map(|(id, _)| *id)
        {
            self.close(el, id, "script");
        }
    }

    #[cfg(windows)]
    fn advance_close(&mut self, el: &ActiveEventLoop, now: Instant) -> Option<Instant> {
        match self.closing {
            CloseProgress::Idle => None,
            CloseProgress::Destroying {
                id,
                name,
                handle,
                notified,
                deadline,
            } => {
                if !notified {
                    if now >= deadline {
                        eprintln!("error: window {name} did not emit winit Destroyed for {id:?}");
                        self.errors += 1;
                        el.exit();
                    }
                    return Some(deadline);
                }
                self.log(&format!(
                    "window {name} {id:?} destroyed (winit Destroyed; secondary IsWindow = {})",
                    probe::is_window(handle)
                ));
                if self.wins.is_empty() {
                    self.closing = CloseProgress::Idle;
                    self.log("last window closed: the loop exits");
                    el.exit();
                    return None;
                }
                for survivor in self.wins.values_mut() {
                    survivor.checks.follow_close(survivor.frames);
                    survivor.dirty = true;
                }
                let earliest = now + self.close_interval;
                let deadline = earliest + Duration::from_secs(2);
                self.closing = CloseProgress::Verifying {
                    survivors: self.wins.len(),
                    earliest,
                    deadline,
                };
                Some(earliest)
            }
            CloseProgress::Verifying {
                survivors,
                earliest,
                deadline,
            } => {
                if self.wins.len() != survivors || survivors == 0 {
                    eprintln!("error: the expected {survivors} survivors are no longer present");
                    self.errors += 1;
                    el.exit();
                    return None;
                }
                if now < earliest {
                    return Some(earliest);
                }
                if self.wins.values().all(|w| w.checks.verified_survival()) {
                    self.log(&format!(
                        "all {survivors} survivors verified before next close"
                    ));
                    self.closing = CloseProgress::Idle;
                    self.close_oldest(el);
                    // The previous branch's destroy handling will take over when winit wakes.
                    return Some(now + Duration::from_secs(2));
                }
                if now >= deadline {
                    for w in self.wins.values() {
                        self.errors += w.checks.check_survival(w);
                    }
                    el.exit();
                }
                Some(deadline)
            }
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
            if let Err(e) = w
                .surface
                .resize(NonZeroU32::new(dw).unwrap(), NonZeroU32::new(dh).unwrap())
            {
                self.errors += 1;
                eprintln!("surface resize: {e}");
                return;
            }
            w.bmp = Bitmap::new(dw, dh);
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
            return;
        }
        w.frames += 1;
        w.dirty = false;
        #[cfg(windows)]
        probe::verify_after_frame(w, size);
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
        #[cfg(windows)]
        probe::log_monitors(el);
        self.open(el, "A");
        #[cfg(not(windows))]
        self.open(el, "B");
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(());
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, msg: Msg) {
        self.log(&format!("message {msg:?}"));
        match msg {
            Msg::Open(name) => self.open(el, name),
            #[cfg(windows)]
            Msg::Resize => probe::resize(self),
            #[cfg(windows)]
            Msg::Inspect => {
                if let Err(e) = probe::inspect(self) {
                    self.errors += 1;
                    eprintln!("error: inspection: {e}");
                }
                probe::move_for_dpi(self, el);
            }
            Msg::CloseOldest => {
                #[cfg(windows)]
                if self.wins.len() != 3 {
                    eprintln!("error: expected all three windows to start the close sequence");
                    self.errors += 1;
                    el.exit();
                    return;
                }
                self.close_oldest(el);
            }
            #[cfg(not(windows))]
            Msg::CloseAll => {
                let ids: Vec<_> = self.wins.keys().copied().collect();
                for id in ids {
                    self.close(el, id, "message");
                }
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        #[cfg(windows)]
        if let WindowEvent::Destroyed = event {
            match &mut self.closing {
                CloseProgress::Destroying {
                    id: closing_id,
                    notified,
                    ..
                } if *closing_id == id => {
                    *notified = true;
                }
                _ if self.wins.contains_key(&id) => {
                    eprintln!("error: window {id:?} was destroyed outside the close sequence");
                    self.errors += 1;
                    el.exit();
                }
                _ => {}
            }
            return;
        }
        let Some(w) = self.wins.get_mut(&id) else {
            // An event for a window already closed: winit can still deliver one.
            return;
        };
        w.events += 1;
        match event {
            WindowEvent::CloseRequested => self.close(el, id, "close requested"),
            WindowEvent::Resized(_size) => {
                w.dirty = true;
                #[cfg(windows)]
                {
                    w.checks.resized |= w.checks.resize_target == Some(_size);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                w.scale = scale_factor as f32;
                w.dirty = true;
                #[cfg(windows)]
                {
                    eprintln!("window {} scale event: {scale_factor}", w.name);
                    w.checks.scale_event = true;
                }
            }
            WindowEvent::Focused(f) => {
                let name = w.name;
                self.log(&format!("window {name} focus {f}"));
                #[cfg(windows)]
                probe::focus(self, "focus event");
            }
            WindowEvent::RedrawRequested => self.draw(id),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if el.exiting() {
            return;
        }
        let now = Instant::now();
        #[cfg(windows)]
        let mut next = self.advance_close(el, now);
        #[cfg(windows)]
        if el.exiting() {
            el.set_control_flow(ControlFlow::Poll);
            return;
        }
        #[cfg(not(windows))]
        let mut next: Option<Instant> = None;
        for w in self.wins.values_mut() {
            #[cfg(windows)]
            if let Some(retry) = w.checks.retry_readback_at {
                if now >= retry {
                    w.checks.retry_readback_at = None;
                    w.dirty = true;
                } else {
                    next = Some(next.map_or(retry, |n| n.min(retry)));
                }
            }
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
    #[cfg(windows)]
    probe::set_app_id().expect("set the process AppUserModelID");
    eprintln!(
        "s6 windows: gfx {}; at start {}",
        if gfx_per_window {
            "per window"
        } else {
            "shared"
        },
        memory()
    );
    let event_loop = EventLoop::<Msg>::with_user_event().build().expect("loop");
    let proxy: EventLoopProxy<Msg> = event_loop.create_proxy();
    let (ready_tx, ready_rx) = mpsc::channel();
    // The script, from another thread as the pipe and the workers would send it.
    std::thread::spawn(move || {
        if ready_rx.recv().is_err() {
            return;
        }
        let tick = Duration::from_millis(seconds * 1000 / 10);
        std::thread::sleep(tick);
        #[cfg(windows)]
        let _ = proxy.send_event(Msg::Open("B"));
        std::thread::sleep(tick);
        let _ = proxy.send_event(Msg::Open("C"));
        std::thread::sleep(tick);
        #[cfg(windows)]
        let _ = proxy.send_event(Msg::Resize);
        std::thread::sleep(tick * 2);
        #[cfg(windows)]
        let _ = proxy.send_event(Msg::Inspect);
        std::thread::sleep(tick);
        let _ = proxy.send_event(Msg::CloseOldest);
        #[cfg(not(windows))]
        {
            std::thread::sleep(tick * 4);
            let _ = proxy.send_event(Msg::CloseAll);
        }
    });
    let mut app = Loop {
        gfx: None,
        gfx_per_window,
        wins: HashMap::new(),
        opened: 0,
        started,
        ready: Some(ready_tx),
        #[cfg(windows)]
        screenshot: args
            .windows(2)
            .find(|pair| pair[0] == "--screenshot")
            .map(|pair| std::path::PathBuf::from(&pair[1])),
        #[cfg(windows)]
        closing: CloseProgress::Idle,
        #[cfg(windows)]
        close_interval: Duration::from_millis(seconds * 1000 / 5),
        errors: 0,
    };
    event_loop.run_app(&mut app).expect("run");
    eprintln!(
        "s6 windows: the loop returned after {:?}",
        started.elapsed()
    );
    // A, B and C must all have opened and drawn, with no drawing errors.
    #[cfg(windows)]
    if !matches!(app.closing, CloseProgress::Idle) || !app.wins.is_empty() {
        eprintln!("error: loop returned before every HWND was confirmed destroyed");
        app.errors += 1;
    }
    if app.opened != 3 || app.errors > 0 {
        eprintln!(
            "s6 windows: FAIL ({} windows opened of 3, {} errors)",
            app.opened, app.errors
        );
        std::process::exit(1);
    }
    eprintln!("s6 windows: PASS");
}
