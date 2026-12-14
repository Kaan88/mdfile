//! Main window application (`host::App`), starting from `app_skeleton`.
//!
//! M1 task 1 shows an empty window with the family title row and command bar, reading every size
//! and radius from [`Skin`], recording a [`StartupTrace`], and keeping process-owned and
//! window-owned state separated via [`AppState`] and [`WindowKey`].

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use mdfile_core::net::NetServices;
use mdfile_core::state::{AppState, WindowKey};
use mdfile_core::trace::{FIRST_FRAME, StartupTrace};
#[cfg(feature = "a11y")]
use mdshared_ui::a11y::{self, accesskit};
use mdshared_ui::chrome::{self, WinButton};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::host::{App, Button, Cx, Event, Presented};
use mdshared_ui::press::{self, Armed};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

use crate::skin::Skin;

/// Messages sent from worker threads to the window loop.
pub enum Msg {
    /// The system's light or dark setting may have changed (Linux's settings portal).
    Theme,
}

/// Interactive targets in the empty M1 task 1 window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Title,
    Caption(WinButton),
}

/// Where to emit the startup trace JSON once the first visible frame is presented.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TraceOutput {
    #[default]
    None,
    Stdout,
    File(PathBuf),
}

/// Launch options that affect the window lifecycle or tracing.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// Emit the startup trace JSON line once the first frame is presented.
    pub trace_output: TraceOutput,
    /// Exit immediately after the first visible frame is presented (for smoke/measurement runs).
    pub exit_after_first_frame: bool,
    /// Optional auto-close timer in seconds.
    pub seconds: Option<u64>,
}

pub struct MdfileApp {
    state: AppState,
    window_key: WindowKey,
    skin: Skin,
    pal: Palette,
    // TODO(W1b): move hover and armed-button state into window-local state keyed by WindowKey.
    hover: Option<Target>,
    pressed: Armed<Target>,
    trace: StartupTrace,
    post_first_frame_started: bool,
    opts: RunOptions,
    exit_code: Arc<AtomicI32>,
}

impl MdfileApp {
    pub fn new(
        skin: Skin,
        dark: bool,
        trace: StartupTrace,
        opts: RunOptions,
        exit_code: Arc<AtomicI32>,
    ) -> Self {
        let net = NetServices::with_canceller(Arc::new(mdfile_win::WinSyncIoCanceller));
        let mut state = AppState::with_net(net);
        let window_key = state.open_window();
        Self {
            state,
            window_key,
            skin,
            pal: if dark { DARK } else { LIGHT },
            hover: None,
            pressed: Armed::new(),
            trace,
            post_first_frame_started: false,
            opts,
            exit_code,
        }
    }

    fn caption_rect(&self, w: f32, b: WinButton) -> Rect {
        let n = match b {
            WinButton::Close => 0,
            WinButton::Max => 1,
            WinButton::Min => 2,
        };
        self.skin.caption_rect(w, n)
    }

    fn target(&self, w: f32, x: f32, y: f32) -> Option<Target> {
        if !chrome::NATIVE_FRAME {
            for b in [WinButton::Close, WinButton::Max, WinButton::Min] {
                if self.caption_rect(w, b).contains(x, y) {
                    return Some(Target::Caption(b));
                }
            }
        }
        if self.skin.title_rect(w).contains(x, y) {
            Some(Target::Title)
        } else {
            None
        }
    }

    fn redraw_target(&self, cx: &mut Cx<'_, Msg>, t: Option<Target>) {
        let w = cx.size().0;
        if let Some(Target::Caption(b)) = t {
            cx.request_redraw(self.caption_rect(w, b));
        }
    }

    fn let_go(&mut self, cx: &mut Cx<'_, Msg>) {
        let held = self.pressed.held().copied();
        if press::let_go_all(&mut [&mut self.pressed]) {
            self.redraw_target(cx, held);
        }
    }

    fn emit_trace(&self) -> Result<(), String> {
        match &self.opts.trace_output {
            TraceOutput::None => Ok(()),
            TraceOutput::Stdout => {
                let mut out = std::io::stdout().lock();
                writeln!(out, "{}", self.trace.format_json())
                    .and_then(|()| out.flush())
                    .map_err(|e| format!("failed to write startup trace to stdout: {e}"))
            }
            TraceOutput::File(path) => {
                let mut line = self.trace.format_json();
                line.push('\n');
                std::fs::write(path, line).map_err(|e| {
                    format!("failed to write startup trace to {}: {e}", path.display())
                })
            }
        }
    }

    /// Runs deferred setup that PLAN §1 keeps strictly after the first visible frame.
    fn on_first_frame(&mut self, cx: &mut Cx<'_, Msg>, at: Instant) {
        if self.post_first_frame_started {
            return;
        }
        self.post_first_frame_started = true;
        self.trace.mark(FIRST_FRAME, at);
        if let Err(e) = self.emit_trace() {
            eprintln!("mdfile: {e}");
            self.exit_code.store(1, Ordering::SeqCst);
            cx.exit();
            return;
        }
        self.exit_code.store(0, Ordering::SeqCst);

        if self.opts.exit_after_first_frame {
            cx.exit();
            return;
        }

        // Watch system theme changes on platforms where winit does not deliver Event::Theme.
        let proxy = cx.proxy();
        mdshared_ui::platform::watch_system_dark(move || {
            proxy.send(Msg::Theme);
        });
    }
}

