//! The foreground runtime lives in MdfileApp's input/paint slots. Hidden
//! residents are never polled. A fresh poll on activation drains missed wakes.
use super::*;
use mdfile_core::{
    location::{FolderPath, PathRoot},
    session::Tab,
    sidebar::DriveUpdate,
    state::{
        CloseOutcome, OpenMode, PaneId, PaneState, ResidencyId, TabDescriptor, TabId, WindowState,
    },
};
use std::collections::BTreeMap;

#[allow(dead_code)] // Mouse/menu commands are consumed by the title strip.
pub(super) enum TabCommand {
    New,
    Background(FolderPath),
    Next,
    Previous,
    Activate(TabId),
    Close(TabId),
    Reopen,
    Reorder(TabId, usize),
    Duplicate(TabId),
    CloseOthers(TabId),
    CloseRight(TabId),
}

struct Resident {
    publish_edits: bool,
    pane: RealPaneListing,
    address: FolderPath,
    history: History,
    details: Details,
    pages: pages::Pages,
    reveal: Option<(Generation, u64)>,
    select: Option<String>,
    parent: bool,
    restore: Option<Generation>,
    restart: Option<Travel>,
    /// The window turned hidden items on or off while this tab was away.
    hidden_changed: bool,
}

// There is no history commit while parked, so the index remains stable.
struct Travel {
    dest: Destination,
    index: Option<usize>,
    parent: bool,
    restore: bool,
    streamed: Option<crate::details::Bookmark>,
    scroll: Option<crate::details::SavedScroll>,
    retired: bool,
}

impl Travel {
    fn hidden_changed(&mut self, show: bool) {
        if let Some(target) = &mut self.dest.select {
            target.hidden = show;
        }
        if let Some(saved) = &mut self.streamed {
            saved.show_hidden = show;
        }
    }

    fn retired(folder: FolderPath, index: Option<usize>) -> Self {
        Self {
            dest: Destination {
                folder,
                select: None,
            },
            index,
            parent: false,
            restore: false,
            streamed: None,
            scroll: None,
            retired: true,
        }
    }
}

struct Cold {
    address: FolderPath,
    index: Option<usize>,
    history: History,
    details: Details,
    restart: Option<Travel>,
}

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) active: Option<ResidencyId>,
    pub(super) awaiting_paint: bool,
    parked: BTreeMap<ResidencyId, Resident>,
    // Keep the bookmark budget and FIFO with their history, never a listing.
    cold: BTreeMap<PaneId, Cold>,
    pub(super) restore: Option<Generation>,
    pub(super) file_pending: bool,
    pub(super) file_cancelled: bool,
    discard_ime: bool,
}

impl Runtime {
    /// Late text of a cancelled composition is dropped.
    pub(super) fn abandon_composition(&mut self, composing: bool) {
        self.discard_ime |= composing;
    }

    #[cfg(test)]
    pub(super) fn has_hidden_read(&self) -> bool {
        self.parked
            .values()
            .any(|r| r.pane.active_read_id().is_some())
    }

    #[cfg(test)]
    pub(super) fn has_hidden_tree(&self) -> bool {
        self.parked
            .values()
            .any(|r| r.details.holds_tree_rows_for_test())
    }

    #[cfg(test)]
    pub(super) fn has_hidden_worker(&self) -> bool {
        self.parked.values().any(|r| r.details.has_worker())
            || self.cold.values().any(|r| r.details.has_worker())
    }

