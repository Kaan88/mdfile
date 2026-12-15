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
use crate::skin::Skin;

mod input_host;
use input_host::InputHost;

/// Messages sent from worker threads to the window loop.
pub enum Msg {
    /// The system's light or dark setting may have changed (Linux's settings portal).
    Theme,
    Address,
    Listing,
    FileOpen(String),
    Widths,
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
    session: Session,
    history: History,
    queued_visit: Option<(Destination, Option<mdfile_core::listing::Generation>)>,
    hidden_reveal: Option<(mdfile_core::listing::Generation, u64)>,
    history_menu: Option<mdshared_ui::menu::Menu<mdfile_core::listing::Generation>>,
    address: AddressBar,
    pane: Option<RealPaneListing>,
    listing_wake: ListingWake,
    files: OpenController,
    select_name: Option<String>,
    select_parent_entry: bool,
    details: Details,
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
            session: Session::default(),
            history: Default::default(),
            queued_visit: None,
            hidden_reveal: None,
            history_menu: None,
            address: AddressBar::new(skin, state.process.caches.net.clone()),
            pane: None,
            listing_wake: Default::default(),
            // Never install a system dispatcher for measurement or tests.
            files: if cfg!(test) || opts.measuring() {
                OpenController::default()
            } else {
                OpenController::system()
            },
            select_name: None,
            select_parent_entry: false,
            details: Details::new(skin),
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
        if self.skin.title_rect(w).contains(x, y) {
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
        self.address.start(move || {
            proxy.send(Msg::Address);
        });
        let proxy = cx.proxy();
        let pane = real_pane_listing(&self.state.process.caches.net, move || {
            proxy.send(Msg::Listing);
        });
        self.session.trace_bounds(cx);
        self.start_visit(cx, pane);
    }

    fn start_visit(&mut self, cx: &mut impl InputHost, mut pane: RealPaneListing) {
        let folder = self.session.start_folder(
            self.opts.start_folder.as_deref(),
            self.address.base(),
            &mut pane,
            cx.now(),
        );
        self.pane = Some(pane);
        if let Some(folder) = folder {
            self.navigate(
                cx,
                Destination {
                    folder,
                    select: None,
                },
            );
        } else {
            self.toast = Some("Cannot represent this start folder".into());
            cx.request_redraw_all();
        }
    }

