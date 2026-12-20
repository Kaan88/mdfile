//! The spike's window: `app_skeleton` (title row, caption buttons, the model/draw/event split)
//! with a list of rows in place of its push button. The rows are real files in a fresh
//! temporary directory and can be dragged out to its Explorer destination or back onto the spike.
//!
//! What to look at while it runs (README.md): the lit row follows the pointer during a drag in;
//! the `ticks` counter, which a worker thread advances ten times a second, and the `frames`
//! counter, which counts draws, show whether the window is alive during a drag out.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mdshared_ui::chrome::{self, WinButton};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::{self, App, Button, Config, Cx, Event, Presented};
use mdshared_ui::theme::{DARK, LIGHT, Palette};
use mdshared_ui::window;
use s3_logic::drag::{Dirty, DropState, Dropped, Lit};
use s3_logic::effect;
use s3_logic::rows::{RectF, RowList};
use s3_logic::source::{Source, Step};

use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

#[cfg(not(feature = "patched-toolkit"))]
use crate::defer;
use crate::files::RunFiles;
use crate::hooks::{Hooks, HoverPoint, highlight, trace, wanted_frames};
use crate::ole::{self, SharedView, View};
use crate::proposed::{self, CxModal};

/// What a worker or an OLE callback tells the loop (always through the host's `Proxy`).
enum Msg {
    Tick(Instant),
    /// Rows to draw again: from the drop target, after each OLE call that changed the look.
    Dirty(Dirty, Option<Lit>),
    /// Files dropped on the window.
    Dropped(Vec<String>, Dropped),
    /// A drag out that ran from the pump ended (`Mode::Deferred`); how, in words, and what the
    /// window did while `DoDragDrop` ran (counted right before and after it, so that ticks
    /// queued during a frozen drag and handled after it do not count).
    DragEnded(Result<String, String>, During),
    SmokeDeferred,
}

/// Where `DoDragDrop` is called from (`--inline` on the command line chooses the first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// From inside `App::event`, so inside winit's event handler. The baseline: expected to
    /// freeze the window and hold back the events until the drag ends.
    Inline,
    /// From the message pump, outside every handler (`defer.rs`): the window is expected to
    /// stay alive.
    Deferred,
}

/// The counters as the window has handled them so far, shared with the deferred drag's closure
/// (which runs on the same UI thread, from the pump) so it can read them around `DoDragDrop`.
#[derive(Default)]
struct Live {
    counts: Counts,
    in_drag_out: Cell<bool>,
    copy_checks: RefCell<Vec<JoinHandle<()>>>,
}