    pub(super) fn retire(&mut self, update: &DriveUpdate, now: Instant) {
        let changed = |f: &FolderPath| matches!(f.root(), PathRoot::Drive(c) if update.changed(*c));
        let retire = |request: &mut Option<Travel>, address: &FolderPath, index| {
            if let Some(t) = request {
                if changed(&t.dest.folder) {
                    *t = Travel::retired(t.dest.folder.clone(), t.index);
                }
            } else if changed(address) {
                *request = Some(Travel::retired(address.clone(), index));
            }
        };
        for cold in self.cold.values_mut() {
            retire(&mut cold.restart, &cold.address, cold.index);
            cold.history.retire(&changed);
        }
        for r in self.parked.values_mut() {
            retire(
                &mut r.restart,
                &r.address,
                r.history.target_index(&r.address),
            );
            r.history.retire(&changed);
            let displayed = r
                .pane
                .content_location()
                .is_some_and(|l| update.replaced(l));
            // An arrival may restart an active share. Hidden panes must not
            // start network reads; present a retired target until explicit F5.
            let retired = r
                .pane
                .target_location()
                .and_then(|l| l.as_folder())
                .and_then(|folder| match folder.root() {
                    PathRoot::Drive(c) if update.arrived(*c) => DriveUpdate::disconnected(*c),
                    _ => None,
                });
            let target = r
                .pane
                .drives_changed(retired.as_ref().unwrap_or(update), now);
            if target {
                r.history
                    .replaced_target(&r.pane, r.details.input_revision());
            }
            if target || displayed || changed(&r.address) {
                r.pages.retire();
                r.publish_edits = false;
                r.details.navigation();
                r.select = None;
                r.reveal = None;
                r.restore = None;
            }
        }
    }
}

impl MdfileApp {
    pub(super) fn window(&self) -> &WindowState {
        self.state.window(self.window_key).expect("live window")
    }

    pub(super) fn window_mut(&mut self) -> &mut WindowState {
        self.state.window_mut(self.window_key).expect("live window")
    }

    pub(super) fn selected_place(&self) -> Option<sidebar::Target> {
        if self.home() {
            None
        } else {
            self.places.selected(self.address.base())
        }
    }

    pub(super) fn home(&self) -> bool {
        self.post_first_frame_started && self.pane.is_none()
    }

    pub(super) fn bind_initial_pane(&mut self, dest: &Destination, now: Instant) {
        let Some(pane) = &self.pane else { return };
        if self.tabs.active.is_some() {
            return;
        }
        let tab = Tab {
            folder: dest.folder.clone(),
            view: self.details.view(),
            sort: pane.sort(),
        };
        let window = self.window_mut();
        window.open_from_home(window.active_tab().id(), tab);
        let (id, _) = window
            .take_listing_changes(now)
            .load
            .expect("startup listing");
        self.tabs.active = Some(id);
    }

    pub(super) fn load_from_home(&mut self, cx: &impl InputHost, dest: &Destination, now: Instant) {
        let TabDescriptor::Folder(tab) = TabDescriptor::folder(dest.folder.clone()) else {
            unreachable!()
        };
        self.settle_hidden(now);
        let window = self.window_mut();
        window.open_from_home(window.active_tab().id(), tab);
        let changes = window.take_listing_changes(now);
        self.release_tabs(changes.release);
        let (id, tab) = changes.load.expect("Home to folder");
        self.install_pane(cx, id, &tab, now);
    }

    pub(super) fn install_pane(
        &mut self,
        cx: &impl InputHost,
        id: ResidencyId,
        tab: &Tab,
        now: Instant,
    ) {
        self.session.trace_listing(tab);
        self.details.set_view(tab.view);
        let send = cx.sender();
        let mut pane = real_pane_listing(&self.state.process.caches.net, move || {
            send(Msg::Resident(id))
        });
        pane.set_batch_options(pane.batch_options().with_max_entries(4096));
        pane.set_sort(tab.sort, now);
        self.tabs.active = Some(id);
        self.pane = Some(pane);
    }

