//! The spike's window: `app_skeleton` (title row, caption buttons, the model/draw/event split)
//! with a list of rows in place of its push button. The rows are real files in
//! `%TEMP%\s3-ole`, so they can be dragged out to Explorer and the desktop; the rows are also
//! the drop target for files dragged in.
//!
//! What to look at while it runs (README.md): the lit row follows the pointer during a drag in;
//! the `ticks` counter, which a worker thread advances ten times a second, and the `frames`
//! counter, which counts draws, show whether the window is alive during a drag out.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use mdshared_ui::chrome::{self, WinButton};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::{self, App, Button, Config, Cx, Event};
use mdshared_ui::theme::{DARK, LIGHT, Palette};
use mdshared_ui::window;
use s3_logic::drag::{Dirty, DropState, Dropped};
use s3_logic::effect;
use s3_logic::rows::{RectF, RowList};
use s3_logic::source::{Source, Step};

use windows::Win32::Foundation::HWND;

use crate::defer;
use crate::hooks::{Hooks, wanted_frames};
use crate::ole::{self, SharedView, View};
use crate::proposed::{self, CxModal};

/// What a worker or an OLE callback tells the loop (always through the host's `Proxy`).
enum Msg {
    Tick(u32),
    /// Rows to draw again: from the drop target, after each OLE call that changed the look.
    Dirty(Dirty),
    /// Files dropped on the window.
    Dropped(Vec<String>, Dropped),
    /// A drag out that ran from the pump ended (`Mode::Deferred`); how, in words, and what the
    /// window did while `DoDragDrop` ran (counted right before and after it, so that ticks
    /// queued during a frozen drag and handled after it do not count).
    DragEnded(Result<String, String>, During),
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

/// What a drag out started with, to say what happened during it.
struct DragRun {
    started: Instant,
}

/// The counters as the window has handled them so far, shared with the deferred drag's closure
/// (which runs on the same UI thread, from the pump) so it can read them around `DoDragDrop`.
#[derive(Default)]
struct Live {
    frames: Cell<u32>,
    ticks: Cell<u32>,
}

/// What happened while `DoDragDrop` ran.
struct During {
    frames: u32,
    ticks: u32,
    wanted: u32,
}

impl During {
    const NONE: During = During { frames: 0, ticks: 0, wanted: 0 };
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
const FILES: [&str; 6] = [
    "alpha.txt",
    "bravo.txt",
    "charlie.txt",
    "delta.txt",
    "echo.txt",
    "foxtrot.txt",
];
const LOG_LINES: usize = 8;

struct Spike {
    pal: Palette,
    view: SharedView,
    hooks: Option<Rc<Hooks>>,
    /// Keeps OLE and the registration alive for the life of the window.
    #[allow(dead_code)]
    reg: Option<ole::Registered>,
    /// The window's subclass that runs `Mode::Deferred` drags from the pump.
    #[allow(dead_code)]
    sub: Option<defer::Installed>,
    hwnd: Option<HWND>,
    mode: Mode,
    run: Option<DragRun>,
    /// Full paths of the rows, in order.
    files: Vec<String>,
    source: Source,
    hover: Option<Target>,
    pressed: Option<Target>,
    selected: Option<usize>,
    ticks: u32,
    frames: u32,
    live: Rc<Live>,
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
fn frame_please(cx: &mut Cx<'_, Msg>) {
    cx.window().request_redraw();
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

impl Spike {
    fn status_rect(&self) -> Rect {
        let top = self.view.borrow().list.area();
        Rect::new(LIST_X, top.y + top.h + 12.0, 640.0, 22.0)
    }

    /// Where the log lines are drawn (below the status line).
    fn log_rect(&self, w: f32) -> Rect {
        let st = self.status_rect();
        Rect::new(LIST_X, st.y + 20.0, w - 2.0 * LIST_X, 18.0 * LOG_LINES as f32 + 8.0)
    }

    fn log(&mut self, line: String) {
        let line = format!("{:7.2}s  {line}", self.t0.elapsed().as_secs_f32());
        eprintln!("{line}");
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

    /// The press on a row moved past the threshold: run the drag of that row and the one after
    /// it (two files) through `DoDragDrop`. It returns when the drag ends.
    fn begin_drag(&mut self, cx: &mut Cx<'_, Msg>, row: usize) {
        let Some(hooks) = self.hooks.clone() else {
            return;
        };
        if self.run.is_some() {
            return;
        }
        let n = self.files.len();
        let (a, b) = (self.files[row].clone(), self.files[(row + 1) % n].clone());
        self.log(format!(
            "drag out ({:?}): {} + {}",
            self.mode,
            file_name(&a),
            file_name(&b)
        ));
        let log_rect = self.log_rect(cx.size().0);
        cx.request_redraw(log_rect);
        let (f0, t0, w0) = (self.frames, self.ticks, wanted_frames());
        self.run = Some(DragRun { started: Instant::now() });
        // The drag loop takes the button's release: give the press up by hand (the host's
        // `modal` / `run_modal` would send `PressLost` for it).
        self.source.finished();
        self.pressed = None;
        match self.mode {
            Mode::Inline => {
                // Inside the handler we are in now. The host would own this call (`Cx::modal`).
                let result = cx.modal(|| ole::start_drag(&[a.as_str(), b.as_str()], hooks));
                // Still inside the same handler: nothing was handled meanwhile, so these are the
                // counters right after `DoDragDrop`.
                let during = During {
                    frames: self.frames - f0,
                    ticks: self.ticks.saturating_sub(t0),
                    wanted: wanted_frames() - w0,
                };
                self.drag_ended(cx, result.map(|r| r.describe()), during);
            }
            Mode::Deferred => {
                let Some(hwnd) = self.hwnd else {
                    return self.drag_ended(cx, Err("no window handle".into()), During::NONE);
                };
                // Without the subclass nothing would run the queued closure, and `self.run`
                // would stay taken for good.
                if self.sub.is_none() {
                    let e = "the window is not subclassed".into();
                    return self.drag_ended(cx, Err(e), During::NONE);
                }
                let proxy = cx.proxy();
                let live = self.live.clone();
                // Run from the pump once this handler has returned (the host would own this:
                // `Cx::run_modal`). The result comes back as a message.
                let queued = defer::run_later(
                    hwnd,
                    Box::new(move || {
                        // Counted here, around the call, not when `DragEnded` is handled: ticks
                        // queued during a frozen drag are handled before that message.
                        let (f0, t0, w0) = (live.frames.get(), live.ticks.get(), wanted_frames());
                        let result = ole::start_drag(&[a.as_str(), b.as_str()], hooks)
                            .map(|r| r.describe());
                        let during = During {
                            frames: live.frames.get() - f0,
                            ticks: live.ticks.get().saturating_sub(t0),
                            wanted: wanted_frames() - w0,
                        };
                        proxy.send(Msg::DragEnded(result, during));
                    }),
                );
                if !queued {
                    self.drag_ended(cx, Err("could not queue the drag".into()), During::NONE);
                }
            }
        }
    }

    /// The drag is over (or never ran): say what the window did meanwhile.
    fn drag_ended(&mut self, cx: &mut Cx<'_, Msg>, result: Result<String, String>, d: During) {
        let Some(run) = self.run.take() else {
            return;
        };
        match result {
            Ok(how) => self.log(format!(
                "drag out {how}; {} ms; frames drawn during it: {}; ticks that arrived during it: \
                 {}; frame_now asked and not honoured: {}",
                run.started.elapsed().as_millis(),
                d.frames,
                d.ticks,
                d.wanted,
            )),
            Err(e) => self.log(format!("drag out failed: {e}")),
        }
        self.source.finished();
        self.pressed = None;
        cx.request_redraw_all();
    }
}

impl App for Spike {
    type Message = Msg;

    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        let proxy = cx.proxy();
        std::thread::spawn({
            let proxy = proxy.clone();
            move || {
                for n in 1.. {
                    std::thread::sleep(Duration::from_millis(100));
                    if !proxy.send(Msg::Tick(n)) {
                        break;
                    }
                }
            }
        });

        // The OLE callbacks reach the application only by message (they run inside OLE calls,
        // where the host has the application borrowed) and by the shared view.
        let (on_changed, on_dropped) = (proxy.clone(), proxy);
        let hooks = Rc::new(Hooks {
            changed: Box::new(move |d| {
                on_changed.send(Msg::Dirty(d));
            }),
            dropped: Box::new(move |paths, d| {
                on_dropped.send(Msg::Dropped(paths, d));
            }),
            frame_now: cx.frame_now_handle(),
        });
        self.hooks = Some(hooks.clone());
        self.view.borrow_mut().scale = f64::from(cx.scale());
        self.sync_list(cx);

        self.hwnd = proposed::hwnd(cx);
        match self.hwnd {
            // No key held: copy. (mdfile will say move on the same volume.)
            Some(h) => {
                match ole::register(h, self.view.clone(), hooks, effect::COPY) {
                    Ok(r) => {
                        self.reg = Some(r);
                        self.log("OLE initialised, our drop target registered".into());
                    }
                    Err(e) => self.log(format!("NO DROP TARGET: {e}")),
                }
                self.sub = defer::install(h);
                if self.sub.is_none() {
                    self.log("could not subclass the window: Mode::Deferred will not run".into());
                }
            }
            None => self.log("no HWND from the window".into()),
        }
        self.log(format!("drag out mode: {:?}", self.mode));
        if let Some(s) = self.seconds {
            cx.timer_at("close", cx.now() + Duration::from_secs(s));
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
                        Target::Caption(WinButton::Close) => cx.exit(),
                        Target::Caption(WinButton::Max) => cx.toggle_maximize(),
                        Target::Caption(WinButton::Min) => cx.minimize(),
                        Target::Row(_) | Target::Title => {}
                    }
                }
            }
            Event::PressLost {
                button: Button::Left,
            } => {
                self.source.finished();
                let t = self.pressed.take();
                self.redraw(cx, t);
            }
            Event::Focus(_) => cx.request_redraw_all(),
            Event::CloseRequested => cx.exit(),
            _ => {}
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        match message {
            Msg::Tick(n) => {
                self.ticks = n;
                self.live.ticks.set(n);
                cx.request_redraw(self.status_rect());
                frame_please(cx);
            }
            Msg::DragEnded(result, during) => {
                self.drag_ended(cx, result, during);
                frame_please(cx);
            }
            Msg::Dirty(d) => {
                let (list, lit) = {
                    let v = self.view.borrow();
                    (v.list, v.drop.lit())
                };
                for r in d.rows() {
                    cx.request_redraw(rect(list.rect(r)));
                }
                // The log below changes too, and drawing is clipped to the damage.
                let log_rect = self.log_rect(cx.size().0);
                cx.request_redraw(log_rect);
                match lit {
                    Some(l) => self.log(format!("over row {}: {}", l.row, effect::label(l.effect))),
                    None => self.log("no row lit".into()),
                }
                frame_please(cx);
            }
            Msg::Dropped(paths, d) => {
                let names: Vec<&str> = paths.iter().map(|p| file_name(p)).collect();
                let on = d.row.map_or("the list".to_string(), |r| format!("row {r}"));
                self.log(format!(
                    "DROP of {} on {on}: {}: {}",
                    paths.len(),
                    effect::label(d.effect),
                    names.join(", ")
                ));
                cx.request_redraw_all();
                frame_please(cx);
            }
        }
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name == "close" {
            cx.exit();
        }
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, damage: Rect) {
        self.frames += 1;
        self.live.frames.set(self.frames);
        self.view.borrow_mut().scale = f64::from(cx.scale());
        self.sync_list(cx);
        let pal = self.pal;
        let (w, _) = cx.size();
        p.fill(damage, pal.page);

        let title = Rect::new(0.0, 0.0, w, chrome::TITLE_H);
        p.fill(title, pal.title);
        let ink = if cx.focused() { pal.text } else { pal.muted };
        p.text(Face::Semibold, 13.0, 16.0, title.cy(), cx.title(), ink, 400.0);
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
            "Drag a row out (it takes the next row with it), or drop files from Explorer on a row.",
            pal.muted,
            w - 2.0 * LIST_X,
        );

