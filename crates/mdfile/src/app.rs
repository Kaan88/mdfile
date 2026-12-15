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
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::press::{self, Armed};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

use crate::pathbar::{Action, AddressBar};
use crate::sidebar::{self, Places, Sidebar};
use crate::skin::Skin;

/// Messages sent from worker threads to the window loop.
pub enum Msg {
    /// The system's light or dark setting may have changed (Linux's settings portal).
    Theme,
    Address,
    Listing,
    Places,
}

// Only reached after the address bar has had first refusal.
fn listing_refresh_key(event: &Event) -> bool {
    matches!(event, Event::Key(k) if k.name == Some(KeyName::F(5))
        && !k.repeat && k.mods == Mods::default())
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
    places: Places,
    sidebar: Sidebar,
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
        let places = Places::default();
        let net = NetServices::new(
            Default::default(),
            places.classifier.clone(),
            Arc::new(mdfile_win::WinSyncIoCanceller),
        );
        let mut state = AppState::with_net(net);
        let window_key = state.open_window();
        Self {
            places,
            sidebar: Sidebar::new(skin, Default::default(), &[]),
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

    pub fn load_sidebar(&mut self, store: mdfile_core::sidebar::SidebarStore) {
        self.sidebar = self.places.load(self.skin, store);
    }

    fn sidebar_action(&mut self, cx: &mut Cx<'_, Msg>, action: sidebar::Action) {
        match action {
            sidebar::Action::Changed(prefs) => self.places.store.save(prefs),
            sidebar::Action::Open(target) => {
                if let Some(dest) = self.places.destination(target) {
                    self.navigate(cx, dest);
                } else if let sidebar::Target::Known(alias) = target {
                    self.address.open_pin(alias, cx.now());
                    self.sidebar.blur();
                }
                self.address.schedule(cx);
            }
        }
        cx.request_redraw_all();
    }

    fn route_sidebar(&mut self, event: &Event) -> (bool, Option<sidebar::Action>, bool) {
        let (handled, action) = self.sidebar.input(event);
        let transfer = handled
            && self.sidebar.has_focus()
            && match event {
                Event::Key(k) => matches!(k.name, Some(KeyName::F(6) | KeyName::Tab)) && !k.repeat,
                #[cfg(feature = "a11y")]
                Event::Action(req) => req.action != accesskit::Action::ScrollIntoView,
                _ => false,
            };
        if transfer {
            self.address.blur()
        }
        (handled, action, transfer)
    }

    fn dispatch_sidebar(&mut self, cx: &mut Cx<'_, Msg>, event: &Event, area: Rect) -> bool {
        let (handled, action, transfer) = self.route_sidebar(event);
        if transfer {
            cx.cancel_ime_composition();
            cx.set_ime_focus(None);
            self.address.schedule(cx);
            cx.request_redraw_all();
        }
        if let Some(action) = action {
            self.sidebar_action(cx, action);
        } else if handled {
            cx.request_redraw(area);
        }
        handled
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
        let proxy = cx.proxy();
        self.places.start(move || {
            proxy.send(Msg::Places);
        });
    }

    // Task 7: route all sources through this one active-pane transition for history.
    fn navigate(&mut self, cx: &mut Cx<'_, Msg>, dest: Destination) {
        self.begin_navigation(dest, cx.now());
        self.schedule_listing(cx);
    }

    fn begin_navigation(&mut self, dest: Destination, now: Instant) {
        let reveal = dest.select.as_ref().is_some_and(|f| f.hidden);
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        self.address.show(dest.folder);
        self.select_name = dest.select.map(|f| f.name);
        self.selected_row = None;
        pane.navigate_with_hidden(self.address.base().clone(), reveal, now);
    }

    fn schedule_listing(&self, cx: &mut Cx<'_, Msg>) {
        if let Some(at) = self.pane.as_ref().and_then(RealPaneListing::next_deadline) {
            cx.timer_at("listing", at);
        } else {
            cx.cancel_timer("listing");
        }
    }

    // The coalesced feed is authoritative, not the ordering of independent host wakes.
    fn drain_drives(&mut self, cx: &mut Cx<'_, Msg>) -> Option<mdfile_core::sidebar::DriveUpdate> {
        let update = self.places.poll_drives(&mut self.sidebar)?;
        if update.topology_changed() {
            self.address.drives_changed(|c| update.changed(c));
            self.address.schedule(cx);
            if let Some(pane) = &mut self.pane
                && pane.drives_changed(&update, cx.now())
            {
                self.select_name = None;
                self.selected_row = None;
                self.schedule_listing(cx);
            }
        }
        cx.request_redraw_all();
        Some(update)
    }

    fn address_action(&mut self, cx: &mut Cx<'_, Msg>, action: Action) {
        if let Some(update) = self.drain_drives(cx)
            && let Action::Navigate(dest) = &action
            && let mdfile_core::location::PathRoot::Drive(c) = dest.folder.root()
            && update.changed(*c)
        {
            return;
        }
        match action {
            Action::Navigate(dest) => self.navigate(cx, dest),
            Action::Explorer => {
                self.toast = Some("Opened in Explorer".into());
                cx.timer_at("toast", cx.now() + Duration::from_secs(3));
            }
            Action::Search(_text) => {
                // Keep the query editable until the search worker can take this intent.
                self.address.search_unavailable();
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
        self.selected_row = listing.row_of(&path);
    }

    fn destination_label(&self, phase: &PanePhase) -> String {
        let Some(pane) = &self.pane else {
            return String::new();
        };
        if let Some(toast) = &self.toast {
            toast.clone()
        } else {
            match phase {
                PanePhase::Idle => String::new(),
                PanePhase::Failed(err) => err.summary.clone(),
                PanePhase::Disconnected { .. } => "Connection lost · F5 to retry".into(),
                PanePhase::Ready { .. } if let Some(error) = pane.refresh_error() => {
                    format!("{} · Showing previous items · F5 to retry", error.summary)
                }
                PanePhase::Loading { .. } if pane.is_showing_previous() => {
                    format!("{} items", pane.row_count())
                }
                PanePhase::Loading { .. } => pane
                    .phase()
                    .connecting_label()
                    .unwrap_or_else(|| "Loading…".into()),
                PanePhase::Ready { .. }
                    if let Some(entry) = self.selected_row.and_then(|row| pane.row(row)) =>
                {
                    if entry.attributes.hidden {
                        format!("Selected hidden file: {}", entry.name.to_string_lossy())
                    } else {
                        format!("Selected: {}", entry.name.to_string_lossy())
                    }
                }
                PanePhase::Ready { .. } if let Some(name) = &self.select_name => {
                    format!("File no longer visible: {name}")
                }
                _ => format!("{} items", pane.row_count()),
            }
        }
    }

    // Task 6 replaces this compact feedback with Details.
    fn draw_destination(&self, p: &mut Painter, w: f32, sidebar_w: f32) {
        let Some(pane) = &self.pane else { return };
        let label = self.destination_label(pane.phase());
        if label.is_empty() {
            return;
        }
        let x = sidebar_w + self.skin.radius * 2.;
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
            self.drain_drives(cx);
            let (width, height) = cx.size();
            let area = self.sidebar.layout(Rect::new(0., 0., width, height));
            if let Event::Key(key) = &event
                && let Some(action) = self.sidebar.shortcut(key)
            {
                self.sidebar_action(cx, action);
                return;
            }
            if matches!(event, Event::Press { .. }) && self.sidebar.has_focus() {
                self.sidebar.blur();
                cx.request_redraw(area);
            }
            let first = self.sidebar.owns_event(&event);
            if first && self.dispatch_sidebar(cx, &event, area) {
                return;
            }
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
                if self.sidebar.has_focus() || self.sidebar.captures_pointer() {
                    self.sidebar.blur();
                    cx.request_redraw(area);
                }
                return;
            }
            if !first
                && self.dispatch_sidebar(cx, &event, area)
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
            _ if matches!(event, Event::Focus(true)) || listing_refresh_key(&event) => {
                if let Some(pane) = &mut self.pane {
                    if matches!(event, Event::Focus(true)) {
                        pane.recover_remote(cx.now());
                    } else {
                        pane.refresh_visible(cx.now());
                    }
                }
                self.schedule_listing(cx);
                self.resolve_selection();
                cx.request_redraw_all();
            }
            Event::Focus(false) => cx.request_redraw_all(),
            Event::CloseRequested => {
                self.state.close_window(self.window_key);
                cx.exit();
            }
            _ => {}
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        self.drain_drives(cx);
        match message {
            Msg::Places => {
                self.places.poll(&mut self.sidebar);
                cx.request_redraw_all();
            }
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
                self.drain_drives(cx);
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
        let area = self.sidebar.layout(Rect::new(0., 0., w, cx.size().1));
        self.sidebar.draw(
            p,
            &pal,
            self.sidebar.pointer(),
            self.places.selected(self.address.base()),
        );
        self.draw_destination(p, w, area.w);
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
        self.build_tree(tree, cx.title(), cx.scale())
    }
}

#[cfg(feature = "a11y")]
impl MdfileApp {
    fn build_tree(&self, tree: &mut a11y::Tree, title: &str, scale: f32) -> accesskit::NodeId {
        let root = tree.root();
        let nodes = self.address.nodes(tree);
        let mut children = vec![nodes.bar];
        let focus = self.sidebar.nodes(
            tree,
            &mut children,
            self.places.selected(self.address.base()),
        );
        tree.add(root, a11y::window(title, scale, children));
        if self.sidebar.has_focus() {
            focus.unwrap_or(root)
        } else if nodes.focus == nodes.bar {
            root
        } else {
            nodes.focus
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "a11y")]
    #[test]
    fn review_application_focus_with_populated_breadcrumb() {
        use accesskit::{Action, ActionRequest, TreeId};
        use mdfile_core::location::{FolderPath, PathRoot};
        use mdshared_ui::host::KeyPress;
        let mut app = MdfileApp::new(
            Skin::look_a(),
            false,
            StartupTrace::new(Instant::now(), false),
            RunOptions::default(),
            Arc::new(AtomicI32::new(0)),
        );
        app.address.show(FolderPath::new(
            PathRoot::Drive('C'),
            vec!["example".into()],
        ));
        app.sidebar.layout(Rect::new(0., 0., 1280., 800.));
        let mut image = mdshared_text::Bitmap::new(1280, 800);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut image, &mut gfx, 1.);
        app.address
            .draw(&mut p, &app.pal, app.skin, app.skin.bar_rect(1280.), true);
        let mut tree = a11y::Tree::new(a11y::id("root"));
        let mut focus = |app: &MdfileApp| {
            tree.begin();
            app.build_tree(&mut tree, "test", 1.)
        };
        let key = |name, shift| {
            Event::Key(KeyPress {
                name: Some(name),
                mods: Mods {
                    shift,
                    ..Default::default()
                },
                repeat: false,
                text: None,
            })
        };
        let address = focus(&app);
        for name in [KeyName::Tab, KeyName::F(6)] {
            let enter = key(name.clone(), false);
            assert_eq!(app.sidebar.owns_event(&enter), name == KeyName::F(6));
            assert!(app.route_sidebar(&enter).2);
            assert_eq!(focus(&app), a11y::id("Sidebar.Section.0"));
            app.route_sidebar(&key(KeyName::Down, false));
            assert_eq!(focus(&app), a11y::id("Sidebar.Pin.Home"));
            app.route_sidebar(&Event::Scale(1.5));
            assert_eq!(focus(&app), a11y::id("Sidebar.Pin.Home"));
            app.route_sidebar(&key(name.clone(), false));
            assert_eq!(focus(&app), address);
            app.route_sidebar(&key(name.clone(), true));
            assert_eq!(focus(&app), a11y::id("Sidebar.Section.1"));
            app.route_sidebar(&key(name, true));
        }
        let id = a11y::id("Sidebar.Pin.Downloads");
        for action in [Action::Focus, Action::Click] {
            let event = Event::Action(ActionRequest {
                target_node: id,
                target_tree: TreeId::ROOT,
                action,
                data: None,
            });
            assert!(app.sidebar.owns_event(&event));
            let (handled, open, transfer) = app.route_sidebar(&event);
            assert!(handled && transfer);
            assert_eq!(open.is_some(), action == Action::Click);
            assert_eq!(focus(&app), id);
        }
    }

    #[test]
    fn only_plain_nonrepeating_f5_refreshes_the_listing() {
        let key = |mods, repeat| {
            Event::Key(mdshared_ui::host::KeyPress {
                name: Some(KeyName::F(5)),
                mods,
                repeat,
                text: None,
            })
        };
        assert!(listing_refresh_key(&key(Mods::default(), false)));
        assert!(!listing_refresh_key(&key(Mods::default(), true)));
        assert!(!listing_refresh_key(&key(
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            false
        )));
    }

    #[test]
    fn prepared_views_remap_ranges_and_anchors_and_ignore_superseded_results() {
        use mdfile_core::address::{NoEnv, parse_address};
        use mdfile_core::listing::{Column, ListingUpdate};
        use mdshared_ui::{keys::Mods, select::Selection};
        use std::sync::mpsc;

        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!("mdfile-views-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let fixture = Fixture(root);
        for (name, bytes) in [("a.txt", 3), ("b.bin", 1), ("c.txt", 4), ("d.bin", 2)] {
            std::fs::write(fixture.0.join(name), vec![0; bytes]).unwrap();
        }
        let location = parse_address(fixture.0.to_str().unwrap(), None, &NoEnv).unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let mut pane = real_pane_listing(&NetServices::default(), move || {
            let _ = tx.try_send(());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let finish = |pane: &mut RealPaneListing| -> ListingUpdate {
            loop {
                let update = pane.poll(Instant::now());
                if !pane.phase().is_loading() && !pane.view_pending() && pane.is_watching() {
                    assert!(pane.view_error().is_none());
                    return update;
                }
                let now = Instant::now();
                assert!(now < deadline, "stalled: {:?}", pane.phase());
                let at = update.next_deadline.unwrap_or(deadline).min(deadline);
                let _ = rx.recv_timeout(at.saturating_duration_since(now));
            }
        };
        pane.navigate(location.clone(), Instant::now());
        finish(&mut pane);
        let mut selection = Selection::new();
        selection.click(0, Mods::default());
        selection.click(
            1,
            Mods {
                shift: true,
                ..Default::default()
            },
        );
        pane.toggle_sort(Column::Size, Instant::now());
        assert_eq!(pane.displayed_view().unwrap().sort.column, Column::Name);
        let remap = finish(&mut pane).remaps.pop().unwrap();
        assert_eq!(remap.get(3), Some(1), "scroll anchor follows d.bin");
        let selection = std::thread::spawn(move || {
            selection.remap(remap.mapping());
            selection
        })
        .join()
        .unwrap();
        assert_eq!(selection.ranges(), &[0..1, 2..3]);
        assert_eq!(selection.cursor(), Some(0));
        assert_eq!(selection.anchor(), Some(2));

        pane.set_filter("bin", Instant::now());
        pane.set_filter("TXT", Instant::now());
        let filtered = finish(&mut pane).remaps.pop().unwrap();
        assert_eq!(filtered.get(0), None);
        assert_eq!(filtered.get(2), Some(0));
        assert_eq!(pane.row_count(), 2);
        assert_eq!(pane.total_entries(), 4);
        assert_eq!(pane.path_at(1), Some(fixture.0.join("c.txt")));
        pane.set_filter("", Instant::now());
        pane.navigate(location, Instant::now());
        assert_eq!(pane.row_count(), 2, "quiet view retains the old filter");
        pane.cancel(Instant::now());
        finish(&mut pane);
        assert_eq!(pane.filter(), "TXT");
        assert_eq!(pane.row_count(), 2);
    }

    #[test]
    fn pending_selection_is_not_missing_while_streaming() {
        let mut app = MdfileApp::new(
            Skin::look_a(),
            false,
            StartupTrace::new(Instant::now(), false),
            RunOptions::default(),
            Arc::new(AtomicI32::new(0)),
        );
        app.pane = Some(real_pane_listing(&app.state.process.caches.net, || {}));
        app.select_name = Some("late.txt".into());
        let location = app.address.base().clone();
        let streaming = PanePhase::Streaming {
            target: location.clone(),
            started_at: Instant::now(),
            batches_received: 1,
            entries_streamed: 2,
        };
        assert!(
            !app.destination_label(&streaming)
                .contains("no longer visible")
        );
        assert!(
            app.destination_label(&PanePhase::Ready { location })
                .contains("no longer visible")
        );
    }

    #[cfg(windows)]
    #[test]
    fn unicode_hidden_target_uses_on_disk_name_and_only_reveals_for_this_navigation() {
        use mdfile_core::address::{NoEnv, parse_address};
        use mdfile_core::completion::{Lookup, Query, Reply};
        use mdfile_win::shell_address::resolve_file;
        use std::os::windows::fs::OpenOptionsExt;
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(self.0.join("École.txt"));
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("address-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let fixture = Fixture(root);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .attributes(2)
            .open(fixture.0.join("École.txt"))
            .unwrap();
        let folder = parse_address(fixture.0.to_str().unwrap(), None, &NoEnv)
            .unwrap()
            .as_folder()
            .unwrap()
            .clone();
        let mut app = MdfileApp::new(
            Skin::look_a(),
            false,
            StartupTrace::new(Instant::now(), false),
            RunOptions::default(),
            Arc::new(AtomicI32::new(0)),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let ready = tx.clone();
        let mut lookup = Lookup::default();
        lookup
            .start(
                &app.state.process.caches.net,
                Query::Submit(folder.join_segment("école.TXT")),
                Instant::now(),
                resolve_file,
                move || {
                    let _ = ready.send(());
                },
            )
            .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        rx.recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap();
        let Reply::Navigate(dest) = lookup.poll(Instant::now()).unwrap().unwrap() else {
            panic!()
        };
        assert_eq!(dest.select.as_ref().unwrap().name, "École.txt");
        assert!(dest.select.as_ref().unwrap().hidden);
        app.pane = Some(real_pane_listing(
            &app.state.process.caches.net,
            move || {
                let _ = tx.send(());
            },
        ));
        app.begin_navigation(dest, Instant::now());
        loop {
            let pane = app.pane.as_mut().unwrap();
            pane.poll(Instant::now());
            if matches!(pane.phase(), PanePhase::Ready { .. }) {
                break;
            }
            rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                .unwrap();
        }
        app.resolve_selection();
        assert_eq!(app.selected_row, Some(0));
        let generation = app.pane.as_ref().unwrap().generation();
        app.begin_navigation(
            Destination {
                folder,
                select: None,
            },
            Instant::now(),
        );
        let pane = app.pane.as_ref().unwrap();
        assert_eq!(
            pane.row(0).and_then(|e| e.name.to_str()),
            Some("École.txt"),
            "retain previous rows during the quiet interval"
        );
        assert_ne!(pane.generation(), generation);
        assert!(!pane.show_hidden());
        assert!(app.selected_row.is_none());
    }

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