    pub(super) fn commit_tab(&mut self, bookmark: bool) {
        let (Some(id), Some(pane)) = (self.tabs.active, &self.pane) else {
            return;
        };
        let (PanePhase::Ready { location } | PanePhase::Disconnected { location, .. }) =
            pane.phase()
        else {
            // Tab commands snapshot the core before hide_tab can pack names.
            // A copy may use the committed folder but not its obsolete cursor.
            if self.history.has_streamed()
                || self
                    .history
                    .selection_superseded(self.details.input_revision())
                || self.details.queued_edits()
            {
                self.window_mut().invalidate_active_bookmark();
            }
            return;
        };
        let (Some(folder), Some(view)) = (location.as_folder(), pane.displayed_view()) else {
            return;
        };
        let window = self.state.window_mut(self.window_key).unwrap();
        if !window.is_active_residency(id) {
            return;
        }
        // Selection resolution can reveal a target or restore a bookmark.
        // The wheel owns only the viewport, so apply its anchor afterwards.
        if !bookmark
            && self.hidden_reveal.is_none()
            && let Some(scroll) = self.details.stream_scroll.take()
        {
            self.details.restore_scroll(pane, scroll);
        }
        let active = window.active_tab().active_pane().unwrap();
        let TabDescriptor::Folder(previous) = &active.descriptor else {
            return;
        };
        let ready = matches!(pane.phase(), PanePhase::Ready { .. });
        let changed = previous.folder != *folder
            || previous.sort != view.sort
            || previous.view != self.details.view();
        if (!bookmark || self.details.pending()) && !changed && !active.requires_refresh {
            if ready {
                self.session.ready(window, false);
            }
            return;
        }
        if !ready && changed {
            window.defer_active_visit();
        }
        let tab = Tab {
            folder: folder.clone(),
            sort: view.sort,
            view: self.details.view(),
        };
        let mut state = if bookmark && !self.details.pending() {
            self.details.tab_state(pane, tab)
        } else {
            PaneState {
                descriptor: TabDescriptor::Folder(tab),
                ..Default::default()
            }
        };
        state.activation_blocked = self.details_disarmed;
        self.window_mut().commit_active_pane(id, state);
        if ready {
            self.session
                .ready(self.state.window_mut(self.window_key).unwrap(), changed);
        }
    }

    pub(super) fn restore_tab_bookmark(&mut self) {
        let Some(pane) = &self.pane else { return };
        if self.tabs.restore.take() == Some(pane.generation())
            && let Some(saved) = self
                .state
                .window(self.window_key)
                .unwrap()
                .active_tab()
                .active_pane()
            && matches!(&saved.descriptor, TabDescriptor::Folder(tab) if pane.content_location().and_then(|l| l.as_folder()) == Some(&tab.folder))
        {
            self.details.restore_tab(pane, saved);
        }
    }

