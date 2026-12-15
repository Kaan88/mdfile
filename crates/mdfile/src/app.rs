//! Main window application (`host::App`), starting from `app_skeleton`.
//!
//! M1 tasks 1 and 8 show the family title row, command bar and address field, reading every size
//! and radius from [`Skin`], recording a [`StartupTrace`], and keeping process-owned and
//! window-owned state separated via [`AppState`] and [`WindowKey`].

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use mdfile_core::completion::Destination;
use mdfile_core::listing::{
    PanePhase,
    real::{RealPaneListing, real_pane_listing},
};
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

use crate::pathbar::{Action, AddressBar};
use crate::skin::Skin;

/// Messages sent from worker threads to the window loop.
pub enum Msg {
    /// The system's light or dark setting may have changed (Linux's settings portal).
    Theme,
    Address,
    Listing,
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
    address: AddressBar,
    pane: Option<RealPaneListing>,
    select_name: Option<String>,
    selected_row: Option<usize>,
    toast: Option<String>,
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
            address: AddressBar::new(skin, state.process.caches.net.clone()),
            pane: None,
            select_name: None,
            selected_row: None,
            toast: None,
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
        let proxy = cx.proxy();
        self.address.start(move || {
            proxy.send(Msg::Address);
        });
        let proxy = cx.proxy();
        self.pane = Some(real_pane_listing(
            &self.state.process.caches.net,
            move || {
                proxy.send(Msg::Listing);
            },
        ));
    }

    // Task 7: route all sources through this one active-pane transition for history.
    fn navigate(&mut self, cx: &mut Cx<'_, Msg>, dest: Destination) {
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        self.address.show(dest.folder);
        self.select_name = dest.select;
        self.selected_row = None;
        if !pane.filter().is_empty() {
            pane.set_filter("", cx.now());
        }
        pane.navigate(self.address.base().clone(), cx.now());
        self.schedule_listing(cx);
    }

    fn schedule_listing(&self, cx: &mut Cx<'_, Msg>) {
        if let Some(at) = self.pane.as_ref().and_then(RealPaneListing::next_deadline) {
            cx.timer_at("listing", at);
        } else {
            cx.cancel_timer("listing");
        }
    }

    fn address_action(&mut self, cx: &mut Cx<'_, Msg>, action: Action) {
        match action {
            Action::Navigate(dest) => self.navigate(cx, dest),
            Action::Explorer => {
                self.toast = Some("Opened in Explorer".into());
                cx.timer_at("toast", cx.now() + Duration::from_secs(3));
            }
            Action::Search(text) => {
                // M1 fallback for the explicit search row until the search pane lands.
                if let Some(pane) = self.pane.as_mut() {
                    if pane.target_location().is_none() {
                        pane.navigate(self.address.base().clone(), cx.now());
                    }
                    self.select_name = None;
                    self.selected_row = None;
                    pane.set_filter(&text, cx.now());
                    self.schedule_listing(cx);
                }
            }
        }
        cx.request_redraw_all();
    }

    // Resolve against committed rows only: provisional row numbers change on the final sort.
    fn resolve_selection(&mut self) {
        self.selected_row = None;
        let Some(name) = &self.select_name else {
            return;
        };
        let Some(pane) = &self.pane else { return };
        let PanePhase::Ready { location } = pane.phase() else {
            return;
        };
        let Some(listing) = pane.listing() else {
            return;
        };
        let Some(folder) = location.as_folder() else {
            return;
        };
        let path = folder.to_path_buf().join(name);
        self.selected_row = listing.row_of(&path).or_else(|| {
            if !cfg!(windows) {
                return None;
            }
            listing
                .visible()
                .position(|entry| entry.name.eq_ignore_ascii_case(name))
        });
        if let Some(entry) = self.selected_row.and_then(|row| pane.row(row)) {
            self.select_name = Some(entry.name.clone());
        } else {
            self.select_name = None;
        }
    }

    // Task 6 replaces this compact feedback with Details.
    fn draw_destination(&self, p: &mut Painter, w: f32) {
        let Some(pane) = &self.pane else { return };
        let label = if let Some(toast) = &self.toast {
            toast.clone()
        } else {
            match pane.phase() {
                PanePhase::Idle => return,
                PanePhase::Failed(err) => err.summary.clone(),
                PanePhase::Disconnected { .. } => "Connection lost".into(),
                PanePhase::Loading { .. } => pane
                    .phase()
                    .connecting_label()
                    .unwrap_or_else(|| "Loading…".into()),
                _ if !pane.filter().is_empty() => format!(
                    "Search for ‘{}’ · {} matches",
                    pane.filter(),
                    pane.row_count()
                ),
                _ if let Some(entry) = self.selected_row.and_then(|row| pane.row(row)) => {
                    format!("Selected: {}", entry.name)
                }
                _ => format!("{} items", pane.row_count()),
            }
        };
        let x = self.skin.address_x;
        p.text(
            Face::Ui,
            self.skin.font_size,
            x,
            self.skin.bar_rect(w).bottom() + self.skin.row_h,
            &label,
            self.pal.muted,
            (w - x).max(0.0),
        );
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
        if self.post_first_frame_started {
            let (taken, action) = self.address.input(cx, &event);
            if let Some(action) = action {
                self.address_action(cx, action);
            }
            if taken
                && !matches!(
                    event,
                    Event::PointerMove { .. } | Event::PointerLeave | Event::Release { .. }
                )
            {
                return;
            }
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
            Msg::Address => {
                if let Some(action) = self.address.poll(cx.now()) {
                    self.address_action(cx, action);
                }
                self.address.schedule(cx);
                cx.request_redraw_all();
            }
            Msg::Listing => {
                if let Some(pane) = self.pane.as_mut()
                    && pane.poll(cx.now()).changed
                {
                    self.resolve_selection();
                    cx.request_redraw_all();
                }
                self.schedule_listing(cx);
            }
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
        match name {
            "address" => {
                self.address.tick(cx);
                self.message(cx, Msg::Address);
            }
            "listing" => self.message(cx, Msg::Listing),
            "toast" => {
                self.toast = None;
                cx.request_redraw_all();
            }
            _ => {}
        }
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
        self.draw_destination(p, w);
        let ime = self.address.draw(
            p,
            &pal,
            skin,
            Rect::new(0.0, 0.0, w, cx.size().1),
            cx.focused(),
        );
        cx.set_ime_focus(ime);
    }

    fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
        if report.ok && report.on_screen {
            self.on_first_frame(cx, report.at);
        }
    }

    #[cfg(feature = "a11y")]
    fn accessibility(&mut self, cx: &mut Cx<'_, Msg>, tree: &mut a11y::Tree) -> accesskit::NodeId {
        let root = tree.root();
        let nodes = self.address.nodes(tree);
        tree.add(root, a11y::window(cx.title(), cx.scale(), vec![nodes.bar]));
        if nodes.focus == nodes.bar {
            root
        } else {
            nodes.focus
        }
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