impl Live {
    fn verify_copy(&self, files: Arc<RunFiles>, pair: [&'static str; 2], log_start: Instant) {
        // Explorer may return before the copies arrive. Don't keep the modal work running
        // or send Proxy messages that could make the no-ticks repaint probe pass.
        let [first, second] = pair;
        let check = thread::Builder::new()
            .name("s3-copy-check".into())
            .spawn(move || {
                let path = files.destination.display();
                if files.wait_for_destination_pair(pair, Duration::from_secs(2)) {
                    trace(
                        log_start,
                        format_args!("copy destination observed: {path} ({first} + {second})"),
                    );
                } else {
                    trace(
                        log_start,
                        format_args!(
                            "copy destination unconfirmed: {first} + {second} did not match within 2 s in {path}"
                        ),
                    );
                }
            });
        match check {
            Ok(check) => {
                let mut checks = self.copy_checks.borrow_mut();
                checks.retain(|previous| !previous.is_finished());
                checks.push(check);
            }
            Err(e) => trace(
                log_start,
                format_args!(
                    "copy destination unconfirmed: could not start verification for {first} + {second}: {e}"
                ),
            ),
        }
    }
}

#[derive(Default)]
struct Counts {
    frames: AtomicU32,
    ticks: AtomicU32,
}

impl Counts {
    fn read(&self) -> (u32, u32) {
        (self.frames.load(Relaxed), self.ticks.load(Relaxed))
    }
}

/// What happened while `DoDragDrop` ran.
struct During {
    elapsed: Duration,
    frames: u32,
    ticks: u32,
    wanted: u32,
}

impl During {
    const NONE: During = During {
        elapsed: Duration::ZERO,
        frames: 0,
        ticks: 0,
        wanted: 0,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Title,
    Caption(WinButton),
    Row(usize),
}

const ROW_H: f32 = 28.0;
const LIST_X: f32 = 24.0;
const LIST_TOP: f32 = chrome::TITLE_H + 56.0;
const LOG_LINES: usize = 8;

struct Spike {
    pal: Palette,
    view: SharedView,
    hooks: Option<Rc<Hooks>>,
    /// Keeps OLE and the registration alive for the life of the window.
    reg: Option<Rc<ole::Registered>>,
    /// The window's subclass that runs `Mode::Deferred` drags from the pump.
    #[cfg(not(feature = "patched-toolkit"))]
    sub: Option<defer::Installed>,
    mode: Mode,
    running: bool,
    close_after_drag: Option<&'static str>,
    files: Arc<RunFiles>,
    allow_move: bool,
    source: Source,
    hover: Option<Target>,
    pressed: Option<Target>,
    selected: Option<usize>,
    live: Rc<Live>,
    worker_ticks: bool,
    first_present: bool,
    last_frame_trace: Instant,
    drawn_highlight: Option<Lit>,
    presented_highlight: Option<Lit>,
    queued_frame: Option<u64>,
    log: Vec<String>,
    t0: Instant,
    seconds: Option<u64>,
}

fn rect(r: RectF) -> Rect {
    Rect::new(r.x, r.y, r.w, r.h)
}

fn caption(w: f32, b: WinButton) -> Rect {
    let n = match b {
        WinButton::Close => 0,
        WinButton::Max => 1,
        WinButton::Min => 2,
    };
    chrome::win_button_rect(w, n)
}

/// Asks the window for its frame now, from a message handler.
///
/// STOPGAP for PROPOSED host item 4. The host turns the damage the application asked for into
/// a redraw request only at the end of a loop turn (`about_to_wait`, run.rs:1685-1780), and a
/// loop turn does not end while a system loop (`DoDragDrop`, run from the pump) is running: the
/// messages are delivered, the damage is noted, and nothing draws it. Asking winit for the
/// redraw directly (`Window::request_redraw`, which posts an internal paint) gets the frame.
/// The host should do this itself at the end of `Host::call` when damage is waiting.
#[cfg(not(feature = "patched-toolkit"))]
fn frame_please(cx: &mut Cx<'_, Msg>) {
    cx.window().request_redraw();
}

fn queue_deferred(cx: &mut Cx<'_, Msg>, f: impl FnOnce() -> Msg + 'static) -> bool {
    #[cfg(feature = "patched-toolkit")]
    {
        cx.run_modal(f)
    }
    #[cfg(not(feature = "patched-toolkit"))]
    {
        let Some(hwnd) = proposed::hwnd(cx) else {
            return false;
        };
        let proxy = cx.proxy();
        defer::run_later(
            hwnd,
            Box::new(move || {
                proxy.send(f());
            }),
        )
    }
}

struct StillSample {
    point: HoverPoint,
    since: Instant,
    counts: (u32, u32),
    intervals: u32,
    painted: u32,
    reported: bool,
}

impl StillSample {
    fn advance(&mut self, at: Instant, painted: bool) -> Option<Duration> {
        self.intervals += 1;
        self.painted += u32::from(painted);
        let elapsed = at.duration_since(self.since);
        if !self.reported && elapsed >= Duration::from_secs(4) {
            self.reported = true;
            return Some(elapsed);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stationary_interval_reports_once_after_four_seconds() {
        let since = Instant::now();
        let mut sample = StillSample {
            point: HoverPoint {
                screen: (12, 34),
                row: 1,
                changed_at: since,
            },
            since,
            counts: (0, 0),
            intervals: 0,
            painted: 0,
            reported: false,
        };
        for bucket in 1..8 {
            assert_eq!(
                sample.advance(since + Duration::from_millis(500 * bucket), true),
                None
            );
        }
        assert_eq!(
            sample.advance(since + Duration::from_secs(4), false),
            Some(Duration::from_secs(4))
        );
        assert_eq!((sample.painted, sample.intervals), (7, 8));
        assert_eq!(sample.advance(since + Duration::from_secs(5), true), None);
    }
}

fn sample_drag(
    counts: &Counts,
    hover: &Mutex<Option<HoverPoint>>,
    stop: mpsc::Receiver<()>,
    log_start: Instant,
) {
    let mut last = counts.read();
    let mut at = Instant::now();
    let mut still: Option<StillSample> = None;
    while stop.recv_timeout(Duration::from_millis(500)) == Err(mpsc::RecvTimeoutError::Timeout) {
        let now = counts.read();
        let time = Instant::now();
        let point = *hover
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        trace(
            log_start,
            format_args!(
                "drag sample ({} ms): {} fresh frames, {} live Proxy ticks (totals {} frames, {} ticks)",
                at.elapsed().as_millis(),
                now.0 - last.0,
                now.1 - last.1,
                now.0,
                now.1
            ),
        );
        match (point, &mut still) {
            (Some(point), Some(interval)) if interval.point == point => {
                if let Some(elapsed) = interval.advance(time, now.0 > last.0) {
                    trace(
                        log_start,
                        format_args!(
                            "stationary over row {}: {} ms, {} fresh frames, {} live Proxy ticks, {}/{} intervals painted",
                            point.row,
                            elapsed.as_millis(),
                            now.0 - interval.counts.0,
                            now.1 - interval.counts.1,
                            interval.painted,
                            interval.intervals
                        ),
                    );
                }
            }
            (Some(point), _) => {
                still = Some(StillSample {
                    point,
                    since: time,
                    counts: now,
                    intervals: 0,
                    painted: 0,
                    reported: false,
                });
            }
            (None, _) => still = None,
        }
        last = now;
        at = time;
    }
}

fn measured_drag(
    live: &Live,
    registration: &ole::Registered,
    hooks: Rc<Hooks>,
    files: Arc<RunFiles>,
    pair: [&'static str; 2],
    allow_move: bool,
) -> Msg {
    if let Err(e) = files.check_before(pair) {
        return Msg::DragEnded(Err(e.to_string()), During::NONE);
    }
    let log_start = hooks.t0;
    trace(
        log_start,
        format_args!(
            "before drag: destination has neither {} nor {}; both originals match",
            pair[0], pair[1]
        ),
    );
    let (f0, t0) = live.counts.read();
    let w0 = wanted_frames();
    live.in_drag_out.set(true);
    *hooks
        .hover
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    let (result, during) = std::thread::scope(|scope| {
        // The sampler only reads counters. It sends no messages or redraw requests to the UI.
        let (done, stop) = mpsc::channel();
        let counts = &live.counts;
        let hover = &hooks.hover;
        trace(log_start, format_args!("DoDragDrop begin"));
        scope.spawn(move || sample_drag(counts, hover, stop, log_start));
        let start = Instant::now();
        let result = registration.start_drag(files.clone(), pair, hooks.clone(), allow_move);
        let elapsed = start.elapsed();
        live.in_drag_out.set(false);
        let _ = done.send(());
        let (f1, t1) = live.counts.read();
        (
            result,
            During {
                elapsed,
                frames: f1 - f0,
                ticks: t1 - t0,
                wanted: wanted_frames() - w0,
            },
        )
    });
    let copied = result.as_ref().is_ok_and(ole::DragResult::copied);
    let result = result.map(|r| r.describe());
    trace(log_start, format_args!("DoDragDrop returned: {result:?}"));
    if copied {
        live.verify_copy(files.clone(), pair, log_start);
    }
    let mut both_intact = true;
    for name in pair {
        match files.original_intact(name) {
            Ok(true) => trace(log_start, format_args!("original intact: {name}")),
            outcome => {
                trace(
                    log_start,
                    format_args!("original missing or changed: {name} ({outcome:?})"),
                );
                both_intact = false;
            }
        }
    }
    trace(
        log_start,
        format_args!("after drag: both originals intact={both_intact}"),
    );
    Msg::DragEnded(result, during)
}

impl Spike {
    fn status_rect(&self) -> Rect {
        let top = self.view.borrow().list.area();
        Rect::new(LIST_X, top.y + top.h + 12.0, 640.0, 22.0)
    }

    /// Where the log lines are drawn (below the status line).
    fn log_rect(&self, w: f32) -> Rect {
        let st = self.status_rect();
        Rect::new(
            LIST_X,
            st.y + 20.0,
            w - 2.0 * LIST_X,
            18.0 * LOG_LINES as f32 + 8.0,
        )
    }

    fn log(&mut self, line: String) {
        trace(self.t0, format_args!("{line}"));
        self.log.push(line);
        if self.log.len() > LOG_LINES {
            self.log.remove(0);
        }
    }

    /// The list is as wide as the window (minus its margins).
    fn sync_list(&self, cx: &Cx<'_, Msg>) {
        self.view.borrow_mut().list.w = (cx.size().0 - 2.0 * LIST_X).max(120.0);
    }

    fn target(&self, w: f32, x: f32, y: f32) -> Option<Target> {
        if !chrome::NATIVE_FRAME {
            for b in [WinButton::Close, WinButton::Max, WinButton::Min] {
                if caption(w, b).contains(x, y) {
                    return Some(Target::Caption(b));
                }
            }
        }
        let list = self.view.borrow().list;
        if let Some(i) = list.row_at(x, y) {
            Some(Target::Row(i))
        } else if y < chrome::TITLE_H {
            Some(Target::Title)
        } else {
            None
        }
    }

    fn redraw(&self, cx: &mut Cx<'_, Msg>, t: Option<Target>) {
        let w = cx.size().0;
        match t {
            Some(Target::Caption(b)) => cx.request_redraw(caption(w, b)),
            Some(Target::Row(i)) => cx.request_redraw(rect(self.view.borrow().list.rect(i))),
            Some(Target::Title) | None => {}
        }
    }

    /// Drag the fixed pair for this row through `DoDragDrop`.
    fn begin_drag(&mut self, cx: &mut Cx<'_, Msg>, row: usize) {
        let (Some(hooks), Some(registration)) = (self.hooks.clone(), self.reg.clone()) else {
            self.source.finished();
            return;
        };
        if self.running {
            return;
        }
        let pair = RunFiles::pair(row);
        self.log(format!(
            "drag out ({:?}): {} + {}",
            self.mode, pair[0], pair[1]
        ));
        let log_rect = self.log_rect(cx.size().0);
        cx.request_redraw(log_rect);
        self.running = true;
        let live = self.live.clone();
        let files = self.files.clone();
        let allow_move = self.allow_move;
        // The closure owns an OLE registration reference from scheduling until the call returns.
        let drag = move || {
            crate::diagnostics::catch("outgoing drag", || {
                measured_drag(&live, &registration, hooks, files, pair, allow_move)
            })
            .unwrap_or_else(|| {
                live.in_drag_out.set(false);
                Msg::DragEnded(
                    Err("outgoing drag panicked; see the run log".into()),
                    During::NONE,
                )
            })
        };
        match self.mode {
            Mode::Inline => {
                self.pressed = None;
                self.source.finished();
                let result = cx.modal(drag);
                self.message(cx, result);
            }
            Mode::Deferred => {
                #[cfg(not(feature = "patched-toolkit"))]
                if self.sub.is_none() {
                    self.drag_ended(cx, Err("the window is not subclassed".into()), During::NONE);
                    return;
                }
                #[cfg(not(feature = "patched-toolkit"))]
                {
                    let pressed = self.pressed.take();
                    self.redraw(cx, pressed);
                    self.source.finished();
                }
                if queue_deferred(cx, drag) {
                    let frame = cx.next_frame();
                    self.queued_frame = Some(frame);
                    trace(
                        self.t0,
                        format_args!("drag queue requested damage for frame {frame}"),
                    );
                } else {
                    self.drag_ended(cx, Err("could not queue the drag".into()), During::NONE);
                }
            }
        }
    }

    /// The drag is over (or never ran): say what the window did meanwhile.
    fn drag_ended(&mut self, cx: &mut Cx<'_, Msg>, result: Result<String, String>, d: During) {
        if !std::mem::take(&mut self.running) {
            return;
        }
        let failed = result.is_err();
        match result {
            Ok(how) => self.log(format!(
                "drag out {how}; {} ms in DoDragDrop; fresh frames presented: {}; live Proxy \
                 ticks: {}; frame_now calls: {}",
                d.elapsed.as_millis(),
                d.frames,
                d.ticks,
                d.wanted,
            )),
            Err(e) => self.log(format!("drag out failed: {e}")),
        }
        self.queued_frame = None;
        if failed || self.mode == Mode::Inline || !cfg!(feature = "patched-toolkit") {
            self.source.finished();
            let pressed = self.pressed.take();
            self.redraw(cx, pressed);
        }
        if let Some(reason) = self.close_after_drag.take() {
            self.close(cx, reason);
            return;
        }
        cx.request_redraw_all();
    }

    fn close(&mut self, cx: &mut Cx<'_, Msg>, reason: &'static str) {
        if self.running {
            if self.close_after_drag.is_none() {
                self.close_after_drag = Some(reason);
                self.log(format!("close deferred until drag ends ({reason})"));
            }
            return;
        }
        self.log(format!("closing window ({reason})"));
        self.hooks.take();
        self.reg.take();
        cx.exit();
    }
}

impl App for Spike {
    type Message = Msg;

    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        let proxy = cx.proxy();
        if self.worker_ticks {
            std::thread::spawn({
                let proxy = proxy.clone();
                move || loop {
                    std::thread::sleep(Duration::from_millis(100));
                    if !proxy.send(Msg::Tick(Instant::now())) {
                        break;
                    }
                }
            });
        }

        // The OLE callbacks reach the application only by message (they run inside OLE calls,
        // where the host has the application borrowed) and by the shared view.
        let (on_changed, on_dropped) = (proxy.clone(), proxy);
        let hooks = Rc::new(Hooks {
            t0: self.t0,
            hover: Mutex::new(None),
            changed: Box::new(move |d, lit| {
                on_changed.send(Msg::Dirty(d, lit));
            }),
            dropped: Box::new(move |paths, d| {
                on_dropped.send(Msg::Dropped(paths, d));
            }),
            frame_now: cx.frame_now_handle(),
        });
        self.sync_list(cx);

        match proposed::hwnd(cx) {
            // No key held: copy. (mdfile will say move on the same volume.)
            Some(h) => {
                match ole::register(h, self.view.clone(), hooks.clone(), effect::COPY) {
                    Ok(r) => {
                        self.reg = Some(Rc::new(r));
                        self.hooks = Some(hooks);
                        self.log("spike drop target registered".into());
                    }
                    Err(e) => self.log(format!("NO DROP TARGET: {e}")),
                }
                #[cfg(not(feature = "patched-toolkit"))]
                if self.mode == Mode::Deferred {
                    self.sub = defer::install(h);
                    self.log(format!(
                        "SetWindowSubclass: {}",
                        i32::from(self.sub.is_some())
                    ));
                }
            }
            None => self.log("no HWND from the window".into()),
        }
        let toolkit = if cfg!(feature = "patched-toolkit") {
            "patched"
        } else {
            "pinned"
        };
        self.log(format!(
            "mode {:?}, toolkit {toolkit}, worker ticks {}, display scale {:.0}%",
            self.mode,
            if self.worker_ticks { "on" } else { "off" },
            cx.scale() * 100.0
        ));
        if let Some(s) = self.seconds {
            cx.timer_at("close", cx.now() + Duration::from_secs(s));
            if self.mode == Mode::Deferred {
                #[cfg(not(feature = "patched-toolkit"))]
                if self.sub.is_none() {
                    return;
                }
                let t0 = self.t0;
                let queued = queue_deferred(cx, move || {
                    trace(t0, format_args!("smoke: deferred closure ran"));
                    Msg::SmokeDeferred
                });
                self.log(format!("smoke: deferred closure queued={queued}"));
                cx.request_redraw(self.log_rect(cx.size().0));
            }
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        self.sync_list(cx);
        let w = cx.size().0;
        match event {
            Event::PointerMove { x, y } => {
                let t = self.target(w, x, y);
                if t != self.hover {
                    self.redraw(cx, self.hover);
                    self.redraw(cx, t);
                    self.hover = t;
                }
                if let Step::Start(row) = self.source.moved(x, y) {
                    self.begin_drag(cx, row);
                }
            }
            Event::PointerLeave => {
                let t = self.hover.take();
                self.redraw(cx, t);
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => match self.target(w, x, y) {
                Some(Target::Title) if clicks == 2 => cx.title_double_click(),
                Some(Target::Title) => cx.drag_window(),
                t => {
                    if let Some(Target::Row(i)) = t {
                        self.source.press(x, y, i);
                    }
                    self.pressed = t;
                    self.redraw(cx, t);
                }
            },
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                let t = self.pressed.take();
                self.redraw(cx, t);
                if let Step::Click(row) = self.source.release() {
                    let before = self.selected.replace(row);
                    self.redraw(cx, before.map(Target::Row));
                    self.redraw(cx, Some(Target::Row(row)));
                }
                if let Some(t) = t.filter(|&t| self.target(w, x, y) == Some(t)) {
                    match t {
                        Target::Caption(WinButton::Close) => self.close(cx, "caption button"),
                        Target::Caption(WinButton::Max) => cx.toggle_maximize(),
                        Target::Caption(WinButton::Min) => cx.minimize(),
                        Target::Row(_) | Target::Title => {}
                    }
                }
            }
            Event::PressLost {
                button: Button::Left,
            } => {
                if self.running {
                    trace(self.t0, format_args!("host sent PressLost (left button)"));
                }
                self.source.finished();
                let t = self.pressed.take();
                self.redraw(cx, t);
            }
            #[cfg(feature = "patched-toolkit")]
            Event::ModalDropped => {
                self.source.finished();
                let t = self.pressed.take();
                self.redraw(cx, t);
                self.drag_ended(
                    cx,
                    Err("host dropped queued modal work".into()),
                    During::NONE,
                );
            }
            Event::Focus(_) => cx.request_redraw_all(),
            Event::CloseRequested => self.close(cx, "close requested"),
            _ => {}
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        match message {
            Msg::Tick(sent) => {
                let n = self.live.counts.ticks.fetch_add(1, Relaxed) + 1;
                if n.is_multiple_of(10)
                    && (self.live.in_drag_out.get() || self.view.borrow().drop.active())
                {
                    trace(
                        self.t0,
                        format_args!(
                            "live Proxy tick {n}, delivery lag {} ms",
                            sent.elapsed().as_millis()
                        ),
                    );
                }
                cx.request_redraw(self.status_rect());
            }
            Msg::DragEnded(result, during) => {
                self.drag_ended(cx, result, during);
            }
            Msg::Dirty(d, lit) => {
                let list = self.view.borrow().list;
                for r in d.rows() {
                    cx.request_redraw(rect(list.rect(r)));
                }
                // The log below changes too, and drawing is clipped to the damage.
                let log_rect = self.log_rect(cx.size().0);
                cx.request_redraw(log_rect);
                self.log(format!("Proxy highlight: {}", highlight(lit)));
            }
            Msg::Dropped(paths, d) => {
                let on = d.row.map_or("the list".to_string(), |r| format!("row {r}"));
                self.log(format!(
                    "DROP of {} on {on}: {}: {}",
                    paths.len(),
                    effect::label(d.effect),
                    paths.join(", ")
                ));
                cx.request_redraw_all();
            }
            Msg::SmokeDeferred => {
                self.log("smoke: deferred result delivered by Proxy".into());
                return;
            }
        }
        #[cfg(not(feature = "patched-toolkit"))]
        frame_please(cx);
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name == "close" {
            self.close(cx, "smoke timer");
        }
    }

    fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
        if let Some(error) = &report.error {
            trace(
                self.t0,
                format_args!("frame {} present failed: {error}", report.frame),
            );
        }
        if !report.ok || !report.on_screen {
            return;
        }
        if !self.first_present {
            self.first_present = true;
            let visible =
                proposed::hwnd(cx).is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd) }.as_bool());
            trace(
                self.t0,
                format_args!(
                    "window shown: Win32 visible={visible}, first present OK, focused={}, display scale {:.0}%",
                    cx.window().has_focus(),
                    cx.scale() * 100.0
                ),
            );
        }
        if report.repeat {
            return;
        }
        let frames = self.live.counts.frames.fetch_add(1, Relaxed) + 1;
        if self.queued_frame.is_some_and(|frame| report.frame >= frame) {
            self.queued_frame = None;
            trace(
                self.t0,
                format_args!(
                    "queued drag damage presented at frame {}; inside DoDragDrop={}",
                    report.frame,
                    self.live.in_drag_out.get()
                ),
            );
        }
        let changed = self.drawn_highlight != self.presented_highlight;
        let during_drag = self.live.in_drag_out.get() || self.view.borrow().drop.active();
        if changed || (during_drag && self.last_frame_trace.elapsed() >= Duration::from_secs(1)) {
            self.last_frame_trace = Instant::now();
            self.presented_highlight = self.drawn_highlight;
            trace(
                self.t0,
                format_args!(
                    "fresh frame {} presented ({} total, {} Proxy ticks); {}",
                    report.frame,
                    frames,
                    self.live.counts.ticks.load(Relaxed),
                    highlight(self.drawn_highlight)
                ),
            );
        }
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, damage: Rect) {
        self.sync_list(cx);
        let pal = self.pal;
        let (w, _) = cx.size();
        p.fill(damage, pal.page);

        let title = Rect::new(0.0, 0.0, w, chrome::TITLE_H);
        p.fill(title, pal.title);
        let ink = if cx.focused() { pal.text } else { pal.muted };
        p.text(
            Face::Semibold,
            13.0,
            16.0,
            title.cy(),
            cx.title(),
            ink,
            400.0,
        );
        if !chrome::NATIVE_FRAME {
            for b in [WinButton::Min, WinButton::Max, WinButton::Close] {
                let t = Some(Target::Caption(b));
                chrome::draw_win_button(
                    p,
                    &pal,
                    b,
                    caption(w, b),
                    cx.maximized(),
                    self.hover == t,
                    self.pressed == t,
                );
            }
            let mut max = caption(w, WinButton::Max);
            if !cx.maximized() {
                max.y += window::EDGE;
                max.h -= window::EDGE;
            }
            cx.set_maximize_button(Some(max));
        }

        p.text(
            Face::Ui,
            12.0,
            LIST_X,
            chrome::TITLE_H + 28.0,
            "Drag a pair to Explorer, or drop files from Explorer onto a row.",
            pal.muted,
            w - 2.0 * LIST_X,
        );

        let (list, lit) = {
            let v = self.view.borrow();
            (v.list, v.drop.lit())
        };
        // Record the highlight only when the frame draws damage covering the changed row(s).
        if [lit, self.drawn_highlight].into_iter().flatten().all(|l| {
            let r = rect(list.rect(l.row));
            damage.contains(r.cx(), r.cy())
        }) {
            self.drawn_highlight = lit;
        }
        for (i, &name) in self.files.names().iter().enumerate() {
            let r = rect(list.rect(i));
            let target = Some(Target::Row(i));
            let fill = if self.selected == Some(i) {
                pal.on
            } else if self.hover == target {
                pal.hover
            } else {
                pal.pane
            };
            p.fill(r, fill);
            let is_lit = lit.filter(|l| l.row == i);
            if is_lit.is_some() {
                // The row under the pointer during a drag: the drop target's own highlight.
                p.frame(r.inset(1.0), 4.0, pal.hover, pal.accent);
            }
            p.text(
                Face::Ui,
                13.0,
                r.x + 10.0,
                r.cy(),
                name,
                pal.text,
                r.w - 120.0,
            );
            if let Some(l) = is_lit {
                p.text(
                    Face::Semibold,
                    12.0,
                    r.x + r.w - 100.0,
                    r.cy(),
                    effect::label(l.effect),
                    pal.accent,
                    90.0,
                );
            }
        }

        let st = self.status_rect();
        let (frames, ticks) = self.live.counts.read();
        let status = format!(
            "ticks {}   frames presented {}   frame_now calls: {}",
            ticks,
            frames + 1,
            wanted_frames()
        );
        p.text(Face::Ui, 12.0, st.x, st.cy(), &status, pal.text, st.w);
        for (i, line) in self.log.iter().enumerate() {
            p.text(
                Face::Ui,
                12.0,
                LIST_X,
                st.y + 32.0 + 18.0 * i as f32,
                line,
                pal.muted,
                w - 2.0 * LIST_X,
            );
        }
    }
}

pub fn main() {
    use crate::diagnostics::line;
    let mut args = std::env::args().skip(1);
    let mut seconds = None;
    let mut mode = Mode::Deferred;
    let mut worker_ticks = true;
    let mut allow_move = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--seconds" => seconds = args.next().and_then(|s| s.parse().ok()),
            "--inline" => mode = Mode::Inline,
            "--no-ticks" => worker_ticks = false,
            "--allow-move" => allow_move = true,
            other => line(format_args!(
                "s3-ole: unknown option {other} (use --inline, --no-ticks, --allow-move, --seconds N)"
            )),
        }
    }
    let files = match RunFiles::create() {
        Ok(f) => f,
        Err(e) => {
            line(format_args!("s3-ole: cannot make the test files: {e}"));
            std::process::exit(1);
        }
    };
    line(format_args!(
        "test source directory: {}",
        files.source.display()
    ));
    line(format_args!(
        "Explorer drag-in directory: {}",
        files.incoming.display()
    ));
    line(format_args!(
        "Explorer destination directory: {}",
        files.destination.display()
    ));
    line(format_args!(
        "outgoing effects: {}",
        if allow_move {
            "Copy, Move (--allow-move)"
        } else {
            "Copy only"
        }
    ));
    if seconds.is_none() {
        for dir in [&files.incoming, &files.destination] {
            if let Err(e) = files.open_in_explorer(dir) {
                line(format_args!(
                    "s3-ole: could not open Explorer at {}: {e}",
                    dir.display()
                ));
            }
        }
    }
    let dark = mdshared_ui::platform::system_is_dark();
    let view = Rc::new(RefCell::new(View {
        drop: DropState::default(),
        list: RowList {
            x: LIST_X,
            top: LIST_TOP,
            w: 400.0,
            row_h: ROW_H,
            count: files.names().len(),
        },
    }));
    let t0 = Instant::now();
    let live = Rc::new(Live::default());
    let app = Spike {
        pal: if dark { DARK } else { LIGHT },
        view,
        hooks: None,
        reg: None,
        #[cfg(not(feature = "patched-toolkit"))]
        sub: None,
        mode,
        running: false,
        close_after_drag: None,
        files: Arc::new(files),
        allow_move,
        source: Source::default(),
        hover: None,
        pressed: None,
        selected: None,
        live: live.clone(),
        worker_ticks,
        first_present: false,
        last_frame_trace: t0,
        drawn_highlight: None,
        presented_highlight: None,
        queued_frame: None,
        log: Vec::new(),
        t0,
        seconds,
    };
    let config = Config::new("S3: OLE drag and drop")
        .size(720.0, 470.0)
        .min_size(420.0, 400.0)
        .app_id("mdfile-spike-s3")
        .dark(dark)
        .background(seconds.is_some())
        .background_from_env();
    #[cfg(feature = "patched-toolkit")]
    let config = config.os_drag_and_drop(false);
    let result = host::run(config, app);
    for check in live.copy_checks.take() {
        let _ = check.join();
    }
    if let Err(e) = result {
        line(format_args!("s3-ole: {e}"));
        std::process::exit(1);
    }
    line(format_args!("S3 event loop exited"));
}