    pub(super) fn tab_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if self.tabs.awaiting_paint {
            match event {
                Event::Press { .. } => {
                    // The user may be trying to replace the selection. A
                    // later paint is not consent to open the old one.
                    self.details_disarmed = true;
                    return true;
                }
                Event::Release { .. } | Event::Wheel { .. } => return true,
                #[cfg(feature = "a11y")]
                Event::Action(_) => return true,
                _ => {}
            }
        }
        if self.tabs.discard_ime {
            match event {
                Event::Preedit(_) => return true,
                Event::Text(_) | Event::ImeDisabled => {
                    self.tabs.discard_ime = false;
                    return true;
                }
                Event::ImeEnabled => self.tabs.discard_ime = false,
                _ => {}
            }
        }
        let Event::Key(k) = event else { return false };
        if !k.mods.ctrl || k.mods.control || k.mods.alt {
            return false;
        }
        let Some(name) = &k.name else { return false };
        if self.history_menu.is_some() || self.address.modal_popup() {
            return false;
        }
        let cmd = match (name, k.mods.shift) {
            (KeyName::Char('t'), false) => TabCommand::New,
            (KeyName::Char('t'), true) => TabCommand::Reopen,
            (KeyName::Tab, false) => TabCommand::Next,
            (KeyName::Tab, true) => TabCommand::Previous,
            (KeyName::Char('w'), false) => TabCommand::Close(self.window().active_tab().id()),
            (KeyName::Enter, false) if self.region() != Region::Address => {
                if self.region() != Region::Rows
                    || self.history_menu.is_some()
                    || self.page_blocks_details()
                    || self.details_disarmed
                    || self.pressed.held().is_some()
                    || self.sidebar.captures_pointer()
                    || self.queued_visit.is_some()
                    || self.hidden_reveal.is_some()
                {
                    return true;
                }
                let Some(folder) = self
                    .pane
                    .as_ref()
                    .and_then(|p| self.details.background_folder(p))
                else {
                    return true;
                };
                TabCommand::Background(folder)
            }
            _ => return false,
        };
        if cx.focused() && !k.repeat {
            self.tab_command(cx, cmd);
        }
        true
    }

    pub(super) fn tab_command(&mut self, cx: &mut impl InputHost, cmd: TabCommand) {
        let old = self.window().active_tab().id();
        let now = cx.now();
        // activate/close may expire a listing before the timer is delivered.
        self.settle_hidden(now);
        self.commit_for_departure();
        self.on_other(Self::commit_for_departure);
        let window = self.window_mut();
        match cmd {
            TabCommand::New => {
                window.open_tab(TabDescriptor::Home, OpenMode::Foreground, now);
            }
            TabCommand::Background(folder) => {
                window.open_tab(TabDescriptor::folder(folder), OpenMode::Background, now);
            }
            TabCommand::Next => window.next_tab(now),
            TabCommand::Previous => window.previous_tab(now),
            TabCommand::Activate(id) => {
                window.activate(id, now);
            }
            TabCommand::Close(id) => {
                if window.close_tab(id, now) == CloseOutcome::LastTab {
                    self.cancel_launches();
                    cx.timer_at("close", now);
                    return;
                }
            }
            TabCommand::Reopen => {
                window.reopen(now);
            }
            TabCommand::Reorder(id, index) => {
                window.reorder(id, index);
            }
            TabCommand::Duplicate(id) => {
                window.duplicate(id, now);
            }
            TabCommand::CloseOthers(id) => window.close_others(id, now),
            TabCommand::CloseRight(id) => window.close_right(id, now),
        }
        let changed = old != window.active_tab().id();
        self.session
            .capture(self.state.window(self.window_key).unwrap());
        if changed {
            self.hide_tab(cx);
        }
        self.sync_tabs(cx, now, changed);
        cx.request_redraw_all();
    }

    fn commit_for_departure(&mut self) {
        self.commit_tab(true);
        let blocked = self.details_disarmed || self.details.blocks_listing();
        self.window_mut().set_activation_blocked(blocked);
    }

    fn hide_tab(&mut self, cx: &mut impl InputHost) {
        self.tabs.awaiting_paint = true;
        self.finish_initial_paint(cx);
        self.release_press(cx);
        for timer in ["details", "listing", "recovery", "toast", "page-status"] {
            cx.cancel_timer(timer);
        }
        let composing = self.details.composing() || self.address.composing();
        self.tabs.abandon_composition(composing);
        cx.cancel_ime_composition();
        cx.clear_ime_focus();
        self.sidebar.blur();
        self.address.blur();
        cx.schedule_address(&self.address);
        self.history_menu = None;
        self.toast = None;
        self.hover = None;
        if self.tabs.file_pending {
            self.files.close();
            self.tabs.file_cancelled = true;
        }
        self.park_pane(cx);
        self.park_other(cx);
    }

    /// Put this pane away with its tab. The core may already be on another tab.
    pub(super) fn park_pane(&mut self, cx: &mut impl InputHost) {
        let queued = self.queued_visit.take();
        self.details_disarmed = false;
        self.session.retire_visit();
        self.pages.switch_tab();
        self.stop_tree(cx);
        self.thumbs.retire();
        self.details.suspend();
        if let (Some(id), Some(mut pane)) = (self.tabs.active.take(), self.pane.take()) {
            let address = self.address.base().as_folder().unwrap().clone();
            let generation = pane.generation();
            let retired = matches!(pane.phase(), PanePhase::Failed(e)
                if e.kind == mdfile_core::listing::ListingErrorKind::DriveChanged);
            let superseded = self
                .history
                .selection_superseded(self.details.input_revision())
                || self.details.queued_edits();
            let rows = pane.suspend_with_rows(cx.now());
            let loading = rows.is_some();
            let restart = if let Some((dest, visit)) = queued {
                Some(Travel {
                    index: visit.and_then(|id| self.history.index_of(id)),
                    dest,
                    parent: false,
                    restore: false,
                    streamed: None,
                    scroll: None,
                    retired: false,
                })
            } else if retired {
                Some(Travel::retired(
                    address.clone(),
                    self.history.pending_index(),
                ))
            } else if let Some(rows) = rows {
                let streamed = if superseded {
                    Some(self.details.depart_stream(rows, pane.show_hidden()))
                } else {
                    self.history.take_streamed()
                };
                if streamed.is_some() {
                    self.select_name = None;
                    self.select_parent_entry = false;
                    self.tabs.restore = None;
                }
                Some(Travel {
                    dest: Destination {
                        folder: address.clone(),
                        select: self.select_name.take().map(|name| {
                            mdfile_core::completion::FileTarget {
                                name,
                                hidden: pane.show_hidden(),
                            }
                        }),
                    },
                    index: self.history.pending_index(),
                    parent: self.select_parent_entry,
                    restore: self.tabs.restore == Some(generation),
                    streamed,
                    scroll: self.details.stream_scroll.take(),
                    retired: false,
                })
            } else {
                None
            };
            if loading {
                // No committed rows under a cancelled stream. The history
                // already owns the bookmark of the folder we departed.
                self.details.navigation();
            }
            self.tabs.parked.insert(
                id,
                Resident {
                    publish_edits: self.details.blocks_listing(),
                    pane,
                    address,
                    restart,
                    history: std::mem::take(&mut self.history),
                    details: self.details.exchange_tab(Details::new(self.skin)),
                    pages: std::mem::take(&mut self.pages),
                    reveal: self.hidden_reveal.take(),
                    select: self.select_name.take(),
                    parent: std::mem::take(&mut self.select_parent_entry),
                    restore: self.tabs.restore.take(),
                    hidden_changed: false,
                },
            );
        }
        self.listing_wake = Default::default();
    }

    /// Tabs in the background take the new setting when they come back.
    pub(super) fn hidden_changed_in_other_tabs(&mut self, show: bool) {
        for r in self.tabs.parked.values_mut() {
            r.hidden_changed = true;
            r.history.forget_hidden(show);
            if r.reveal.take().is_some() {
                r.select = None;
            }
            r.parent &= show;
            if let Some(travel) = &mut r.restart {
                travel.hidden_changed(show);
            }
        }
        for cold in self.tabs.cold.values_mut() {
            cold.history.forget_hidden(show);
            if let Some(travel) = &mut cold.restart {
                travel.hidden_changed(show);
            }
        }
    }

    fn settle_hidden(&mut self, now: Instant) -> bool {
        let mut busy = false;
        let window = self.state.window_mut(self.window_key).unwrap();
        for (&id, r) in &mut self.tabs.parked {
            if !r.details.settle_hidden(&mut r.pane, now) {
                busy = true;
                window.defer_eviction(id, now, now + mdshared_ui::dnd::FRAME);
            } else {
                if std::mem::take(&mut r.publish_edits)
                    && let Some(folder) = r.pane.content_location().and_then(|l| l.as_folder())
                    && let Some(view) = r.pane.displayed_view()
                {
                    let tab = Tab {
                        folder: folder.clone(),
                        sort: view.sort,
                        view: r.details.view(),
                    };
                    window.update_hidden_bookmark(id, r.details.tab_state(&r.pane, tab));
                }
                r.details.release_worker();
            }
        }
        for cold in self.tabs.cold.values_mut() {
            busy |= !cold.details.release_worker();
        }
        busy
    }

    fn release_tabs(&mut self, ids: Vec<ResidencyId>) {
        let window = self.state.window(self.window_key).unwrap();
        let live = |id| window.tabs().iter().any(|tab| tab.holds_pane(id));
        self.tabs.cold.retain(|id, _| live(*id));
        for id in ids {
            if let Some(mut r) = self.tabs.parked.remove(&id)
                && live(id.pane)
            {
                r.history.depart(&r.pane, &mut r.details);
                let index = r.history.target_index(&r.address);
                r.history.clear_request();
                r.details.navigation();
                self.tabs.cold.insert(
                    id.pane,
                    Cold {
                        index,
                        address: r.address,
                        history: r.history,
                        details: r.details,
                        restart: r.restart,
                    },
                );
            }
        }
    }

    pub(super) fn sync_tabs(&mut self, cx: &mut impl InputHost, now: Instant, changed: bool) {
        let busy = self.settle_hidden(now);
        let released = self.show_pane(cx, now, changed);
        self.sync_split(cx, now);
        let retry = (busy || released).then_some(now + mdshared_ui::dnd::FRAME);
        if let Some(at) = self.window().next_eviction().into_iter().chain(retry).min() {
            cx.timer_at("tab-eviction", at);
        } else {
            cx.cancel_timer("tab-eviction");
        }
    }

    /// Give the current pane its listing: a new one, or the one it had when it was put away.
    /// Returns whether older ones were let go.
    pub(super) fn show_pane(
        &mut self,
        cx: &mut impl InputHost,
        now: Instant,
        changed: bool,
    ) -> bool {
        let changes = self.window_mut().take_listing_changes(now);
        let released = !changes.release.is_empty();
        self.release_tabs(changes.release);
        if let Some((id, tab)) = changes.load {
            // A retired visit has lost its rollback rights. In particular,
            // don't fall back to the core copy of its old selection.
            let mut restore = true;
            let restart = self
                .tabs
                .cold
                .remove(&id.pane)
                .and_then(|cold| {
                    restore = cold.history.origin().is_some();
                    self.history = cold.history;
                    self.details.exchange_tab(cold.details);
                    cold.restart
                })
                .or_else(|| {
                    // An evicted failure can have a different address from the
                    // committed descriptor. Check the path we're about to load,
                    // just as for a never-activated background tab.
                    self.window()
                        .active_tab()
                        .active_pane()
                        .filter(|p| p.requires_refresh)
                        .map(|_| {
                            Travel::retired(
                                tab.folder.clone(),
                                self.history.target_index(&tab.folder),
                            )
                        })
                });
            self.install_pane(cx, id, &tab, now);
            let index = self
                .history
                .origin()
                .filter(|&i| self.history.destination(i).folder == tab.folder);
            self.pages.switch_tab();
            self.resume_travel(
                cx,
                restart.unwrap_or(Travel {
                    dest: Destination {
                        folder: tab.folder,
                        select: None,
                    },
                    index,
                    parent: false,
                    restore,
                    streamed: None,
                    scroll: None,
                    retired: false,
                }),
                now,
            );
        } else if changed {
            let id = self
                .tabs
                .parked
                .keys()
                .find(|&&id| self.window().is_active_residency(id))
                .copied();
            if let Some(id) = id {
                let r = self.tabs.parked.remove(&id).unwrap();
                self.tabs.active = Some(id);
                self.tabs.restore = r.restore;
                self.address.show(r.address);
                self.history = r.history;
                self.details.exchange_tab(r.details);
                self.pages = r.pages;
                self.hidden_reveal = r.reveal;
                self.select_name = r.select;
                self.select_parent_entry = r.parent;
                self.pane = Some(r.pane);
                if (r.hidden_changed || self.show_hidden)
                    && let Some(pane) = &mut self.pane
                {
                    pane.set_show_hidden(self.show_hidden, now);
                }
                if let Some(travel) = r.restart {
                    self.resume_travel(cx, travel, now);
                } else {
                    let pane = self.pane.as_mut().unwrap();
                    self.session.installed(pane, true);
                    pane.recover_remote(now);
                    self.pages.observe_transition(pane, &mut self.details);
                    self.history.retry(pane, self.details.input_revision());
                    self.layout_content(cx.size());
                    self.schedule_details(cx);
                    self.poll_listing(cx);
                }
            } else {
                self.address.show_home();
            }
        }
        if changed {
            self.details_disarmed = self
                .window()
                .active_tab()
                .active_pane()
                .is_some_and(|pane| pane.activation_blocked);
        }
        released
    }

    fn resume_travel(&mut self, cx: &mut impl InputHost, travel: Travel, now: Instant) {
        if travel.retired {
            self.address.show(travel.dest.folder.clone());
            let pane = self.pane.as_mut().unwrap();
            pane.show_retired(travel.dest.folder.clone().into());
            pane.set_show_hidden(self.show_hidden, now);
            self.details.navigation();
            self.pages.observe_transition(pane, &mut self.details);
            self.history.request(
                pane,
                travel.index,
                travel.dest.folder,
                self.details.input_revision(),
            );
            self.schedule_listing(cx);
            return;
        }
        if let Some(saved) = travel.streamed {
            self.history.resume_streamed(saved);
        }
        self.prepare_visit(cx, travel.dest, travel.index, now);
        self.details.stream_scroll = travel.scroll;
        self.select_parent_entry |= travel.parent;
        self.tabs.restore = travel
            .restore
            .then(|| self.pane.as_ref().unwrap().generation());
    }
}