        let (list, lit) = {
            let v = self.view.borrow();
            (v.list, v.drop.lit())
        };
        for (i, path) in self.files.iter().enumerate() {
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
            p.text(Face::Ui, 13.0, r.x + 10.0, r.cy(), file_name(path), pal.text, r.w - 120.0);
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
        let status = format!(
            "ticks {}   frames {}   frame_now asked, not honoured: {}",
            self.ticks,
            self.frames,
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

/// The rows' files: small real files in `%TEMP%\s3-ole`, made now.
fn make_files() -> std::io::Result<Vec<String>> {
    let dir: PathBuf = std::env::temp_dir().join("s3-ole");
    std::fs::create_dir_all(&dir)?;
    FILES
        .iter()
        .map(|name| {
            let path = dir.join(name);
            std::fs::write(&path, format!("spike S3 test file {name}\n"))?;
            Ok(path.to_string_lossy().into_owned())
        })
        .collect()
}

pub fn main() {
    let mut args = std::env::args().skip(1);
    let mut seconds = None;
    let mut mode = Mode::Deferred;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--seconds" => seconds = args.next().and_then(|s| s.parse().ok()),
            "--inline" => mode = Mode::Inline,
            other => eprintln!("s3-ole: ignoring `{other}` (options: --inline, --seconds N)"),
        }
    }
    let files = match make_files() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("s3-ole: cannot make the test files: {e}");
            std::process::exit(1);
        }
    };
    let dark = mdshared_ui::platform::system_is_dark();
    let view = Rc::new(RefCell::new(View {
        drop: DropState::default(),
        list: RowList {
            x: LIST_X,
            top: LIST_TOP,
            w: 400.0,
            row_h: ROW_H,
            count: files.len(),
        },
        scale: 1.0,
    }));
    let app = Spike {
        pal: if dark { DARK } else { LIGHT },
        view,
        hooks: None,
        reg: None,
        sub: None,
        hwnd: None,
        mode,
        run: None,
        files,
        source: Source::default(),
        hover: None,
        pressed: None,
        selected: None,
        ticks: 0,
        frames: 0,
        live: Rc::default(),
        log: Vec::new(),
        t0: Instant::now(),
        seconds,
    };
    let config = Config::new("S3: OLE drag and drop")
        .size(720.0, 470.0)
        .min_size(420.0, 400.0)
        .app_id("mdfile-spike-s3")
        .dark(dark)
        .background_from_env();
    if let Err(e) = host::run(config, app) {
        eprintln!("s3-ole: {e}");
        std::process::exit(1);
    }
}
