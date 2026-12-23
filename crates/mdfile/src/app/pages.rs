//! Pane-local presentation of listing phases. Only the listing advances the clock.
use super::*;
use mdfile_core::{
    listing::{Generation, ListingErrorKind, LoadStage},
    location::{FolderPath, PathRoot},
    net::{OpKind, OpSlot, SlotPoll, StartOpError},
};
use mdfile_win::shell_address::Recovery;
use std::{io, time::SystemTime};

mod paint;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Cancel,
    Retry,
    Back,
    Settings,
    Explorer,
}
use Command::*;
const EXPLORER_LIMITS: &str =
    "Explorer must verify the folder. No commas, %, reserved names or trailing dots/spaces.";

impl Command {
    fn label(self) -> &'static str {
        match self {
            Cancel => "Cancel",
            Retry => "Retry",
            Back => "Go back",
            Settings => "Open Network settings",
            Explorer => "Open in Explorer",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Quiet,
    Progress,
    Connecting,
    Failed,
    Lost,
    Empty,
}

fn kind(pane: &RealPaneListing) -> Option<Kind> {
    classify(pane.phase(), pane.row_count() == 0 && !pane.view_pending())
}

fn classify(phase: &PanePhase, empty: bool) -> Option<Kind> {
    match phase {
        PanePhase::Loading { stage, .. } => Some(match stage {
            LoadStage::Quiet => Kind::Quiet,
            LoadStage::ProgressLine => Kind::Progress,
            LoadStage::Connecting => Kind::Connecting,
        }),
        PanePhase::Failed(_) => Some(Kind::Failed),
        PanePhase::Disconnected { .. } => Some(Kind::Lost),
        PanePhase::Ready { .. } if empty => Some(Kind::Empty),
        _ => None,
    }
}

struct Page {
    kind: Kind,
    heading: String,
    message: String,
    system: String,
    status: String,
    buttons: Vec<(Command, Rect)>,
}

impl Page {
    fn new(
        phase: &PanePhase,
        kind: Kind,
        count: usize,
        stamp: &str,
        back: bool,
        hidden: bool,
    ) -> Self {
        let mut page = Self {
            kind,
            heading: String::new(),
            message: String::new(),
            system: String::new(),
            status: String::new(),
            buttons: vec![],
        };
        let mut add = |action| page.buttons.push((action, Rect::new(0., 0., 0., 0.)));
        match phase {
            PanePhase::Loading {
                stage: LoadStage::Connecting,
                ..
            } => {
                page.heading = phase.connecting_label().unwrap();
                page.message = "Still waiting for the server.".into();
                page.status = "Connecting…".into();
                add(Cancel);
            }
            PanePhase::Failed(e) => {
                let offline = matches!(
                    e.kind,
                    ListingErrorKind::Unreachable | ListingErrorKind::TimedOut
                );
                if e.cached_failure {
                    page.heading = format!("Couldn't open {}", e.location.display_path());
                    page.message = "This request was skipped after an earlier timeout.".into();
                    page.status = "Request skipped".into();
                } else if offline {
                    page.heading = format!("Can't reach {}", e.location.display_path());
                    page.message =
                        "The server did not answer. Your other tabs and drives are not affected."
                            .into();
                    page.status = "Offline".into();
                } else {
                    page.heading = if e.offer_open_in_explorer {
                        "Access denied"
                    } else {
                        "Can't open folder"
                    }
                    .into();
                    page.message = e.summary.clone();
                    page.status = page.heading.clone();
                }
                // An abandoned read has no OS reply. Say exactly what timed out.
                page.system = e.system_message.clone().unwrap_or_else(|| {
                    if e.kind == ListingErrorKind::TimedOut {
                        "The folder read timed out after 15 seconds.".into()
                    } else {
                        String::new()
                    }
                });
                if e.kind != ListingErrorKind::DriveChanged {
                    add(Retry);
                }
                if back {
                    add(Back);
                }
                if e.offer_network_settings {
                    add(Settings);
                }
                if e.offer_open_in_explorer {
                    add(Explorer);
                }
            }
            PanePhase::Disconnected { location, .. } => {
                page.heading = format!("Connection to {} lost.", location.display_path());
                page.message = format!("Showing the list as it was at {stamp}.");
                page.status = format!(
                    "{} {} · as of {stamp}",
                    mdshared_app::fmt::count(count as u64),
                    if count == 1 { "item" } else { "items" }
                );
                add(Retry);
            }
            PanePhase::Ready { .. } => {
                page.heading = if hidden {
                    "No visible items"
                } else {
                    "This folder is empty."
                }
                .into();
                add(Explorer);
            }
            _ => {}
        }
        page
    }
}

#[derive(Default)]
pub(super) struct Pages {
    #[cfg(feature = "a11y")]
    ids: crate::details::PaneIds,
    // Actions only target a painted page in the current generation.
    painted: Option<(Generation, Page)>,
    // An installed replacement must not take the prior frame's input.
    rows_visible: Option<Generation>,
    #[cfg(test)]
    pub(super) pause_recovery: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    previous: Option<Page>,
    focused: Option<Command>,
    hover: Option<Command>,
    pressed: Option<Command>,
    scan: Option<(Instant, SystemTime)>,
    worker: OpSlot<io::Result<()>>,
    /// When `worker` has to have answered.
    due: Option<Instant>,
    barrier: bool,
}

impl Pages {
    pub(super) fn switch_tab(&mut self) {
        self.cancel();
        self.rows_visible = None;
        self.barrier = true;
    }

