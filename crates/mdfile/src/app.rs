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
    Generation, PanePhase,
    real::{RealPaneListing, real_pane_listing},
};
use mdfile_core::net::NetServices;
use mdfile_core::session::View;
use mdfile_core::state::{AppState, WindowKey};
use mdfile_core::trace::{FIRST_FRAME, StartupTrace};
use mdfile_win::open::OpenController;
#[cfg(feature = "a11y")]
use mdshared_ui::a11y::{self, accesskit};
use mdshared_ui::chrome::{self, WinButton};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::host::{App, Button, Cx, Event, Presented};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::press::{self, Armed};
use mdshared_ui::theme::{DARK, LIGHT, Palette};

use crate::details::Details;
use crate::navigation::{self, CONTROLS, Control, History};
use crate::pathbar::{Action, AddressBar};
use crate::session::Session;
use crate::sidebar::{self, Places, Sidebar};
use crate::skin::Skin;

mod clip;
mod input_host;
mod pages;
mod palette_ui;
mod split;
mod status;
mod tab_ui;
mod tabs;
mod thumbs;
#[allow(dead_code)] // Retry, collapse-all and counters: only tests call them yet.
mod tree;
use input_host::InputHost;

/// Messages sent from worker threads to the window loop.
pub enum Msg {
    /// The system's light or dark setting may have changed (Linux's settings portal).
    Theme,
    Address,
    Listing,
    Resident(mdfile_core::state::ResidencyId),
    Tree(tree::BranchWake),
    FileOpen(String),
    Recovery(Option<mdfile_core::state::ResidencyId>),
    Places,
    Widths,
    Thumbnails,
    Clipboard,
}

// Display only. Preserve the extension for long names; isolate directionality
// and replace embedded controls so a filename can't reorder the error text.
fn open_label(name: &std::ffi::OsStr) -> String {
    let text = name.to_string_lossy();
    let safe = text.chars().map(|c| match c {
        '\u{061c}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => '�',
        _ if c.is_control() => '�',
        _ => c,
    });
    let count = safe.clone().count();
    if count <= 64 {
        safe.collect()
    } else {
        safe.clone()
            .take(47)
            .chain(['…'])
            .chain(safe.skip(count - 16))
            .collect()
    }
}

fn open_error(name: &str, error: std::io::Error) -> std::io::Error {
    std::io::Error::new(
        error.kind(),
        format!("Could not open “\u{2068}{name}\u{2069}”: {error}"),
    )
}

#[derive(Default)]
pub(crate) struct ListingWake {
    // A worker wake is edge-triggered. Keep it due across unrelated timer
    // rescheduling, until the listing actually gets a chance to drain.
    dirty: bool,
}
impl ListingWake {
    pub(crate) fn deadline(
        &self,
        pane: &RealPaneListing,
        blocked: bool,
        now: Instant,
    ) -> Option<Instant> {
        if blocked {
            None
        } else if self.dirty {
            Some(now)
        } else {
            pane.next_deadline()
        }
    }
    pub(crate) fn poll(
        &mut self,
        pane: &mut RealPaneListing,
        blocked: bool,
        now: Instant,
    ) -> Option<mdfile_core::listing::ListingUpdate> {
        self.dirty = blocked;
        if blocked {
            return None;
        }
        Some(pane.poll(now))
    }
}

// Only reached after the address bar has had first refusal.
fn listing_refresh_key(event: &Event) -> bool {
    matches!(event, Event::Key(k) if k.name == Some(KeyName::F(5))
        && !k.repeat && k.mods == Mods::default())
}

/// Interactive targets in the empty M1 task 1 window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Nav(Control),
    View(View),
    Title,
    Caption(WinButton),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Region {
    Address,
    Sidebar,
    Rows,
    Header,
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
    #[cfg(feature = "measure-m1")]
    pub measurement: Option<Box<crate::measure::Session>>,
    pub start_folder: Option<PathBuf>,
    /// Emit the startup trace JSON line once the first frame is presented.
    pub trace_output: TraceOutput,
    /// Exit immediately after the first visible frame is presented (for smoke/measurement runs).
    pub exit_after_first_frame: bool,
    /// Optional auto-close timer in seconds.
    pub seconds: Option<u64>,
}

impl RunOptions {
    pub fn measuring(&self) -> bool {
        #[cfg(feature = "measure-m1")]
        {
            self.measurement.is_some()
        }
        #[cfg(not(feature = "measure-m1"))]
        {
            false
        }
    }
}

pub struct MdfileApp {
    title: tab_ui::Title,
    tabs: tabs::Runtime,
    split: Option<split::Split>,
    parts: split::Parts,
    session: Session,
    history: History,
    queued_visit: Option<(Destination, Option<u64>)>,
    hidden_reveal: Option<(mdfile_core::listing::Generation, u64)>,
    /// The window's own setting. A pane can also show hidden items for one visit, when the
    /// user goes to one.
    show_hidden: bool,
    history_menu: Option<mdshared_ui::menu::Menu<u64>>,
    commands: palette_ui::CommandPalette,
    // Losing an input owner asynchronously is not consent to activate the
    // selection underneath. Only fresh Details intent can rearm it.
    details_disarmed: bool,
    places: Places,
    sidebar: Sidebar,
    address: AddressBar,
    pane: Option<RealPaneListing>,
    listing_wake: ListingWake,
    initial_paint: Option<(Generation, Instant)>,
    files: OpenController,
    clip: clip::Files,
    select_name: Option<String>,
    select_parent_entry: bool,
    details: Details,
    tree: tree::Live,
    folders: tree::Folders,
    thumbs: thumbs::Thumbs,
    pages: pages::Pages,
    toast: Option<String>,
    state: AppState,
    window_key: WindowKey,
    skin: Skin,
    pal: Palette,
    // TODO(W1b): move hover and armed-button state into window-local state keyed by WindowKey.
    hover: Option<Target>,
    pressed: Armed<Target>,
    painted_views: Option<status::PaintedViews>,
    trace: StartupTrace,
    post_first_frame_started: bool,
    opts: RunOptions,
    exit_code: Arc<AtomicI32>,
}

impl MdfileApp {
    fn region(&self) -> Region {
        if self.address.active() {
            Region::Address
        } else if self.sidebar.has_focus() {
            Region::Sidebar
        } else if self.details.header_active() {
            Region::Header
        } else {
            Region::Rows
        }
    }

    fn layout_content(&mut self, size: (f32, f32)) -> Rect {
        self.commands.set_window_size(size);
        let owned = self.sidebar.has_focus() || self.sidebar.captures_pointer();
        let area = self.sidebar.layout(Rect::new(0., 0., size.0, size.1));
        if owned && area.w == 0. {
            self.on_focused(|app| {
                app.details_disarmed = true;
                app.pages.blur();
                app.details.blur();
            });
        }
        self.layout_panes(size, area.right());
        area
    }

    fn capture_owner(&self, event: &Event) -> Option<Region> {
        if !matches!(
            event,
            Event::PointerMove { .. }
                | Event::PointerLeave
                | Event::Release {
                    button: Button::Left,
                    ..
                }
        ) {
            return None;
        }
        if self.sidebar.owns_event(event) {
            Some(Region::Sidebar)
        } else if self.details.captured() || self.pages.captured() {
            Some(Region::Rows)
        } else if self.address.dragging() {
            Some(Region::Address)
        } else {
            None
        }
    }

    fn keyboard_owner(&self, event: &Event) -> Option<Region> {
        matches!(
            event,
            Event::Key(_)
                | Event::Text(_)
                | Event::MenuKey { .. }
                | Event::Preedit(_)
                | Event::ImeEnabled
                | Event::ImeDisabled
        )
        .then(|| self.region())
    }

    fn address_takeover(&mut self, event: &Event, before: bool, taken: bool) -> bool {
        let command = match event {
            Event::Press { .. } | Event::Key(_) => true,
            #[cfg(feature = "a11y")]
            Event::Action(req) => matches!(
                req.action,
                accesskit::Action::Focus
                    | accesskit::Action::Click
                    | accesskit::Action::Expand
                    | accesskit::Action::Collapse
            ),
            _ => false,
        };
        if (!before && self.address.active()) || (taken && command) {
            self.sidebar.blur();
            self.pages.blur();
            self.details.blur();
            true
        } else {
            false
        }
    }