impl App for MdfileApp {
    type Message = Msg;

    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        self.trace.mark_now("window");
        if let Some(s) = self.opts.seconds
            && let Some(deadline) = cx.now().checked_add(Duration::from_secs(s))
        {
            cx.timer_at("close", deadline);
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let w = cx.size().0;
        if press::is_lost(&event) {
            self.let_go(cx);
        }
        match event {
            Event::PointerMove { x, y } => {
                let t = self.target(w, x, y);
                if t != self.hover {
                    self.redraw_target(cx, self.hover);
                    self.redraw_target(cx, t);
                    self.hover = t;
                }
            }
            Event::PointerLeave => {
                let old = self.hover.take();
                self.redraw_target(cx, old);
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => match self.target(w, x, y) {
                Some(Target::Title) if clicks == 2 => cx.title_double_click(),
                Some(Target::Title) => cx.drag_window(),
                Some(t) => {
                    self.pressed.press(t);
                    self.redraw_target(cx, Some(t));
                }
                None => {}
            },
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                let held = self.pressed.held().copied();
                self.redraw_target(cx, held);
                let Some(t) = self.pressed.release(self.target(w, x, y).as_ref()) else {
                    return;
                };
                match t {
                    Target::Caption(WinButton::Close) => {
                        self.state.close_window(self.window_key);
                        cx.exit();
                    }
                    Target::Caption(WinButton::Max) => cx.toggle_maximize(),
                    Target::Caption(WinButton::Min) => cx.minimize(),
                    Target::Title => {}
                }
            }
            Event::Theme { dark } => {
                self.pal = if dark { DARK } else { LIGHT };
                cx.set_dark(dark);
                cx.request_redraw_all();
            }
            Event::Focus(_) => cx.request_redraw_all(),
            Event::CloseRequested => {
                self.state.close_window(self.window_key);
                cx.exit();
            }
            _ => {}
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        match message {
            Msg::Theme => {
                let dark = mdshared_ui::platform::system_is_dark();
                if dark != self.pal.dark {
                    self.pal = if dark { DARK } else { LIGHT };
                    cx.set_dark(dark);
                    cx.request_redraw_all();
                }
            }
        }
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        if name == "close" {
            self.state.close_window(self.window_key);
            cx.exit();
        }
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, damage: Rect) {
        self.trace.mark_now("first_draw");

        let pal = self.pal;
        let skin = self.skin;
        let (w, _) = cx.size();

        // Empty page surface.
        p.fill(damage, pal.page);

        // Family title row.
        let title = skin.title_rect(w);
        p.fill(title, pal.title);

        if !chrome::NATIVE_FRAME {
            let logo = skin.logo_rect();
            p.rbox(logo, skin.logo_radius, skin.logo_bg);
            p.icon(
                glyph::FOLDER,
                skin.logo_icon_size,
                logo.cx(),
                logo.cy(),
                [255, 255, 255],
            );
        }

        let ink = if cx.focused() { pal.text } else { pal.muted };
        let title_max_w = skin.title_max_w(w, chrome::NATIVE_FRAME);
        p.text(
            Face::Semibold,
            skin.title_font_size,
            skin.tabs_left,
            title.cy(),
            cx.title(),
            ink,
            title_max_w,
        );

        if !chrome::NATIVE_FRAME {
            for b in [WinButton::Min, WinButton::Max, WinButton::Close] {
                let t = Some(Target::Caption(b));
                chrome::draw_win_button(
                    p,
                    &pal,
                    b,
                    self.caption_rect(w, b),
                    cx.maximized(),
                    self.hover == t,
                    self.pressed.is(&Target::Caption(b)),
                );
            }
            cx.set_maximize_button(Some(skin.maximize_snap_rect(w, cx.maximized())));
        }

        // Family command bar below the title row, with a 1-device-pixel bottom hairline.
        let bar = skin.bar_rect(w);
        p.fill(bar, pal.bar);
        let px = p.px();
        p.fill(Rect::new(bar.x, bar.y + bar.h - px, bar.w, px), pal.line);
    }

    fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
        if report.ok && report.on_screen {
            self.on_first_frame(cx, report.at);
        }
    }

    #[cfg(feature = "a11y")]
    fn accessibility(&mut self, cx: &mut Cx<'_, Msg>, tree: &mut a11y::Tree) -> accesskit::NodeId {
        let root = tree.root();
        tree.add(root, a11y::window(cx.title(), cx.scale(), vec![]));
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_testing_uses_skin_geometry() {
        let trace = StartupTrace::new(Instant::now(), false);
        let app = MdfileApp::new(
            Skin::look_a(),
            false,
            trace,
            RunOptions::default(),
            Arc::new(AtomicI32::new(0)),
        );
        let w = 1280.0;

        // Title drag area.
        assert_eq!(app.target(w, 120.0, 20.0), Some(Target::Title));
        // Below title row (in bar or content): no interactive target yet.
        assert_eq!(app.target(w, 120.0, app.skin.title_h + 10.0), None);

        if !chrome::NATIVE_FRAME {
            assert_eq!(
                app.target(w, w - 10.0, 10.0),
                Some(Target::Caption(WinButton::Close))
            );
            assert_eq!(
                app.target(w, w - app.skin.win_btn_w - 10.0, 10.0),
                Some(Target::Caption(WinButton::Max))
            );
            assert_eq!(
                app.target(w, w - 2.0 * app.skin.win_btn_w - 10.0, 10.0),
                Some(Target::Caption(WinButton::Min))
            );
        }
    }
}