    fn blocks(&self, pane: Option<&RealPaneListing>) -> bool {
        self.barrier || self.painted.is_some() || pane.and_then(kind).is_some()
    }

    #[cfg(feature = "a11y")]
    pub(super) fn owns_node(&self, target: accesskit::NodeId) -> bool {
        self.painted.as_ref().is_some_and(|(generation, page)| {
            let mut buttons = page.buttons.iter();
            buttons.any(|b| self.ids.scope(button_id(*generation, page.kind, b.0)) == target)
        })
    }

    fn quiet_header(&self, pane: Option<&RealPaneListing>) -> bool {
        self.previous.is_none() && pane.and_then(kind) == Some(Kind::Quiet)
    }

    #[cfg(test)]
    pub(super) fn explorer_center(&self) -> (f32, f32) {
        let rect = self
            .painted
            .as_ref()
            .unwrap()
            .1
            .buttons
            .iter()
            .find(|b| b.0 == Explorer)
            .unwrap()
            .1;
        (rect.x + rect.w / 2., rect.y + rect.h / 2.)
    }
    pub(super) fn has_controls(&self) -> bool {
        !self.barrier
            && self
                .painted
                .as_ref()
                .is_some_and(|(_, p)| !p.buttons.is_empty())
    }

    pub(super) fn rows_changed(&mut self) {
        self.barrier |= self.rows_visible.is_some();
    }

    pub(super) fn retire(&mut self) {
        self.cancel();
        self.scan = None;
    }

    pub(super) fn geometry_changed(&mut self) {
        self.rows_changed();
        self.pressed = None;
        self.hover = None;
        self.barrier |= self.painted.is_some();
    }

    pub(super) fn captured(&self) -> bool {
        self.pressed.is_some()
    }

    pub(super) fn cancel_pointer(&mut self) -> bool {
        self.pressed.take().is_some()
    }

    #[cfg(test)]
    pub(super) fn recovery_pending(&self) -> bool {
        self.worker.is_pending()
    }

    pub(super) fn lost(&self, pane: &RealPaneListing) -> bool {
        match kind(pane) {
            Some(Kind::Lost) => true,
            Some(Kind::Quiet) => self.previous.as_ref().is_some_and(|p| p.kind == Kind::Lost),
            _ => false,
        }
    }