    // Tab includes the column header. F6 treats the entire table as one region.
    fn traverse(&mut self, event: &Event, visible: bool) -> bool {
        // An IME notification after blurring the editor must not cancel the
        // press. Actual commands take over capture and continue to their owner.
        if matches!(
            event,
            Event::Key(_) | Event::Text(_) | Event::MenuKey { .. }
        ) {
            self.sidebar.cancel_pointer();
        }
        let Event::Key(k) = event else { return false };
        if k.mods.ctrl || k.mods.control || k.mods.alt {
            return false;
        }
        let tab = match k.name {
            Some(KeyName::Tab) if !self.address.owns_tab(k.mods.shift) => true,
            Some(KeyName::F(6)) => false,
            _ => return false,
        };
        if k.repeat {
            return true;
        }
        use Region::*;
        let page = self.pages.has_controls();
        if tab
            && page
            && matches!(self.region(), Rows | Header)
            && self.pages.tab(k.mods.shift, false)
        {
            self.details_disarmed = false;
            self.details.blur();
            self.queued_visit = None;
            return true;
        }
        let previous = self.region();
        let next = match (previous, k.mods.shift) {
            (Address, false) | (Rows, true) if visible => Sidebar,
            (Header, true) if !tab => {
                if visible {
                    Sidebar
                } else {
                    Address
                }
            }
            (Address, false) | (Sidebar, false) | (Header, true) => Rows,
            (Rows, false) | (Address, true)
                if tab && !page && !self.home() && !self.details.grid_view() =>
            {
                Header
            }
            (Address, true) => Rows,
            _ => Address,
        };
        // From one pane to the other. The far one is entered at its near end.
        let crossed = self.step_panes(previous, next, k.mods.shift);
        let page = if crossed {
            self.pages.has_controls()
        } else {
            page
        };
        let (previous, next) = match crossed {
            true if !k.mods.shift || !tab || page || self.home() || self.details.grid_view() => {
                (Address, Rows)
            }
            true => (Address, Header),
            false => (previous, next),
        };
        self.address.blur();
        self.sidebar.blur();
        self.pages.blur();
        self.details.blur();
        self.queued_visit = None;
        match next {
            Sidebar => {
                self.sidebar.input(event);
            }
            Address => self.address.focus_trail(),
            _ if page => {
                self.details_disarmed = !self.pages.tab(k.mods.shift, true);
            }
            r => {
                self.details.focus(r == Header);
                if previous != r
                    && self.region() == r
                    && !self.page_blocks_details()
                    && !self
                        .pane
                        .as_ref()
                        .is_some_and(|pane| self.details.grid_transition(pane))
                {
                    self.details_disarmed = false;
                }
            }
        }
        if (!page || matches!(next, Address | Sidebar)) && self.region() != next {
            self.details_disarmed = true;
        }
        true
    }
    pub fn new(
        skin: Skin,
        dark: bool,
        trace: StartupTrace,
        opts: RunOptions,
        exit_code: Arc<AtomicI32>,
    ) -> Self {
        let places = Places::default();
        let classifier: Arc<dyn mdfile_core::net::DriveClassifier> = places.classifier.clone();
        #[cfg(feature = "measure-m1")]
        let classifier = opts
            .measurement
            .as_ref()
            .map_or(classifier, |s| Arc::new(s.classifier()));
        let net = NetServices::new(
            Default::default(),
            classifier,
            Arc::new(mdfile_win::WinSyncIoCanceller),
        );
        let mut state = AppState::with_net(net);
        let window_key = state.open_window();
        Self {
            title: Default::default(),
            tabs: Default::default(),
            split: None,
            parts: Default::default(),
            session: Session::default(),
            history: Default::default(),
            queued_visit: None,
            hidden_reveal: None,
            show_hidden: false,
            history_menu: None,
            commands: Default::default(),
            details_disarmed: false,
            places,
            sidebar: Sidebar::new(skin, Default::default(), &[]),
            address: AddressBar::new(skin, state.process.caches.net.clone()),
            pane: None,
            listing_wake: Default::default(),
            initial_paint: None,
            // Never install a system dispatcher for measurement or tests.
            files: if cfg!(test) || opts.measuring() {
                OpenController::default()
            } else {
                OpenController::system()
            },
            clip: clip::Files::new(!cfg!(test) && !opts.measuring()),
            select_name: None,
            select_parent_entry: false,
            details: Details::new(skin),
            tree: Default::default(),
            folders: Default::default(),
            thumbs: Default::default(),
            pages: Default::default(),
            toast: None,
            state,
            window_key,
            skin,
            pal: if dark { DARK } else { LIGHT },
            hover: None,
            pressed: Armed::new(),
            painted_views: None,
            trace,
            post_first_frame_started: false,
            opts,
            exit_code,
        }
    }

    pub fn load_sidebar(&mut self, store: mdfile_core::sidebar::SidebarStore) {
        self.sidebar = self.places.load(self.skin, store);
    }