    fn close(&mut self, cx: &mut Cx<'_, Msg>) {
        if let Err(error) = self.session.close(cx, self.pane.is_some()) {
            eprintln!("mdfile: session save not confirmed: {error}");
        }
        if let Err(error) = self.details.close() {
            eprintln!("mdfile: column widths: {error}");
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
        cx.cancel_ime_composition();
        self.release_press(cx);
        self.history_menu = None;
        self.begin_navigation(dest, index, cx.now());
        if self.queued_visit.is_some() {
            cx.timer_at("details", cx.now() + mdshared_ui::dnd::FRAME);
        }
        self.schedule_listing(cx);
        cx.request_redraw_all();
    }

    fn begin_navigation(&mut self, dest: Destination, index: Option<usize>, now: Instant) {
        self.address.blur();
        self.details.blur();
        if self.details.defer_departure() {
            // Replay completed gestures against their original snapshot before
            // saving its identities. A newer destination replaces the old one.
            self.queued_visit = Some((dest, index.map(|i| self.history.visit_id(i))));
            return;
        }
        self.queued_visit = None;
        self.hidden_reveal = None;
        let reveal = dest.select.as_ref().is_some_and(|f| f.hidden) || self.history.hidden(index);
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
        self.details.navigation();
        pane.navigate_with_hidden(self.address.base().clone(), reveal, now);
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
                self.history.retry(pane, self.details.input_revision());
                self.schedule_listing(cx);
                cx.request_redraw_all();
            }
        } else if let Some(base) = self.address.base().as_folder()
            && let Some((dest, index)) = self.history.travel(control, base)
        {
            self.visit(cx, dest, index);
        }
    }

    fn cancel_navigation(&mut self, now: Instant, size: (f32, f32)) {
        let Some(pane) = &mut self.pane else { return };
        let update = pane.cancel(now);
        self.history.clear_request();
        self.hidden_reveal = None;
        self.select_name = None;
        self.details.navigation();
        self.details.update(pane, update);
        self.details.layout(size, pane.row_count());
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
            cx.timer_at("listing", at);
        } else {
            cx.cancel_timer("listing");
        }
    }

    fn address_action(&mut self, cx: &mut impl InputHost, action: Action) {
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
            }
            if pane.view_pending() {
                self.hidden_reveal = Some((pane.generation(), self.details.input_revision()));
                return;
            }
        }
        let Some(name) = self.select_name.take() else {
            if let Some(saved) = saved {
                self.details.restore(pane, saved);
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
            self.details.reveal(row);
        } else if self.select_parent_entry && folder.is_windows() {
            self.details.find_departed(&listing, name);
        } else {
            self.toast = Some(format!("File no longer visible: {name}"));
        }
    }

    fn advance_details(&mut self, now: Instant) -> bool {
        let active = self
            .pane
            .as_mut()
            .is_some_and(|pane| self.details.tick(pane, now));
        if self.address.active() {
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
        let mut effect = self
            .details
            .route_input(self.pane.as_mut()?, event, mods, now);
        // An outside press can both dismiss PathBar and select a row. It
        // must not count as either half of a file double-click.
        if !rows_active
            || self.address.active()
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
            && !self.address.active()
            && self.history_menu.is_none()
            && self.queued_visit.is_none()
            && self.hidden_reveal.is_none()
            && self.pressed.held().is_none()
            && !self.details.captured()
            && !self.details.blocks_listing()
            && let Some(pane) = &self.pane
            && let Some(row) = self.details.activation_row()
            && intent.matches(pane, Some(row))
        {
            // Each admitted wake owns its label. A rejected second request
            // cannot overwrite the first, even if the pane has since changed.
            let name = open_label(&intent.name);
            let original = name.clone();
            self.files
                .activate(pane, row, move || send(Msg::FileOpen(original)))
                .map_err(|error| open_error(&name, error))?;
        }
        Ok(())
    }

    fn poll_file_error(&mut self, name: &str) -> Option<std::io::Error> {
        self.files
            .poll()?
            .err()
            .map(|error| open_error(name, error))
    }

    fn file_error(&mut self, cx: &mut impl InputHost, error: std::io::Error) {
        self.toast = Some(error.to_string());
        cx.timer_at("toast", cx.now() + Duration::from_secs(3));
        cx.request_redraw_all();
    }

    fn schedule_details(&mut self, cx: &mut impl InputHost) {
        if self.advance_details(cx.now()) {
            cx.timer_at("details", cx.now() + mdshared_ui::dnd::FRAME);
        } else {
            cx.cancel_timer("details");
        }
        if let Some(intent) = self.details.take_open()
            && cx.focused()
            && !self.address.active()
            && self.history_menu.is_none()
            && self.queued_visit.is_none()
            && let Some(pane) = &self.pane
            && intent.matches(pane, self.details.activation_row())
            && intent.kind == mdshared_app::dirlist::Kind::Folder
            && let Some(base) = pane.content_location().and_then(|l| l.as_folder())
        {
            if let Some(name) = intent.name.to_str() {
                self.navigate(
                    cx,
                    Destination {
                        folder: base.join_segment(name),
                        select: None,
                    },
                );
            } else {
                self.toast = Some("Cannot represent this folder name".into());
                cx.timer_at("toast", cx.now() + Duration::from_secs(3));
            }
        }
        self.schedule_listing(cx);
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
                self.details.update(pane, update);
                self.details.layout(cx.size(), pane.row_count());
                self.resolve_selection();
                if self.toast.is_some() {
                    cx.timer_at("toast", cx.now() + Duration::from_secs(3));
                }
                self.schedule_details(cx);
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
        self.queued_visit = None;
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
        self.show_history();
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
            Event::Release { .. } | Event::Text(_) | Event::Preedit(_) => {}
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
    fn build_nodes(&self, tree: &mut a11y::Tree, title: &str, scale: f32) -> accesskit::NodeId {
        let root = tree.root();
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
        let (details, focus) = self.details.nodes(tree, self.pane.as_ref());
        let mut children = vec![];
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
        children.extend([nodes.bar, details]);
        tree.add(root, a11y::window(title, scale, children));
        if nodes.focus == nodes.bar && !self.address.active() {
            focus
        } else {
            nodes.focus
        }
    }
}

#[cfg(feature = "measure-m1")]
impl MdfileApp {
    fn measure_present(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) -> std::io::Result<()> {
        use crate::measure::Next;
        self.opts
            .measurement
            .as_mut()
            .unwrap()
            .observe_client(crate::measure::Client {
                logical_size: cx.size(),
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
            .and_then(|pane| session.check(pane))
            .and(stored)
            .and(widths)
            .and_then(|()| session.finish(&self.trace));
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
        if press::is_lost(event) {
            // Scale and capture loss invalidate hit geometry, not keyboard
            // ownership. Details and PathBar release their own gestures below.
            self.release_press(cx);
            if matches!(event, Event::Focus(false)) {
                self.history_menu = None;
            }
            cx.request_redraw_all();
        }
        if self.post_first_frame_started {
            if self.history_input(cx, event) {
                return true;
            }
            let address_before = self.address.active();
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
            if (!address_before && self.address.active())
                || (taken && matches!(event, Event::Press { .. } | Event::Key(_)))
            {
                self.details.blur();
                self.schedule_listing(cx);
            }
            let address_key = self.address.active()
                && matches!(
                    event,
                    Event::Key(_)
                        | Event::Text(_)
                        | Event::ImeEnabled
                        | Event::ImeDisabled
                        | Event::Preedit(_)
                );
            let captured = self.details.captured()
                && matches!(event, Event::PointerMove { .. } | Event::Release { .. });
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
            if taken
                && !captured
                && matches!(event, Event::PointerMove { .. })
                && self.details.clear_hover()
            {
                cx.request_redraw_all();
            }
            if (captured || !(taken || address_key))
                && let Some(effect) = self.details_input(
                    event,
                    cx.mods(),
                    cx.now(),
                    cx.focused() && !address_before && !taken,
                )
            {
                if let Some(intent) = effect.file
                    && let Err(error) = self.activate_file(intent, cx.focused(), cx.sender())
                {
                    self.file_error(cx, error);
                }
                if matches!(event, Event::PointerMove { .. })
                    && let Some(cursor) = self.details.cursor()
                {
                    cx.set_cursor(cursor);
                }
                if effect.changed {
                    #[cfg(feature = "a11y")]
                    if matches!(&event, Event::Action(request) if matches!(request.action,accesskit::Action::Focus|accesskit::Action::Click))
                    {
                        if self.address.active() {
                            cx.cancel_ime_composition();
                        }
                        self.address.blur();
                    }
                    cx.request_redraw_all();
                }
                if effect.reschedule {
                    self.schedule_details(cx);
                }
            }
            if taken
                && !matches!(
                    event,
                    Event::PointerMove { .. } | Event::PointerLeave | Event::Release { .. }
                )
            {
                return true;
            }
        }
        false
    }

    fn window_event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        let w = cx.size().0;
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
                let Some(t) = self.pressed.release(self.target(w, x, y).as_ref()) else {
                    return;
                };
                match t {
                    Target::Nav(control) => self.control(cx, control),
                    Target::Caption(WinButton::Close) => self.close(cx),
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
            _ if listing_refresh_key(&event) && !self.address.active() => {
                self.control(cx, Control::Refresh)
            }
            Event::Focus(true) => {
                if let Some(pane) = &mut self.pane {
                    pane.recover_remote(cx.now());
                    self.history.retry(pane, self.details.input_revision());
                }
                self.schedule_listing(cx);
                cx.request_redraw_all();
            }
            Event::Focus(false) => cx.request_redraw_all(),
            Event::CloseRequested => self.close(cx),
            _ => {}
        }
    }

    fn route_message(&mut self, cx: &mut impl InputHost, message: Msg) {
        match message {
            Msg::Address => {
                if let Some(action) = self.address.poll(cx.now()) {
                    self.address_action(cx, action);
                }
                cx.schedule_address(&self.address);
                cx.request_redraw_all();
            }
            Msg::Widths => {
                self.details.loaded();
                cx.request_redraw_all();
            }
            Msg::Listing => self.poll_listing(cx),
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
        if self.pane.is_some() && matches!(event, Event::Moved { .. } | Event::Resize { .. }) {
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
        match name {
            "place" => self.session.settle(cx),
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
            "listing" => self.message(cx, Msg::Listing),
            "details" => {
                self.schedule_details(cx);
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
        self.details.layout(
            cx.size(),
            self.pane.as_ref().map_or(0, RealPaneListing::row_count),
        );
        self.details.draw(
            p,
            &pal,
            self.pane.as_ref(),
            cx.focused() && !self.address.active(),
            self.toast.as_deref(),
        );
        #[cfg(feature = "measure-m1")]
        if let Some(session) = &mut self.opts.measurement {
            let paint = self
                .pane
                .as_ref()
                .and_then(|p| self.details.measurement(p, damage));
            // Host::frame has already called Presents::begin before draw.
            session.drawn(cx.next_frame() - 1, started, paint);
        }
        let ime = self.address.draw(
            p,
            &pal,
            skin,
            Rect::new(0.0, 0.0, w, cx.size().1),
            cx.focused(),
        );
        if let Some(menu) = &mut self.history_menu {
            menu.draw(p, &pal, w, cx.size().1);
        }
        cx.set_ime_focus(if self.history_menu.is_some() {
            None
        } else if cx.focused() && !self.address.active() {
            self.details.ime()
        } else {
            ime
        });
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
mod tests {
    use super::*;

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