    // Tab visits each button once, then leaves the pane. The disconnected
    // rows are a separate stop immediately before Retry.
    pub(super) fn tab(&mut self, reverse: bool, enter: bool) -> bool {
        let Some((_, page)) = &self.painted else {
            return false;
        };
        let n = page.buttons.len();
        let start = usize::from(page.kind == Kind::Lost);
        let current = (!enter)
            .then(|| page.buttons.iter().position(|b| Some(b.0) == self.focused))
            .flatten()
            .map(|i| i + start)
            .or((!enter && start == 1).then_some(0));
        let next = if reverse {
            current.unwrap_or(n + start).checked_sub(1)
        } else {
            Some(current.map_or(0, |i| i + 1))
        };
        let Some(i) = next.filter(|i| *i < n + start) else {
            return false;
        };
        self.focused = i.checked_sub(start).map(|i| page.buttons[i].0);
        self.pressed = None;
        true
    }

    // Refresh and focus recovery can fail synchronously without a poll update.
    pub(super) fn observe_transition(&mut self, pane: &RealPaneListing, details: &mut Details) {
        if kind(pane).is_some() && !self.matches(pane) {
            details.reset_page_input();
        }
        self.observe(pane);
    }

    pub(super) fn observe(&mut self, pane: &RealPaneListing) {
        // Startup has no outgoing frame to invalidate. Both the first batch
        // and a direct Ready install can precede the first draw of these rows.
        if pane.row_count() > 0 && self.rows_visible.is_none() && kind(pane).is_none() {
            self.barrier = true;
        }
        if let Some(at) = pane.scanned_at()
            && self.scan.map(|s| s.0) != Some(at)
        {
            self.scan = Some((at, SystemTime::now()));
        }
        if !self.matches(pane) && self.painted.is_some() {
            // Until the next paint, a press on the stale page must not
            // select a row in an as-yet invisible replacement listing.
            self.blur();
            self.worker.cancel();
        }
    }

    fn matches(&self, pane: &RealPaneListing) -> bool {
        self.painted.as_ref().is_some_and(|(generation, p)| {
            *generation == pane.generation() && Some(p.kind) == kind(pane)
        })
    }

    pub(super) fn blur(&mut self) {
        self.pressed = None;
        self.focused = None;
        self.hover = None;
    }
    pub(super) fn cancel(&mut self) {
        self.rows_changed();
        self.blur();
        self.barrier |= self.painted.is_some();
        self.painted = None;
        self.previous = None;
        self.worker.cancel();
    }

    pub(super) fn depart(&mut self) {
        self.rows_changed();
        self.blur();
        self.barrier |= self.painted.is_some();
        self.worker.cancel();
        if let Some((_, page)) = self.painted.take()
            && page.kind != Kind::Quiet
        {
            self.previous = Some(page);
        }
    }