    fn sidebar_action(&mut self, cx: &mut impl InputHost, action: sidebar::Action) {
        match action {
            sidebar::Action::Changed(prefs) => self.places.store.save(prefs),
            sidebar::Action::Open(target) => {
                if let Some(dest) = self.places.destination(target) {
                    self.navigate(cx, dest);
                } else if let sidebar::Target::Known(alias) = target {
                    self.address.open_pin(alias, cx.now());
                    self.sidebar.blur();
                }
                cx.schedule_address(&self.address);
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
            self.queued_visit = None;
            self.pages.blur();
            self.details.blur();
            self.address.blur();
        }
        (handled, action, transfer)
    }

    fn dispatch_sidebar(&mut self, cx: &mut impl InputHost, event: &Event, area: Rect) -> bool {
        let (handled, action, transfer) = self.route_sidebar(event);
        if transfer {
            cx.cancel_ime_composition();
            cx.clear_ime_focus();
            cx.schedule_address(&self.address);
            self.schedule_listing(cx);
            cx.request_redraw_all();
        }
        if let Some(action) = action {
            self.sidebar_action(cx, action);
        } else if handled {
            cx.request_redraw(area);
        }
        handled
    }

    fn dispatch_details(&mut self, cx: &mut impl InputHost, event: &Event, rows_active: bool) {
        // A commit ends preedit, but must not type-select an unpainted row.
        let event = if self.awaiting_first_rows() && matches!(event, Event::Text(_)) {
            &Event::ImeDisabled
        } else {
            event
        };
        if !self.route_to_details(event) {
            // A rejected row move must not leave Enter aimed at the old
            // cursor. Page controls, editors and composition own their keys.
            let dropped_move = rows_active
                && self.pane.as_ref().is_some_and(|p| {
                    matches!(
                        p.phase(),
                        PanePhase::Ready { .. } | PanePhase::Streaming { .. }
                    )
                })
                && self.details.row_key_intent(event);
            if dropped_move {
                self.details_disarmed = true;
            }
            if dropped_move || matches!(event, Event::Press { .. }) {
                self.details.disarm_file_click();
            }
            if self.pressed.held().is_none() {
                self.page_input(cx, event, rows_active);
            }
            return;
        }
        let Some(effect) =
            self.details_input(event, cx.mods(), cx.now(), cx.focused() && rows_active)
        else {
            return;
        };
        if self.inspect_input(event, effect.accepted) {
            cx.request_redraw_all();
        }
        if let Some(intent) = effect.file {
            self.drain_drives(cx);
            if let Err(error) = self.activate_file(intent, cx.focused(), cx.sender()) {
                self.file_error(cx, error);
            }
        }
        if matches!(event, Event::PointerMove { .. })
            && let Some(cursor) = self.details.cursor()
        {
            cx.set_cursor(cursor);
        }
        if effect.redraw {
            #[cfg(feature = "a11y")]
            if effect.accepted
                && matches!(event, Event::Action(request) if self.details.action_takes_focus(request))
            {
                self.address.blur();
                self.sidebar.blur();
                cx.cancel_ime_composition();
                cx.clear_ime_focus();
                cx.schedule_address(&self.address);
            }
            cx.request_redraw_all();
        }
        if effect.reschedule {
            self.schedule_details(cx);
        }
    }

    fn draw_content(
        &mut self,
        p: &mut Painter,
        size: (f32, f32),
        focused: bool,
        now: Instant,
    ) -> (Option<Rect>, Option<Instant>) {
        self.layout_content(size);
        if self.tabs.awaiting_paint {
            // A title-only draw still rebuilds all hit boxes. Only release
            // them once the address, sidebar and pane are inside the clip.
            let top = self.skin.title_h;
            let content = Rect::new(0., top, size.0, (size.1 - top).max(0.));
            let clip = p.clip(content);
            p.restore(clip);
            let (left, top, right, bottom) = p.dev_rect(content);
            self.tabs.awaiting_paint = left >= right
                || top >= bottom
                || clip.0 > left
                || clip.1 > top
                || clip.2 < right
                || clip.3 < bottom;
        }
        let focus = focused
            && matches!(self.region(), Region::Header | Region::Rows)
            && !self.commands.is_open()
            && !self.title.modal()
            && self.history_menu.is_none();
        let expires = self.draw_half(p, size, focus, now);
        let other = self
            .on_other(|app| app.draw_half(p, size, false, now))
            .flatten();
        let expires = expires.into_iter().chain(other).min();
        self.draw_split(p, size);
        self.draw_view_buttons(p, size);
        self.sidebar
            .draw(p, &self.pal, self.sidebar.pointer(), self.selected_place());
        let ime = self.address.draw(
            p,
            &self.pal,
            self.skin,
            Rect::new(0.0, 0.0, size.0, size.1),
            focused && !self.commands.is_open(),
        );
        if let Some(menu) = &mut self.history_menu {
            menu.draw(p, &self.pal, size.0, size.1);
        }
        self.title.draw_popup(p, &self.pal, size, self.skin.title_h);
        let ime = if self.commands.is_open() {
            self.draw_command_palette(p, size, focused)
        } else if self.title.modal() || self.history_menu.is_some() || self.sidebar.has_focus() {
            None
        } else if focused && !self.home() && !self.address.active() && !self.page_blocks_details() {
            self.details.ime()
        } else {
            ime
        };
        (ime, expires)
    }

    /// The rows of one pane, or what stands in their place.
    fn draw_half(
        &mut self,
        p: &mut Painter,
        size: (f32, f32),
        focus: bool,
        now: Instant,
    ) -> Option<Instant> {
        self.sync_thumbnails();
        if self.home() {
            let r = self.details.pane_rect(size);
            let x = r.x + self.skin.row_inset * 2.;
            let room = (r.right() - x).max(0.);
            p.text(
                Face::Semibold,
                self.skin.title_font_size,
                x,
                r.y + self.skin.row_h,
                "Home",
                self.pal.text,
                room,
            );
            p.text(
                Face::Ui,
                self.skin.font_size,
                x,
                r.y + 2. * self.skin.row_h,
                "Choose a place or press Ctrl+L to enter a path.",
                self.pal.muted,
                room,
            );
            None
        } else {
            self.draw_pane(p, size, focus, now)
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

    fn target(&mut self, w: f32, x: f32, y: f32) -> Option<Target> {
        for (i, control) in CONTROLS.into_iter().enumerate() {
            if self.skin.nav_rect(i).contains(x, y) && self.enabled(control) {
                return Some(Target::Nav(control));
            }
        }
        if !chrome::NATIVE_FRAME {
            for b in [WinButton::Close, WinButton::Max, WinButton::Min] {
                if self.caption_rect(w, b).contains(x, y) {
                    return Some(Target::Caption(b));
                }
            }
        }
        if self.skin.title_rect(w).contains(x, y) && !self.strip_hit(w, x, y) {
            Some(Target::Title)
        } else {
            None
        }
    }

    fn redraw_target(&self, cx: &mut impl InputHost, t: Option<Target>) {
        let w = cx.size().0;
        if let Some(Target::Caption(b)) = t {
            cx.request_redraw(self.caption_rect(w, b));
        } else if let Some(Target::Nav(control)) = t {
            cx.request_redraw(self.skin.nav_rect(control as usize));
        } else if let Some(Target::View(_)) = t {
            cx.request_redraw(self.skin.status_views(cx.size()));
        }
    }

    fn release_press(&mut self, cx: &mut impl InputHost) {
        cx.cancel_timer("history");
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
        if !self.opts.measuring() {
            self.exit_code.store(0, Ordering::SeqCst);
        }

        if self.opts.exit_after_first_frame {
            cx.exit();
            return;
        }

        // Watch system theme changes on platforms where winit does not deliver Event::Theme.
        let proxy = cx.proxy();
        mdshared_ui::platform::watch_system_dark(move || {
            proxy.send(Msg::Theme);
        });
        if self.session.state_enabled() {
            let proxy = cx.proxy();
            self.details.start(move || {
                proxy.send(Msg::Widths);
            });
        }
        let proxy = cx.proxy();
        self.thumbs.start(move || {
            proxy.send(Msg::Thumbnails);
        });
        let proxy = cx.proxy();
        self.address.start(move || {
            proxy.send(Msg::Address);
        });
        if !self.opts.measuring() {
            let proxy = cx.proxy();
            self.places.start(move || {
                proxy.send(Msg::Places);
            });
        }
        self.session.trace_bounds(cx);
        self.start_visit(cx);
        // Settle initial placement even when no move or resize event reaches us.
        self.session.moved(cx);
    }

    fn start_visit(&mut self, cx: &mut impl InputHost) {
        // The first presentation can still carry the host's pre-start tick.
        // Anchor navigation to fresh time, independently of the frame report.
        self.start_visit_with_clock(cx, Instant::now);
    }

    fn start_visit_with_clock(&mut self, cx: &mut impl InputHost, now: impl Fn() -> Instant) {
        let window = self.state.window_mut(self.window_key).unwrap();
        let restored = self.session.restore(
            window,
            self.opts.start_folder.as_deref(),
            self.address.base(),
        );
        let at = now();
        if let Some((id, tab)) = window.take_listing_changes(at).load {
            if let Some(pane) = &mut self.pane {
                // Test hosts can supply a reader with controlled backpressure.
                self.details.set_view(tab.view);
                pane.set_sort(tab.sort, at);
                self.tabs.active = Some(id);
            } else {
                self.install_pane(cx, id, &tab, at);
            }
            let started = now();
            // Allow one reader flush interval for the sorted snapshot to
            // follow a fast partial batch. Ready and failure paint immediately.
            let deadline = started + Duration::from_millis(16);
            self.prepare_visit(
                cx,
                Destination {
                    folder: tab.folder,
                    select: None,
                },
                None,
                started,
            );
            // Only coalesce paint. Drain every batch normally, even when the
            // bounded reader needs us to make space before it can finish.
            if let Some(pane) = &self.pane
                && pane.phase().is_loading()
                && now() < deadline
            {
                self.initial_paint = Some((pane.generation(), deadline));
                cx.timer_at("initial-paint", deadline);
            } else {
                cx.request_redraw_all();
            }
        } else {
            self.pane = None;
            self.address.show_home();
            if restored.is_err() {
                self.toast = Some("Cannot represent this start folder".into());
            }
            cx.request_redraw_all();
        }
        self.sync_split(cx, at);
    }

    fn cancel_launches(&mut self) {
        self.cancel_other();
        self.thumbs.retire();
        self.pages.cancel();
        self.files.close();
        self.tree.close();
        self.address.blur();
    }

    fn close(&mut self, cx: &mut Cx<'_, Msg>) {
        self.cancel_launches();
        if let Err(error) = self.session.close(cx, self.post_first_frame_started) {
            eprintln!("mdfile: session save not confirmed: {error}");
        }
        if let Err(error) = self.details.close() {
            eprintln!("mdfile: column widths: {error}");
        }
        if !self.clip.clipboard.close(clip::CLOSE_WAIT) {
            eprintln!("mdfile: the last copy may not have reached the clipboard");
        }
        self.state.close_window(self.window_key);
        cx.exit();
    }

    fn enabled(&self, control: Control) -> bool {
        self.pane.is_some()
            && self
                .address
                .base()
                .as_folder()
                .is_some_and(|base| self.history.enabled(control, base))
    }

    fn navigate(&mut self, cx: &mut impl InputHost, dest: Destination) {
        self.visit(cx, dest, None);
    }

    fn visit(&mut self, cx: &mut impl InputHost, dest: Destination, index: Option<usize>) {
        self.finish_initial_paint(cx);
        let now = cx.now();
        self.prepare_visit(cx, dest, index, now);
        cx.request_redraw_all();
    }

    fn prepare_visit(
        &mut self,
        cx: &mut impl InputHost,
        dest: Destination,
        index: Option<usize>,
        now: Instant,
    ) {
        if !self.away() {
            cx.cancel_ime_composition();
            self.release_press(cx);
            self.history_menu = None;
        }
        if self.pane.is_none() {
            self.load_from_home(cx, &dest, now);
        }
        self.begin_navigation(dest, index, now);
        if self.queued_visit.is_some() {
            cx.timer_at(self.lane("details"), now + mdshared_ui::dnd::FRAME);
        }
        self.schedule_listing(cx);
        self.sync_tree(cx);
    }

    fn begin_navigation(&mut self, dest: Destination, index: Option<usize>, now: Instant) {
        self.details_disarmed = false;
        if !self.away() {
            self.invalidate_view_buttons();
            self.sidebar.blur();
        }
        self.address.blur();
        self.details.blur();
        // A newly allocated listing has no outgoing snapshot. If its previous
        // residency is still packing, restore queues on the same Details FIFO.
        if !self
            .pane
            .as_ref()
            .is_some_and(|p| matches!(p.phase(), PanePhase::Idle))
            && self.details.defer_departure()
        {
            // Replay completed gestures against their original snapshot before
            // saving its identities. A newer destination replaces the old one.
            self.queued_visit = Some((dest, index.map(|i| self.history.visit_id(i))));
            return;
        }
        self.queued_visit = None;
        self.hidden_reveal = None;
        self.thumbs.retire();
        self.bind_initial_pane(&dest, now);
        self.commit_tab(true);
        let reveal = self.show_hidden
            || dest.select.as_ref().is_some_and(|f| f.hidden)
            || self.history.hidden(index);
        let Some(pane) = self.pane.as_mut() else {
            return;
        };
        self.history.depart(pane, &mut self.details);
        self.select_parent_entry = self.address.base().as_folder().is_some_and(|base| {
            dest.select
                .as_ref()
                .is_some_and(|t| Some(t.name.as_str()) == base.leaf_name())
                && base.parent().as_ref() == Some(&dest.folder)
        });
        self.address.show(dest.folder.clone());
        self.select_name = dest.select.map(|f| f.name);
        self.toast = None;
        self.pages.depart();
        pane.navigate_with_hidden(self.address.base().clone(), reveal, now);
        self.details.begin_visit(pane);
        self.history
            .request(pane, index, dest.folder, self.details.input_revision());
    }

    fn control(&mut self, cx: &mut impl InputHost, control: Control) {
        if control == Control::Refresh {
            if self
                .pane
                .as_ref()
                .is_some_and(|pane| matches!(pane.phase(), PanePhase::Idle))
                && let Some(folder) = self.address.base().as_folder().cloned()
            {
                self.navigate(
                    cx,
                    Destination {
                        folder,
                        select: None,
                    },
                );
                return;
            }
            if let Some(pane) = &mut self.pane {
                pane.refresh_visible(cx.now());
                self.tree.refresh(pane, cx.now());
                self.pages.observe_transition(pane, &mut self.details);
                self.history.retry(pane, self.details.input_revision());
                self.schedule_listing(cx);
                self.sync_tree(cx);
                cx.request_redraw_all();
            }
        } else if let Some(base) = self.address.base().as_folder()
            && let Some((dest, index)) = self.history.travel(control, base)
        {
            self.visit(cx, dest, index);
        }
    }

    fn cancel_navigation(&mut self, now: Instant, size: (f32, f32)) {
        self.pages.cancel();
        let Some(pane) = &mut self.pane else { return };
        let retry_origin = self.history.retry_origin(pane);
        let update = pane.cancel(now);
        // The view that comes back can be older than the setting.
        let hidden = self.show_hidden || self.history.reveals(pane);
        if pane.show_hidden() != hidden {
            pane.set_show_hidden(hidden, now);
        }
        self.history.clear_request();
        self.hidden_reveal = None;
        self.select_name = None;
        self.details.navigation();
        self.details.update(pane, update);
        self.layout_content(size);
        let pane = self.pane.as_mut().expect("just cancelled");
        if let Some(i) = retry_origin
            && matches!(pane.phase(), PanePhase::Idle)
        {
            self.begin_navigation(self.history.destination(i), Some(i), now);
            return;
        }
        if let Some(i) = self.history.origin() {
            let dest = self.history.destination(i);
            self.address.show(dest.folder.clone());
            if pane.listing().is_some()
                && pane.content_location().and_then(|l| l.as_folder()) == Some(&dest.folder)
            {
                self.history
                    .request(pane, Some(i), dest.folder, self.details.input_revision());
                self.resolve_selection();
                return;
            }
        }
        if pane.phase().is_loading() {
            // The previous content was also provisional, with no committed
            // visit to return to. Stop the implicit reload started by cancel.
            pane.cancel(now);
            self.details.navigation();
        }
    }

    fn schedule_listing(&self, cx: &mut impl InputHost) {
        if let Some(at) = self.pane.as_ref().and_then(|p| {
            self.listing_wake
                .deadline(p, self.details.blocks_listing(), cx.now())
        }) {
            cx.timer_at(self.lane("listing"), at);
        } else {
            cx.cancel_timer(self.lane("listing"));
        }
    }

    fn retire_drives(&mut self, update: &mdfile_core::sidebar::DriveUpdate, now: Instant) {
        self.files.retire(update);
        self.tabs.retire(update, now);
        self.folders.retire(update);
        self.on_focused(|app| app.retire_pane(update, now));
        self.on_other(|app| app.retire_pane(update, now));
    }

    fn retire_pane(&mut self, update: &mdfile_core::sidebar::DriveUpdate, now: Instant) {
        self.tree.retire(update, now);
        self.address.drives_changed(|c| update.changed(c));
        let affected = |folder: &mdfile_core::location::FolderPath| matches!(folder.root(),mdfile_core::location::PathRoot::Drive(c) if update.changed(*c));
        self.window_mut().retire_bookmarks(affected);
        if self
            .queued_visit
            .as_ref()
            .is_some_and(|(d, _)| affected(&d.folder))
        {
            self.queued_visit = None;
        }
        let history_changed = self.history.retire(&affected);
        let addressed = self.address.base().as_folder().is_some_and(affected);
        let mut target = false;
        let mut displayed = false;
        if let Some(pane) = &mut self.pane {
            displayed = pane.content_location().is_some_and(|l| update.replaced(l));
            target = pane.drives_changed(update, now);
            if target && self.show_hidden {
                // The reveal of one item ends with the old drive, the setting doesn't.
                pane.set_show_hidden(true, now);
            }
            if target {
                self.history
                    .replaced_target(pane, self.details.input_revision());
            }
        }
        if (history_changed || target || addressed) && !self.away() {
            // The removal may arrive on an earlier wake than the menu's
            // confirming key. Do not hand that key to the selection below.
            if self.history_menu.take().is_some() {
                self.details_disarmed = true;
                self.details.blur();
            }
            if matches!(self.pressed.held(), Some(Target::Nav(_))) {
                self.pressed.cancel();
            }
        }
        if target || displayed || addressed {
            self.thumbs.retire();
            self.pages.retire();
            self.session.retire_visit();
            self.details.navigation();
            self.listing_wake.dirty = true;
        }
        if target || addressed {
            self.select_name = None;
            self.select_parent_entry = false;
            self.hidden_reveal = None;
            self.toast = None;
        }
    }

    // The coalesced feed is authoritative, not the ordering of independent host wakes.
    fn drain_drives(
        &mut self,
        cx: &mut impl InputHost,
    ) -> Option<mdfile_core::sidebar::DriveUpdate> {
        let update = self.places.poll_drives(&mut self.sidebar)?;
        if update.topology_changed() {
            self.retire_drives(&update, cx.now());
            self.on_focused(|app| {
                app.on_drives_changed_for_palette(cx, &update);
                cx.schedule_address(&app.address);
                app.layout_content(cx.size());
                app.schedule_listing(cx);
            });
            self.on_other(|app| app.schedule_listing(cx));
        }
        cx.request_redraw_all();
        Some(update)
    }

    fn address_action(&mut self, cx: &mut impl InputHost, action: Action) {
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
        self.resolve_visit();
        self.commit_tab(false);
    }

    fn resolve_visit(&mut self) {
        let Some(pane) = &mut self.pane else { return };
        // The parent is already interactive. Once the user takes ownership,
        // leave remapping to Details and discard only the automatic target.
        if let Some((generation, revision)) = self.hidden_reveal
            && (generation != pane.generation() || revision != self.details.input_revision())
        {
            self.hidden_reveal = None;
            self.select_name = None;
        }
        let retry = self.hidden_reveal.is_some();
        if retry && pane.view_pending() {
            return;
        }
        if !retry && !self.history.ready(pane) {
            self.session.installed(pane, false);
            return;
        }
        let Some(listing) = pane.listing().cloned() else {
            return;
        };
        let Some(folder) = pane.content_location().and_then(|l| l.as_folder()).cloned() else {
            return;
        };
        // Commit the interactive parent before trying to reveal its child.
        // A later cancellation must restore this pane and this address together.
        let superseded = self
            .history
            .selection_superseded(self.details.input_revision());
        let saved = self.history.commit(pane);
        self.session.installed(pane, !retry);
        self.hidden_reveal = None;
        // Details already mapped the user's streamed selection to the final
        // sort. Commit the visit but leave that selection and its scroll alone.
        if superseded {
            self.details.seed_stream_grid();
            self.select_name = None;
            return;
        }
        if !retry
            && self.select_parent_entry
            && listing.total() > listing.len()
            && let Some(name) = &self.select_name
            && listing.row_of(&folder.to_path_buf().join(name)).is_none()
        {
            if !pane.show_hidden() {
                pane.set_show_hidden(true, Instant::now());
                self.history.reveal();
            }
            if pane.view_pending() {
                self.hidden_reveal = Some((pane.generation(), self.details.input_revision()));
                return;
            }
        }
        let Some(name) = self.select_name.take() else {
            if let Some(saved) = saved {
                self.details.restore(pane, saved);
            } else {
                self.restore_tab_bookmark();
            }
            return;
        };
        self.details.reset_for_target(pane.row_count());
        let path = folder.to_path_buf().join(&name);
        if let Some(row) = listing.row_of(&path).filter(|&i| {
            !self.select_parent_entry
                || listing
                    .entry(i)
                    .is_some_and(|e| e.kind == mdshared_app::dirlist::Kind::Folder)
        }) {
            self.details.reveal_target(row);
        } else if self.select_parent_entry && folder.is_windows() {
            self.details.find_departed(&listing, name);
        } else {
            self.toast = Some(format!("File no longer visible: {name}"));
        }
    }

    fn advance_details(&mut self, now: Instant) -> bool {
        let active = self.pane.as_mut().is_some_and(|pane| {
            let active = self.details.tick(pane, now);
            if !self.commands.is_open() && self.details.replay_claimed_rows() {
                self.details_disarmed = false;
            }
            active
        });
        if self.address.active() || self.commands.is_open() {
            self.queued_visit = None;
        }
        if self.queued_visit.is_some()
            && !self.details.defer_departure()
            && let Some((dest, id)) = self.queued_visit.take()
        {
            let index = id.and_then(|id| self.history.index_of(id));
            if id.is_some() && index.is_none() {
                return active;
            }
            self.begin_navigation(dest, index, now);
            return false;
        }
        active || self.queued_visit.is_some()
    }

    fn cancel_queued_visit(&mut self) -> bool {
        if self.queued_visit.take().is_none() {
            return false;
        }
        self.details.blur();
        true
    }

    fn details_input(
        &mut self,
        event: &Event,
        mods: Mods,
        now: Instant,
        rows_active: bool,
    ) -> Option<crate::details::InputEffect> {
        let previous = self.details.input_revision();
        let view = self.details.view();
        if self
            .details
            .grid_blocks_selection(self.pane.as_ref()?, event)
        {
            self.details_disarmed = true;
        }
        let mut effect = self.details.route_owned_input(
            self.pane.as_mut()?,
            event,
            mods,
            now,
            self.details_disarmed,
        );
        if rows_active && self.details.input_revision() != previous {
            self.details_disarmed = false;
        }
        if self.details.view() != view {
            self.commit_tab(true);
        }
        // An outside press can both dismiss PathBar and select a row. It
        // must not count as either half of a file double-click.
        if !rows_active
            || self.page_blocks_details()
            || self.address.active()
            || self.sidebar.has_focus()
            || self.sidebar.captures_pointer()
            || self.commands.busy()
            || self.palette_holds_files()
            || self.title.busy()
            || self.history_menu.is_some()
            || self.queued_visit.is_some()
            || self.pressed.held().is_some()
        {
            self.details.disarm_file_click();
            effect.file = None;
        }
        Some(effect)
    }

    fn activate_file(
        &mut self,
        intent: crate::details::Activation,
        focused: bool,
        send: impl FnOnce(Msg) + Send + 'static,
    ) -> std::io::Result<()> {
        if focused
            && !self.page_blocks_details()
            && !self.details_disarmed
            && !self.address.active()
            && !self.sidebar.has_focus()
            && !self.sidebar.captures_pointer()
            && !self.commands.busy()
            && !self.title.busy()
            && self.history_menu.is_none()
            && self.queued_visit.is_none()
            && self.hidden_reveal.is_none()
            && self.pressed.held().is_none()
            && !self.details.captured()
            && !self.details.blocks_listing()
            && let Some(pane) = &self.pane
            && let Some(row) = self.details.activation_row()
            && self.details.current_hit(&intent)
            && self.details.holds(&intent, pane, Some(row))
            && let Some((pane, row)) = self.tree.target(pane, &self.details, &intent, row)
        {
            // Each admitted wake owns its label. A rejected second request
            // cannot overwrite the first, even if the pane has since changed.
            let name = open_label(&intent.name);
            let original = name.clone();
            self.files
                .activate(
                    pane,
                    row,
                    |letter| self.places.retirement(letter),
                    move || send(Msg::FileOpen(original)),
                )
                .map_err(|error| open_error(&name, error))?;
            self.tabs.file_pending = true;
        }
        Ok(())
    }

    fn poll_file_error(&mut self, name: &str) -> Option<std::io::Error> {
        let result = self.files.poll()?;
        self.tabs.file_pending = false;
        if std::mem::take(&mut self.tabs.file_cancelled) {
            self.files = if cfg!(test) || self.opts.measuring() {
                OpenController::default()
            } else {
                OpenController::system()
            };
            return None;
        }
        result.err().map(|error| open_error(name, error))
    }

    fn file_error(&mut self, cx: &mut impl InputHost, error: std::io::Error) {
        self.toast = Some(error.to_string());
        cx.timer_at("toast", cx.now() + Duration::from_secs(3));
        cx.request_redraw_all();
    }

    fn schedule_details(&mut self, cx: &mut impl InputHost) {
        self.drain_drives(cx);
        if self.advance_details(cx.now()) {
            cx.timer_at(self.lane("details"), cx.now() + mdshared_ui::dnd::FRAME);
        } else {
            cx.cancel_timer(self.lane("details"));
        }
        if let Some(intent) = self.details.take_open()
            && !self.away()
            && !self.page_blocks_details()
            && !self.details_disarmed
            && cx.focused()
            && !self.address.active()
            && !self.sidebar.has_focus()
            && !self.commands.busy()
            && !self.title.busy()
            && self.history_menu.is_none()
            && self.queued_visit.is_none()
            && let Some(pane) = &self.pane
            && self.details.current_hit(&intent)
            && self
                .details
                .holds(&intent, pane, self.details.activation_row())
            && intent.kind == mdshared_app::dirlist::Kind::Folder
            && let Some(base) = pane.content_location().and_then(|l| l.as_folder())
        {
            if let Some(folder) = intent.folder(base) {
                self.navigate(
                    cx,
                    Destination {
                        folder,
                        select: None,
                    },
                );
            } else {
                self.toast = Some("Cannot represent this folder name".into());
                cx.timer_at("toast", cx.now() + Duration::from_secs(3));
            }
        }
        self.schedule_listing(cx);
        self.sync_tree(cx);
        if !self.away() {
            self.sync_open_command_palette(cx);
        }
    }

    fn finish_initial_paint(&mut self, cx: &mut impl InputHost) {
        if self.initial_paint.take().is_some() {
            cx.cancel_timer("initial-paint");
        }
    }

    fn initial_paint_due(&mut self, cx: &mut impl InputHost) {
        let Some((generation, _)) = self.initial_paint else {
            return;
        };
        if self.pane.as_ref().map(RealPaneListing::generation) != Some(generation) {
            self.initial_paint = None;
            return;
        }
        // Completion may already be queued behind this timer. If the poll
        // didn't itself request paint, show what we have even on a slow read.
        self.poll_listing(cx);
        if self.initial_paint.take().is_some() {
            cx.request_redraw_all();
        }
    }

    fn poll_listing(&mut self, cx: &mut impl InputHost) {
        // Backpressure: drain the listing again on remap completion, even if
        // the last wake was consumed while the worker held the old snapshots.
        if let Some(pane) = self.pane.as_mut() {
            let Some(update) =
                self.listing_wake
                    .poll(pane, self.details.blocks_listing(), cx.now())
            else {
                return;
            };
            if update.changed {
                // Reports and new scans void pictures before any later exit.
                self.sync_thumbnails();
                let Some(pane) = self.pane.as_mut() else {
                    return;
                };
                let generation = pane.generation();
                #[cfg(test)]
                if matches!(pane.phase(), mdfile_core::listing::PanePhase::Ready { .. })
                    && let Some(replacement) = self.places.fixture_on_ready.take()
                {
                    self.places.fixture_update = Some(replacement);
                }
                // The topology worker may have published during pane.poll().
                // Never install its retired result into Details or history.
                self.drain_drives(cx);
                let Some(pane) = self.pane.as_mut().filter(|p| p.generation() == generation) else {
                    return;
                };
                self.pages.observe(pane);
                if !update.remaps.is_empty() || update.provisional_remap.is_some() {
                    self.pages.rows_changed();
                }
                self.details.update(pane, update);
                self.layout_content(cx.size());
                self.resolve_selection();
                if self.toast.is_some() {
                    cx.timer_at("toast", cx.now() + Duration::from_secs(3));
                }
                self.schedule_details(cx);
                if let Some((initial, deadline)) = self.initial_paint
                    && cx.now() < deadline
                    && self
                        .pane
                        .as_ref()
                        .is_some_and(|p| p.generation() == initial && p.phase().is_loading())
                {
                    return;
                }
                self.finish_initial_paint(cx);
                cx.request_redraw_all();
                return;
            }
        }
        self.schedule_listing(cx);
    }

    fn history_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        let Some((choice, close)) = self.route_history(event) else {
            return false;
        };
        if let Some(i) = choice {
            self.visit(cx, self.history.destination(i), Some(i));
        } else if close {
            self.history_menu = None;
        }
        cx.request_redraw_all();
        true
    }

    fn show_history(&mut self) {
        self.pages.blur();
        self.queued_visit = None;
        self.sidebar.cancel_pointer();
        self.details.blur();
        self.address.blur();
        self.history_menu = self.history.menu(self.skin);
        if let Some(menu) = &mut self.history_menu {
            menu.highlight(0);
        }
    }

    fn open_history(&mut self, cx: &mut impl InputHost) {
        self.release_press(cx);
        cx.cancel_ime_composition();
        cx.clear_ime_focus();
        self.show_history();
        cx.schedule_address(&self.address);
        self.schedule_listing(cx);
        cx.request_redraw_all();
    }

    fn route_history(&mut self, event: &Event) -> Option<(Option<usize>, bool)> {
        let menu = self.history_menu.as_mut()?;
        let mut choice = None;
        let mut close = false;
        match event {
            Event::PointerMove { x, y } => {
                menu.pointer(*x, *y);
            }
            Event::Press { x, y, button, .. } => {
                if *button == Button::Left && menu.contains(*x, *y) {
                    menu.pointer(*x, *y);
                    choice = menu.chosen();
                }
                close = true;
            }
            Event::Wheel { dy, .. } => {
                menu.scroll_by(-*dy);
            }
            Event::Key(k) => match k.name {
                Some(KeyName::Up) => menu.step(false),
                Some(KeyName::Down) => menu.step(true),
                Some(KeyName::Enter) => choice = menu.chosen(),
                Some(KeyName::Escape) => close = true,
                _ => {}
            },
            Event::Release { .. } | Event::Text(_) | Event::Preedit(_) | Event::MenuKey { .. } => {}
            #[cfg(feature = "a11y")]
            Event::Action(req) => {
                use accesskit::Action;
                if req.action == Action::Collapse
                    && [a11y::id("Back"), a11y::id("history")].contains(&req.target_node)
                {
                    close = true;
                } else if let Some(i) = a11y::key_of("history", menu.items.len(), req.target_node)
                    && matches!(
                        req.action,
                        Action::Focus | Action::Click | Action::ScrollIntoView
                    )
                {
                    menu.highlight(i);
                    if req.action == Action::Click {
                        choice = menu.chosen();
                    }
                }
            }
            _ => return None,
        }
        // The visible menu is a snapshot. A commit behind it may have
        // shifted the indices or removed a visit. Consume Enter either way.
        let index = choice.and_then(|id| self.history.index_of(id));
        Some((index, close || (choice.is_some() && index.is_none())))
    }

    #[cfg(feature = "a11y")]
    fn accepts_input(
        &self,
        event: &Event,
        accepts: impl FnOnce(accesskit::NodeId) -> bool,
    ) -> bool {
        let Event::Action(request) = event else {
            return true;
        };
        // The served tree may still predate an opening menu. History owns
        // its entire dispatch; address menus share the normal input path.
        accepts(request.target_node)
            && (self.commands.is_open()
                || self.history_menu.is_some()
                || self.address.accepts_target(request.target_node))
    }

    #[cfg(feature = "a11y")]
    fn build_nodes(&self, tree: &mut a11y::Tree, title: &str, scale: f32) -> accesskit::NodeId {
        let root = tree.root();
        if let Some(focus) = self.command_palette_nodes(tree, title, scale) {
            return focus;
        }
        if let Some(focus) = self.title.popup_nodes(tree, title, scale) {
            return focus;
        }
        if let Some(menu) = &self.history_menu {
            let nodes = a11y::menu(tree, menu, "Back history", "history");
            if let Some(popup) = tree.get_mut(nodes.popup) {
                popup.set_expanded(true);
                popup.add_action(accesskit::Action::Collapse);
            }
            tree.add(root, a11y::window(title, scale, vec![nodes.popup]));
            tree.hide_behind(nodes.popup);
            return nodes.active.unwrap_or(nodes.popup);
        }
        let nodes = self.address.nodes(tree);
        let (details, focus) = self.focused_view().nodes(tree, self.home());
        let mut children = vec![];
        self.title.nodes(tree, &mut children, self.window());
        for control in CONTROLS {
            let label = control.label();
            let id = a11y::id(label);
            let rect = self.skin.nav_rect(control as usize);
            let disabled = !self.enabled(control);
            let mut node = if control == Control::Back {
                a11y::menu_button(label, label, rect, false, disabled)
            } else {
                a11y::button(label, label, rect, disabled)
            };
            node.remove_action(accesskit::Action::Focus);
            tree.add(id, node);
            children.push(id);
        }
        self.split_button_node(tree, &mut children);
        self.command_button_node(tree, &mut children);
        // Keep the menu owner in front too, so its Collapse action remains
        // reachable. Completions are non-modal and keep focus in the field.
        if let Some(popup) = nodes.popup
            && self.address.modal_popup()
        {
            let front = a11y::id("AddressPopupGroup");
            let mut group = accesskit::Node::new(accesskit::Role::Group);
            group.set_children(vec![nodes.bar, popup.popup]);
            tree.add(front, group);
            children.push(front);
            tree.hide_behind(front);
        } else {
            children.push(nodes.bar);
            if let Some(popup) = nodes.popup {
                children.push(popup.popup);
            }
        }
        let side = self
            .sidebar
            .nodes(tree, &mut children, self.selected_place());
        if let Some(other) = self.other_view() {
            let home = other.pane.is_none();
            let (other, _) = other.nodes(tree, home);
            self.split_nodes(tree, &mut children, details, other);
        } else {
            children.push(details);
        }
        self.view_button_nodes(tree, &mut children);
        tree.add(root, a11y::window(title, scale, children));
        match self.region() {
            Region::Address => nodes.focus,
            Region::Sidebar => side.unwrap_or(root),
            _ => focus,
        }
    }
}

#[cfg(feature = "measure-m1")]
impl MdfileApp {
    fn measurement_paint(&self, damage: Rect) -> Option<crate::measure::Paint> {
        self.pane
            .as_ref()
            .filter(|_| !self.page_blocks_details())
            .and_then(|p| self.details.measurement(p, damage))
    }

    fn measure_present(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) -> std::io::Result<()> {
        use crate::measure::Next;
        self.opts
            .measurement
            .as_mut()
            .unwrap()
            .observe_client(crate::measure::Client {
                logical_size: cx.size(),
                sidebar_width: self.details.sidebar_reservation(),
                painted_pins: self.sidebar.painted_pins(),
                scale: cx.scale(),
                dark: self.pal.dark,
                background: cx.background(),
                a11y_compiled: cfg!(feature = "a11y"),
            })?;
        if !self.post_first_frame_started {
            if report.ok && report.on_screen {
                let session = self.opts.measurement.as_mut().unwrap();
                session.first_visible(report.frame)?;
                cx.timer_at("measure", session.idle_deadline());
                self.on_first_frame(cx, report.at);
                let session = self.opts.measurement.as_mut().unwrap();
                session.workers(self.session.measured_open()?, self.details.widths_started())?;
                session.generation = self.pane.as_ref().map(RealPaneListing::generation);
            }
            return Ok(());
        }
        let session = self.opts.measurement.as_mut().unwrap();
        let pane = self
            .pane
            .as_mut()
            .ok_or_else(|| std::io::Error::other("missing pane"))?;
        match session.presented(report, cx.next_frame(), pane, &mut self.details)? {
            Next::Wait => {}
            Next::Redraw => {
                self.schedule_details(cx);
                cx.request_redraw_all();
            }
            Next::Finish => self.finish_measurement(cx),
        }
        Ok(())
    }

    fn finish_measurement(&mut self, cx: &mut Cx<'_, Msg>) {
        self.cancel_launches();
        let session = self.opts.measurement.as_ref().unwrap();
        let shutdown = self.session.close(cx, self.pane.is_some());
        let stored = self
            .session
            .measured_close(shutdown)
            .map_err(|e| std::io::Error::new(e.kind(), format!("session close: {e}")));
        let widths = self
            .details
            .close()
            .map_err(|e| std::io::Error::other(format!("column widths: {e}")));
        let result = self
            .pane
            .as_ref()
            .ok_or_else(|| std::io::Error::other("missing pane"))
            .and_then(|pane| {
                stored?;
                widths?;
                session.finish(&self.trace, pane)
            });
        match result {
            Ok(()) => self.exit_code.store(0, Ordering::SeqCst),
            Err(error) => eprintln!("mdfile measurement: {error}"),
        }
        self.state.close_window(self.window_key);
        cx.exit();
    }
}

impl MdfileApp {
    fn route_event(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        #[cfg(feature = "a11y")]
        if !self.accepts_input(event, |node| cx.accessibility_accepts(node)) {
            return true;
        }
        // A tab, a menu or the palette may take over next, and would never see it let go.
        self.interrupt_divider(cx, event);
        // First, so a key that opens the palette also ends a held view button.
        if self.interrupt_view_press(cx, event) || self.command_palette_input(cx, event) {
            return true;
        }
        if self.title_barrier(cx, event) {
            if matches!(event, Event::Press { .. }) {
                cx.forget_click();
            }
            return true;
        }
        if press::is_lost(event) {
            self.invalidate_view_buttons();
            if matches!(event, Event::Focus(false)) {
                self.pages.blur();
            } else {
                self.pages.geometry_changed();
            }
            // Scale and capture loss invalidate hit geometry, not keyboard
            // ownership. Details and PathBar release their own gestures below.
            self.release_press(cx);
            if matches!(event, Event::Focus(false))
                && (self.sidebar.has_focus() || self.history_menu.is_some())
            {
                self.details_disarmed = true;
            }
            self.sidebar.input(event);
            if matches!(event, Event::Focus(false)) {
                self.history_menu = None;
            }
            cx.request_redraw_all();
        }
        if self.post_first_frame_started {
            self.drain_drives(cx);
            let area = self.layout_content(cx.size());
            if self.history_menu.is_none()
                && !self.address.modal_popup()
                && self.tab_input(cx, event)
            {
                if matches!(event, Event::Press { x, y, .. } if self.skin.title_rect(cx.size().0).contains(*x, *y))
                {
                    cx.forget_click();
                }
                self.reconcile_title(cx.size().0);
                return true;
            }
            if matches!(event, Event::Resize { .. }) {
                self.invalidate_view_buttons();
                if matches!(self.pressed.held(), Some(Target::View(_))) {
                    self.release_press(cx);
                }
                self.pages.geometry_changed();
                self.on_other(|app| app.pages.geometry_changed());
            }
            if self.history_input(cx, event) {
                return true;
            }
            if self.title_input(cx, event) {
                if matches!(event, Event::Press { .. }) {
                    cx.forget_click();
                }
                return true;
            }
            if matches!(
                event,
                Event::Key(_) | Event::Text(_) | Event::MenuKey { .. }
            ) && self.pages.cancel_pointer()
            {
                cx.request_redraw_all();
            }
            if self.divider_input(cx, event) {
                return true;
            }
            if self.traverse(event, area.w > 0.) {
                self.settle_focus(cx);
                self.release_press(cx);
                cx.cancel_ime_composition();
                cx.clear_ime_focus();
                cx.schedule_address(&self.address);
                self.schedule_listing(cx);
                cx.request_redraw_all();
                return true;
            }
            let motion = matches!(
                event,
                Event::PointerMove { .. }
                    | Event::PointerLeave
                    | Event::Release {
                        button: Button::Left,
                        ..
                    }
            );
            match self.capture_owner(event) {
                Some(Region::Sidebar) => {
                    self.dispatch_sidebar(cx, event, area);
                    return true;
                }
                Some(Region::Rows | Region::Header) => {
                    self.dispatch_details(cx, event, true);
                    return true;
                }
                Some(Region::Address) => {
                    if let (_, Some(action)) = cx.address_input(&mut self.address, event) {
                        self.address_action(cx, action);
                    }
                    return true;
                }
                None => {}
            }
            if self.command_button_input(cx, event) || self.view_button_input(cx, event) {
                return true;
            }
            // A press on the other pane takes the focus from these. What it means there
            // still depends on who had it.
            let address_before = self.address.active();
            let sidebar_before = self.sidebar.has_focus();
            if self.under_address(event) {
                self.pointer_covered(cx, event);
            } else if self.split_input(cx, event) {
                return true;
            }
            if matches!(event, Event::Press { .. }) && sidebar_before {
                self.details_disarmed = true;
                self.sidebar.blur();
                cx.request_redraw_all();
            }
            #[cfg(feature = "a11y")]
            if let Event::Action(req) = event
                && matches!(
                    req.action,
                    accesskit::Action::Click | accesskit::Action::Expand
                )
                && let Some(control) = CONTROLS
                    .into_iter()
                    .find(|c| a11y::id(c.label()) == req.target_node)
            {
                if req.action == accesskit::Action::Expand {
                    if control == Control::Back && self.enabled(control) {
                        self.open_history(cx);
                    }
                } else if self.enabled(control) {
                    cx.cancel_ime_composition();
                    self.address.blur();
                    self.sidebar.blur();
                    self.pages.blur();
                    self.details.blur();
                    self.control(cx, control);
                }
                return true;
            }
            let (taken, action) = cx.address_input(&mut self.address, event);
            if !address_before && self.address.active() {
                self.queued_visit = None;
            }
            if let Some(action) = action {
                self.address_action(cx, action);
            }
            if address_before != self.address.active() {
                cx.cancel_ime_composition();
            }
            if self.address_takeover(event, address_before, taken) {
                self.schedule_listing(cx);
                cx.request_redraw_all();
            }
            if taken && matches!(event, Event::PointerMove { .. }) && self.details.clear_hover() {
                cx.request_redraw_all();
            }
            if !taken && matches!(event, Event::PointerMove { .. }) {
                // The address bar has just set the cursor of a point outside it.
                self.other_cursor(cx);
            }
            if taken && !(motion && self.pressed.held().is_some()) {
                return true;
            }
            if !taken && self.command_key(cx, event) {
                return true;
            }
            if !taken
                && let Event::Key(key) = event
                && let Some(action) = self.sidebar.shortcut(key)
            {
                self.sidebar_action(cx, action);
                self.layout_content(cx.size());
                self.schedule_listing(cx);
                return true;
            }
            if !taken
                && self.address.permits_shortcut(event)
                && !self.details.captured()
                && self.pressed.held().is_none()
            {
                if let Some(control) = navigation::shortcut(event) {
                    if self.enabled(control) {
                        self.address.blur();
                        self.control(cx, control);
                    }
                    return true;
                }
                if matches!(&event,Event::Key(k) if k.mods.none() && !k.repeat && k.name==Some(KeyName::Escape))
                {
                    if self.cancel_queued_visit() {
                        self.schedule_listing(cx);
                        cx.request_redraw_all();
                        return true;
                    }
                    if self.pane.as_ref().is_some_and(|p| p.phase().is_loading()) {
                        self.cancel_navigation(cx.now(), cx.size());
                        self.schedule_details(cx);
                        cx.request_redraw_all();
                        return true;
                    }
                }
            }
            if listing_refresh_key(event) && !self.address.active() {
                self.control(cx, Control::Refresh);
                return true;
            }
            if !(motion && self.pressed.held().is_some()) {
                let owner = self.keyboard_owner(event);
                if matches!(owner, None | Some(Region::Sidebar)) {
                    let handled = self.dispatch_sidebar(cx, event, area);
                    if handled && !motion {
                        if matches!(event, Event::Press { .. }) {
                            self.pages.blur();
                            // Blank space and scrollbar tracks can take the
                            // press without supplying a destination.
                            self.details_disarmed = true;
                            self.queued_visit = None;
                            self.address.blur();
                            cx.cancel_ime_composition();
                            cx.clear_ime_focus();
                            cx.schedule_address(&self.address);
                            self.details.blur();
                            self.schedule_listing(cx);
                            cx.request_redraw_all();
                        }
                        return true;
                    }
                }
                if matches!(owner, None | Some(Region::Rows | Region::Header)) {
                    self.dispatch_details(cx, event, !address_before && !taken);
                }
            }
        }
        if matches!(event, Event::Focus(true)) {
            self.recover_pane(cx);
            self.on_other(|app| app.recover_pane(cx));
            cx.request_redraw_all();
            return true;
        }
        false
    }

    fn recover_pane(&mut self, cx: &mut impl InputHost) {
        if let Some(pane) = &mut self.pane {
            pane.recover_remote(cx.now());
            self.tree.recover(pane, cx.now());
            self.pages.observe_transition(pane, &mut self.details);
            self.history.retry(pane, self.details.input_revision());
        }
        self.schedule_listing(cx);
        self.sync_tree(cx);
    }

    fn window_event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let w = cx.size().0;
        match event {
            Event::PointerMove { x, y } => {
                let t = self
                    .view_hover_at(cx.size(), x, y)
                    .or_else(|| self.target(w, x, y));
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
                button: Button::Right,
                ..
            } if self.target(w, x, y) == Some(Target::Nav(Control::Back)) => {
                self.open_history(cx);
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
                    if t == Target::Nav(Control::Back) {
                        cx.timer_at("history", cx.now() + Duration::from_millis(500));
                    }
                    self.redraw_target(cx, Some(t));
                }
                None => {}
            },
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                cx.cancel_timer("history");
                let held = self.pressed.held().copied();
                self.redraw_target(cx, held);
                let target = self.target(w, x, y);
                let Some(t) = self.pressed.release(target.as_ref()) else {
                    return;
                };
                match t {
                    Target::Nav(control) => self.control(cx, control),
                    Target::Caption(WinButton::Close) => self.close(cx),
                    Target::Caption(WinButton::Max) => cx.toggle_maximize(),
                    Target::Caption(WinButton::Min) => cx.minimize(),
                    Target::Title | Target::View(_) => {}
                }
            }
            Event::Theme { dark } => {
                self.pal = if dark { DARK } else { LIGHT };
                cx.set_dark(dark);
                cx.request_redraw_all();
            }
            Event::Focus(false) => cx.request_redraw_all(),
            Event::CloseRequested => self.close(cx),
            _ => {}
        }
    }

    fn route_message(&mut self, cx: &mut impl InputHost, message: Msg) {
        self.drain_drives(cx);
        match message {
            Msg::Recovery(id) => {
                if id == self.tabs.active {
                    self.poll_recovery(cx);
                } else {
                    self.on_other(|app| {
                        if id == app.tabs.active {
                            app.poll_recovery(cx);
                        }
                    });
                }
            }
            Msg::Places => {
                self.places.poll(&mut self.sidebar);
                self.layout_content(cx.size());
                self.schedule_listing(cx);
                cx.request_redraw_all();
            }
            Msg::Address => {
                if let Some(action) = self.address.poll(cx.now()) {
                    self.address_action(cx, action);
                }
                cx.schedule_address(&self.address);
                cx.request_redraw_all();
            }
            Msg::Widths => {
                if self.details.loaded() {
                    cx.request_redraw_all();
                }
            }
            Msg::Thumbnails => {
                let mut poll = |app: &mut Self| {
                    if app.thumbs.poll() {
                        cx.request_redraw(app.details.pane_rect(cx.size()));
                    }
                };
                poll(self);
                self.on_other(poll);
            }
            Msg::Clipboard => self.poll_clipboard(cx),
            Msg::Listing => self.poll_listing(cx),
            Msg::Tree(wake) if self.split.is_none() => self.poll_tree(cx, Some(wake)),
            Msg::Tree(_) => {
                // Two trees number their folders from the same start.
                self.poll_tree(cx, None);
                self.on_other(|app| app.poll_tree(cx, None));
            }
            Msg::Resident(id) => {
                if self.tabs.active == Some(id) {
                    self.poll_listing(cx);
                } else {
                    self.on_other(|app| {
                        if app.tabs.active == Some(id) {
                            app.poll_listing(cx);
                        }
                    });
                }
            }
            Msg::FileOpen(name) => {
                // A slow handler may finish after travel or during a selection
                // remap. Neither listing generation nor listing backpressure applies.
                if let Some(error) = self.poll_file_error(&name) {
                    self.file_error(cx, error);
                }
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
}

impl App for MdfileApp {
    type Message = Msg;

    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        self.trace.mark_now("window");
        #[cfg(feature = "measure-m1")]
        let open = self
            .opts
            .measurement
            .as_ref()
            .is_none_or(|s| s.with_state());
        #[cfg(not(feature = "measure-m1"))]
        let open = true;
        if open {
            self.session = Session::open(cx, &mut self.trace);
        }
        if let Some(s) = self.opts.seconds
            && let Some(deadline) = cx.now().checked_add(Duration::from_secs(s))
        {
            cx.timer_at("close", deadline);
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        if self.opts.measuring() {
            if matches!(event, Event::CloseRequested) {
                self.close(cx);
            }
            return;
        }
        if self.post_first_frame_started
            && matches!(event, Event::Moved { .. } | Event::Resize { .. })
        {
            self.session.moved(cx);
        }
        if !self.route_event(cx, &event) {
            self.window_event(cx, event);
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        self.route_message(cx, message);
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        self.drain_drives(cx);
        self.layout_content(cx.size());
        match name {
            "place" => self.session.settle(cx),
            "tab-eviction" => self.sync_tabs(cx, cx.now(), false),
            "close" => self.close(cx),
            #[cfg(feature = "measure-m1")]
            "measure"
                if self
                    .opts
                    .measurement
                    .as_ref()
                    .is_some_and(|s| s.idle_done(cx.now())) =>
            {
                self.finish_measurement(cx);
            }
            "history"
                if self.pressed.is(&Target::Nav(Control::Back))
                    && self.hover == Some(Target::Nav(Control::Back)) =>
            {
                self.open_history(cx);
            }
            "address" => {
                self.address.tick(cx);
                self.message(cx, Msg::Address);
            }
            "command-field" => self.tick_command_field(cx),
            "listing" => self.message(cx, Msg::Listing),
            "tree" => self.poll_tree(cx, None),
            "initial-paint" => self.initial_paint_due(cx),
            "recovery" => self.poll_recovery(cx),
            "page-status" => cx.request_redraw_all(),
            "details" => {
                self.schedule_details(cx);
                cx.request_redraw_all();
            }
            "other-listing" => {
                self.on_other(|app| app.poll_listing(cx));
            }
            "other-tree" => {
                self.on_other(|app| app.poll_tree(cx, None));
            }
            "other-recovery" => {
                self.on_other(|app| app.poll_recovery(cx));
            }
            "other-details" => {
                self.on_other(|app| app.schedule_details(cx));
                cx.request_redraw_all();
            }
            "toast" => {
                self.toast = None;
                cx.request_redraw_all();
            }
            _ => {}
        }
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, damage: Rect) {
        #[cfg(feature = "measure-m1")]
        let started = Instant::now();
        self.trace.mark_now("first_draw");

        let pal = self.pal;
        let skin = self.skin;
        let (w, _) = cx.size();

        // Empty page surface.
        p.fill(damage, pal.page);

        self.draw_title(p, w, cx.title(), cx.focused());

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
        let nav = |t| {
            if let Some(Target::Nav(control)) = t {
                Some(control)
            } else {
                None
            }
        };
        navigation::draw(
            p,
            skin,
            &pal,
            CONTROLS.map(|c| self.enabled(c)),
            nav(self.hover),
            nav(self.pressed.held().copied()),
        );
        self.draw_split_button(p, w);
        self.draw_command_button(p, w);
        #[cfg(feature = "measure-m1")]
        if self.opts.measuring() {
            self.sidebar.begin_measurement(damage);
        }
        let (ime, expires) = self.draw_content(p, cx.size(), cx.focused(), cx.now());
        cx.set_ime_focus(ime);
        if let Some(at) = expires {
            cx.timer_at("page-status", at)
        } else {
            cx.cancel_timer("page-status");
        }
        #[cfg(feature = "measure-m1")]
        if self.opts.measuring() {
            let paint = self.measurement_paint(damage);
            // Host::frame has already called Presents::begin before draw.
            self.opts
                .measurement
                .as_mut()
                .unwrap()
                .drawn(cx.next_frame() - 1, started, paint);
        }
    }

    fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
        #[cfg(feature = "measure-m1")]
        if self.opts.measurement.is_some() {
            if let Err(error) = self.measure_present(cx, report) {
                eprintln!("mdfile measurement: {error}");
                cx.exit();
            }
            return;
        }
        if report.ok && report.on_screen {
            self.on_first_frame(cx, report.at);
        }
    }

    #[cfg(feature = "a11y")]
    fn accessibility(&mut self, cx: &mut Cx<'_, Msg>, tree: &mut a11y::Tree) -> accesskit::NodeId {
        self.layout_content(cx.size());
        self.layout_title_nodes(cx.size().0);
        self.layout_command_palette(cx.size());
        #[cfg(feature = "measure-m1")]
        if let Some(session) = &mut self.opts.measurement {
            session.accessibility_tree();
        }
        self.build_nodes(tree, cx.title(), cx.scale())
    }
}

#[cfg(test)]
mod navigation_tests;
#[cfg(test)]
mod startup_paint_tests;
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
            app.build_nodes(&mut tree, "test", 1.)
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
        app.resolve_selection();
        assert_eq!(app.select_name.as_deref(), Some("late.txt"));
        assert!(app.toast.is_none());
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
        app.begin_navigation(dest, None, Instant::now());
        loop {
            let pane = app.pane.as_mut().unwrap();
            let update = pane.poll(Instant::now());
            app.details.update(pane, update);
            if matches!(pane.phase(), PanePhase::Ready { .. }) {
                break;
            }
            rx.recv_timeout(until.saturating_duration_since(Instant::now()))
                .unwrap();
        }
        app.resolve_selection();
        assert_eq!(app.details.selection().single(), Some(0));
        assert!(app.select_name.is_none());
        app.details.navigation();
        app.resolve_selection();
        assert!(app.details.selection().is_empty());
        let generation = app.pane.as_ref().unwrap().generation();
        app.begin_navigation(
            Destination {
                folder,
                select: None,
            },
            None,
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
        assert!(app.details.selection().is_empty());
    }

    #[test]
    fn hit_testing_uses_skin_geometry() {
        let trace = StartupTrace::new(Instant::now(), false);
        let mut app = MdfileApp::new(
            Skin::look_a(),
            false,
            trace,
            RunOptions::default(),
            Arc::new(AtomicI32::new(0)),
        );
        let w = 1280.0;

        // Title drag area.
        assert_eq!(app.target(w, 120.0, 20.0), Some(Target::Title));
        app.post_first_frame_started = true;
        assert_eq!(app.target(w, 120., 20.), None);
        assert_eq!(app.target(w, 249., 23.), None);
        assert_eq!(app.target(w, 120., 4.), Some(Target::Title));
        assert_eq!(app.target(w, 700., 20.), Some(Target::Title));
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