    fn start_recovery(
        &mut self,
        net: &NetServices,
        places: &Places,
        request: Recovery,
        now: Instant,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Instant, StartOpError> {
        let target = match &request {
            Recovery::Explorer(folder) => folder.clone(),
            // Local admission token only: never depend on the identity of C:.
            Recovery::NetworkSettings => FolderPath::new(PathRoot::Posix, vec![]),
        };
        let deadline = now + net.config().stat_deadline;
        let retired = match target.root() {
            PathRoot::Drive(c) => Some(places.retirement(*c)),
            _ => None,
        };
        #[cfg(test)]
        let pause = self.pause_recovery.take();
        self.worker.start(
            &net.address_probes(),
            target.into(),
            OpKind::Stat,
            None,
            now,
            wake,
            move |cancel| {
                #[cfg(not(test))]
                {
                    mdfile_win::shell_address::recover(
                        request,
                        cancel,
                        deadline,
                        retired.as_deref(),
                    )
                }
                #[cfg(test)]
                {
                    mdfile_win::shell_address::recover_with(
                        request,
                        cancel,
                        deadline,
                        retired.as_deref(),
                        |request| {
                            let handoff = pause.map(|(ready, release)| {
                                ready.send(()).unwrap();
                                release.recv_timeout(Duration::from_secs(5)).unwrap();
                                ready
                            });
                            Ok(move || {
                                if let Some(sent) = handoff {
                                    let _ = sent.send(());
                                }
                                Err(io::Error::other(format!("fake: {request:?}")))
                            })
                        },
                    )
                }
            },
        )?;
        self.due = Some(deadline);
        Ok(deadline)
    }

    fn recovery_result(&mut self, now: Instant) -> Option<String> {
        match self.worker.poll_io(now) {
            SlotPoll::Ready(_, Ok(())) => Some("Open request sent.".into()),
            SlotPoll::Ready(_, Err(e)) => Some(format!("Could not open: {e}")),
            SlotPoll::TimedOut { .. } => Some("Opening timed out.".into()),
            _ => None,
        }
    }

    fn input(&mut self, event: &Event) -> Option<Command> {
        let (_generation, page) = self.painted.as_ref()?;
        let hit = |x, y| {
            page.buttons
                .iter()
                .find(|(_, r)| r.contains(x, y))
                .map(|b| b.0)
        };
        match event {
            Event::PointerMove { x, y } => self.hover = hit(*x, *y),
            Event::PointerLeave => self.hover = None,
            Event::Press {
                button: Button::Left,
                x,
                y,
                clicks,
                ..
            } => {
                self.pressed = hit(*x, *y).filter(|_| *clicks == 1);
                self.focused = None;
            }
            Event::Release {
                button: Button::Left,
                x,
                y,
                ..
            } => {
                return self.pressed.take().filter(|a| Some(*a) == hit(*x, *y));
            }
            Event::Key(k) if !k.repeat && !page.buttons.is_empty() => {
                let shift = Mods {
                    shift: true,
                    ..Default::default()
                };
                let plain = k.mods.none();
                match k.name {
                    Some(KeyName::Tab) if plain || k.mods == shift => {}
                    Some(KeyName::Left | KeyName::Right) if plain => {}
                    Some(KeyName::Enter | KeyName::Space) if plain => {
                        // Never implicitly launch another app from an empty list.
                        return self.focused.or_else(|| {
                            page.buttons
                                .first()
                                .map(|b| b.0)
                                .filter(|a| page.kind != Kind::Lost && matches!(a, Cancel | Retry))
                        });
                    }
                    _ => return None,
                }
                let n = page.buttons.len();
                if page.kind == Kind::Lost && self.focused.is_some() {
                    self.focused = None;
                    return None;
                }
                let reverse = k.mods.shift || k.name == Some(KeyName::Left);
                let i = page.buttons.iter().position(|b| Some(b.0) == self.focused);
                let next = if reverse {
                    (i.unwrap_or(0) + n - 1) % n
                } else {
                    i.map_or(0, |i| (i + 1) % n)
                };
                self.focused = Some(page.buttons[next].0);
            }
            #[cfg(feature = "a11y")]
            Event::Action(req) => {
                let &(command, _) = page.buttons.iter().find(|b| {
                    self.ids.scope(button_id(*_generation, page.kind, b.0)) == req.target_node
                })?;
                match req.action {
                    accesskit::Action::Click => {
                        self.pressed = None;
                        return Some(command);
                    }
                    accesskit::Action::Focus => {
                        self.pressed = None;
                        self.focused = Some(command);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }

    #[cfg(feature = "a11y")]
    pub(super) fn nodes(
        &self,
        tree: &mut a11y::Tree,
        root: accesskit::NodeId,
    ) -> Option<(accesskit::NodeId, accesskit::NodeId)> {
        let (generation, page) = self.painted.as_ref()?;
        let mut node = accesskit::Node::new(accesskit::Role::Group);
        let label = format!("{} {} {}", page.heading, page.message, page.system);
        node.set_label(if label.trim().is_empty() {
            "Loading…"
        } else {
            label.trim()
        });
        node.set_live(accesskit::Live::Polite);
        let mut focus = root;
        let mut children = vec![];
        for &(cmd, rect) in &page.buttons {
            let id = self.ids.scope(button_id(*generation, page.kind, cmd));
            let mut button = a11y::button(cmd.label(), cmd.label(), rect, false);
            if cmd == Explorer {
                button.set_description(EXPLORER_LIMITS);
            }
            tree.add(id, button);
            children.push(id);
            if self.focused == Some(cmd) {
                focus = id;
            }
        }
        node.set_children(children);
        tree.add(root, node);
        Some((root, focus))
    }
}

#[cfg(feature = "a11y")]
fn button_id(generation: Generation, kind: Kind, action: Command) -> accesskit::NodeId {
    a11y::id(&format!("Listing.{}.{kind:?}.{action:?}", generation.get()))
}

/// One pane, as accessibility reads it: the one with the focus, or the other half of a split.
#[cfg_attr(not(feature = "a11y"), allow(dead_code))]
pub(super) struct PaneView<'a> {
    /// Keeps the fixed node names of two panes apart.
    pub(super) scope: &'static str,
    pub(super) pane: Option<&'a RealPaneListing>,
    pub(super) pages: &'a Pages,
    pub(super) details: &'a Details,
    pub(super) toast: Option<&'a str>,
}

#[cfg(feature = "a11y")]
impl PaneView<'_> {
    fn id(&self, name: &str) -> accesskit::NodeId {
        a11y::id(&format!("{}{name}", self.scope))
    }

    /// The root of the pane's nodes, and the one that has the focus while the pane does.
    pub(super) fn nodes(
        &self,
        tree: &mut a11y::Tree,
        home: bool,
    ) -> (accesskit::NodeId, accesskit::NodeId) {
        if home {
            let id = self.id("Home");
            let mut node = accesskit::Node::new(accesskit::Role::Group);
            node.set_label("Home. Choose a place or press Ctrl+L to enter a path.");
            tree.add(id, node);
            return (id, id);
        }
        if self.pages.quiet_header(self.pane)
            && let Some(header) = self.details.pending_header(tree)
        {
            return header;
        }
        if self.pages.blocks(self.pane)
            && (self.pages.barrier || !self.pane.is_some_and(|p| self.pages.matches(p)))
        {
            let root = self.id("Listing.Transition");
            tree.add(root, accesskit::Node::new(accesskit::Role::Group));
            return (root, root);
        }
        let Some((root, focus)) = self.pages.nodes(tree, self.id("Listing.Page")) else {
            return self.details.nodes(tree, self.pane);
        };
        let (_, page) = self.pages.painted.as_ref().unwrap();
        let mut active = focus;
        if page.kind == Kind::Lost {
            let (list, rows) = self.details.nodes(tree, self.pane);
            tree.get_mut(root).unwrap().push_child(list);
            if self.pages.focused.is_none() {
                active = rows;
            }
        }
        let id = self.id("Listing.RecoveryStatus");
        let mut status = accesskit::Node::new(accesskit::Role::Status);
        status.set_label(self.toast.unwrap_or(&page.status));
        status.set_live(accesskit::Live::Polite);
        tree.add(id, status);
        tree.get_mut(root).unwrap().push_child(id);
        (root, active)
    }
}

impl MdfileApp {
    pub(super) fn draw_pane(
        &mut self,
        p: &mut Painter,
        size: (f32, f32),
        focus: bool,
        now: Instant,
    ) -> Option<Instant> {
        let blocked = self.page_blocks_details();
        let visible = self.pages.rows_visible;
        #[cfg(feature = "a11y")]
        {
            self.pages.ids = self.details.pane_ids();
        }
        let expires = self.draw_page(p, size, focus, now);
        // The host clips even a full draw pass to its damage. Building row hit
        // boxes during a title-only redraw doesn't make the rows visible.
        if !self.page_blocks_details() {
            let covered = self.details.record_body_paint(p);
            if blocked && !covered {
                self.pages.rows_visible = visible;
                self.pages.barrier = true;
            }
        }
        expires
    }

    pub(super) fn page_blocks_details(&self) -> bool {
        self.pages.blocks(self.pane.as_ref())
    }

    pub(super) fn awaiting_first_rows(&self) -> bool {
        self.pages.barrier && self.pages.rows_visible.is_none()
    }

    // The banner and the snapshot share the pane. Decide ownership once,
    // against the painted generation, before any command can change it.
    fn inspect_lost(&self, event: &Event) -> bool {
        if self.pages.barrier
            || !self
                .pane
                .as_ref()
                .is_some_and(|p| kind(p) == Some(Kind::Lost) && self.pages.matches(p))
        {
            return false;
        }
        // A held Retry owns pointer motion and release. Snapshot accessibility
        // still routes through Details, which decides whether focus transferred.
        match event {
            #[cfg(feature = "a11y")]
            Event::Action(req) => self.pages.painted.as_ref().is_some_and(|(g, p)| {
                self.pages.ids.scope(button_id(*g, p.kind, Retry)) != req.target_node
            }),
            _ if self.pages.captured() => false,
            Event::Key(k) => matches!(
                k.name,
                Some(
                    KeyName::Up
                        | KeyName::Down
                        | KeyName::Home
                        | KeyName::End
                        | KeyName::PageUp
                        | KeyName::PageDown
                        | KeyName::Escape
                )
            ),
            Event::Press { y, .. } => {
                *y >= self.details.pane_rect((0., 0.)).y + self.skin.page_banner
            }
            Event::Release { .. }
            | Event::Wheel { .. }
            | Event::PointerMove { .. }
            | Event::PointerLeave => true,
            _ => false,
        }
    }

    pub(super) fn route_to_details(&self, event: &Event) -> bool {
        // A live reflow or first batch changes hit geometry, not composition
        // ownership. A quiet header can already be visible for this visit.
        if self.pages.barrier
            && matches!(
                event,
                Event::ImeEnabled | Event::Preedit(_) | Event::ImeDisabled | Event::Text(_)
            )
            && self.pane.as_ref().is_some_and(|p| {
                kind(p).is_none()
                    && self.pages.rows_visible.is_none_or(|g| g == p.generation())
                    && self
                        .pages
                        .painted
                        .as_ref()
                        .is_none_or(|(g, page)| *g == p.generation() && page.kind == Kind::Quiet)
            })
        {
            return true;
        }
        // A live-to-live remap can replace the rows under an existing
        // scrollbar or header drag. Finish its gesture without accepting
        // a new press against the unpainted rows.
        press::is_lost(event)
            || !self.page_blocks_details()
            || self.inspect_lost(event)
            || (self.pages.barrier
                && self.details.captured()
                && matches!(event, Event::Release { .. }))
    }

    pub(super) fn inspect_input(&mut self, event: &Event, changed: bool) -> bool {
        if self
            .pages
            .painted
            .as_ref()
            .is_none_or(|(_, page)| page.kind != Kind::Lost)
        {
            return false;
        }
        let before = (self.pages.hover, self.pages.focused, self.pages.pressed);
        match event {
            Event::PointerMove { .. } | Event::PointerLeave => {
                self.pages.input(event);
            }
            Event::Press { .. } | Event::Key(_) if changed => self.pages.blur(),
            #[cfg(feature = "a11y")]
            Event::Action(req) if changed && self.details.action_takes_focus(req) => {
                self.pages.blur()
            }
            _ => {}
        }
        before != (self.pages.hover, self.pages.focused, self.pages.pressed)
    }

    pub(super) fn focused_view(&self) -> PaneView<'_> {
        PaneView {
            scope: "",
            pane: self.pane.as_ref(),
            pages: &self.pages,
            details: &self.details,
            toast: self.toast.as_deref(),
        }
    }

    pub(super) fn page_input(&mut self, cx: &mut impl InputHost, event: &Event, rows_active: bool) {
        self.drain_drives(cx);
        if self.details_disarmed
            && matches!(event, Event::Key(k) if matches!(k.name,Some(KeyName::Enter|KeyName::Space)))
        {
            return;
        }
        let Some(pane) = self.pane.as_ref() else {
            return;
        };
        if self.pages.barrier || !self.pages.matches(pane) {
            // A loading frame may already have released the tab barrier.
            // A discarded press cannot authorize Enter on restored rows.
            if matches!(event, Event::Press { .. }) {
                self.details_disarmed = true;
            }
            return;
        }
        // A press dismissing the address editor can disarm restored rows
        // above, but must not also press a page button.
        if (!rows_active && matches!(event, Event::Press { .. }))
            || self.queued_visit.is_some()
            || self.address.modal_popup()
            || self.history_menu.is_some()
        {
            return;
        }
        let before = (self.pages.pressed, self.pages.focused, self.pages.hover);
        let action = self.pages.input(event);
        if action.is_some() || self.pages.focused != before.1 || self.pages.pressed.is_some() {
            self.details_disarmed = false;
        }
        if before != (self.pages.pressed, self.pages.focused, self.pages.hover) {
            cx.request_redraw_all();
        }
        #[cfg(feature = "a11y")]
        if matches!(event, Event::Action(_)) && (action.is_some() || self.pages.focused != before.1)
        {
            cx.cancel_ime_composition();
            self.address.blur();
            self.sidebar.blur();
            cx.clear_ime_focus();
            cx.schedule_address(&self.address);
        }
        let Some(action) = action else { return };
        match action {
            Cancel => {
                self.cancel_navigation(cx.now(), cx.size());
                self.schedule_details(cx);
            }
            Back => self.control(cx, Control::Back),
            Retry => {
                if let Some(entry) = pane
                    .target_location()
                    .and_then(|loc| pane.reachability().check_location(loc, cx.now()))
                {
                    let seconds = entry.remaining(cx.now()).as_millis().div_ceil(1000);
                    self.page_notice(
                        cx,
                        format!(
                            "This server is temporarily unavailable. Try again in {seconds} s."
                        ),
                    );
                    cx.timer_at("toast", entry.until.min(cx.now() + Duration::from_secs(3)));
                } else if pane.active_read_id().is_none() {
                    self.toast = None;
                    self.control(cx, Control::Refresh);
                }
            }
            Settings | Explorer => {
                if self.opts.measuring() {
                    return;
                }
                let Some(folder) = pane.target_location().and_then(|l| l.as_folder()) else {
                    return;
                };
                let request = if action == Explorer {
                    Recovery::Explorer(folder.clone())
                } else {
                    Recovery::NetworkSettings
                };
                if self.pages.worker.is_pending() {
                    return;
                }
                let send = cx.sender();
                let residency = self.tabs.active;
                match self.pages.start_recovery(
                    &self.state.process.caches.net,
                    &self.places,
                    request,
                    cx.now(),
                    move || {
                        send(Msg::Recovery(residency));
                    },
                ) {
                    Ok(deadline) => {
                        self.toast = None;
                        cx.timer_at(self.lane("recovery"), deadline)
                    }
                    Err(e) => self.page_notice(cx, e.to_string()),
                }
            }
        }
        cx.request_redraw_all();
    }

    fn page_notice(&mut self, cx: &mut impl InputHost, text: String) {
        self.toast = Some(text);
        cx.timer_at("toast", cx.now() + Duration::from_secs(3));
        cx.request_redraw_all();
    }

    pub(super) fn schedule_recovery(&self, cx: &mut impl InputHost) {
        match self.pages.due.filter(|_| self.pages.worker.is_pending()) {
            Some(at) => cx.timer_at(self.lane("recovery"), at),
            None => cx.cancel_timer(self.lane("recovery")),
        }
    }

    pub(super) fn poll_recovery(&mut self, cx: &mut impl InputHost) {
        if let Some(result) = self.pages.recovery_result(cx.now()) {
            self.page_notice(cx, result);
        }
    }
}
