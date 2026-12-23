use super::{FocusState, PopupState, WindowKey, WindowPlacement};
use crate::{
    listing::{Column, Sort},
    location::FolderPath,
    session::{Tab, View},
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant},
};

const KEEP_INACTIVE: Duration = Duration::from_secs(60);

/// Pair with the owning WindowKey when dispatching work across windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TabId(u64);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TabDescriptor {
    #[default]
    Home,
    Folder(Tab),
}

impl TabDescriptor {
    pub fn folder(folder: FolderPath) -> Self {
        Self::Folder(Tab {
            folder,
            view: View::Details,
            sort: Sort {
                column: Column::Name,
                descending: false,
            },
        })
    }
}

/// Native names relative to the folder, never indices into a discarded listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionState {
    pub selected: Arc<[OsString]>,
    pub cursor: Option<OsString>,
    pub anchor: Option<OsString>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScrollState {
    pub top: Option<OsString>,
    pub offset: f32,
    pub vertical: f32,
    pub horizontal: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaneState {
    pub descriptor: TabDescriptor,
    pub selection: SelectionState,
    pub scroll: ScrollState,
    /// A selection survives lost focus, but authorization to open it does not.
    pub activation_blocked: bool,
    /// A live path on a replaced drive must be explicitly reopened.
    pub requires_refresh: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    Foreground,
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum CloseOutcome {
    Stale,
    Closed,
    /// Host should close the window. Keep the final tab available for session capture.
    LastTab,
}

/// Key host runtimes and their callbacks by the whole identity, never TabId alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResidencyId {
    pub window: WindowKey,
    pub tab: TabId,
    generation: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct Listing {
    id: ResidencyId,
    deadline: Option<Instant>,
}

#[must_use = "release old runtimes before installing the requested listing"]
#[derive(Debug, PartialEq, Eq)]
pub struct ListingChanges {
    pub release: Vec<ResidencyId>,
    pub load: Option<(ResidencyId, Tab)>,
}

#[derive(Debug, PartialEq)]
pub struct TabState {
    id: TabId,
    pub panes: Vec<PaneState>,
    pub active_pane: usize,
    listing: Option<Listing>,
    // The live stream owns selection. Copies have no stream, so they must
    // not inherit permission to activate a row from its previous snapshot.
    uncommitted_input: bool,
}

impl TabState {
    fn new(id: TabId, pane: PaneState) -> Self {
        Self {
            id,
            panes: vec![pane],
            active_pane: 0,
            listing: None,
            uncommitted_input: false,
        }
    }

    pub fn id(&self) -> TabId {
        self.id
    }

    pub fn active_pane(&self) -> Option<&PaneState> {
        self.panes.get(self.active_pane)
    }

    pub fn is_resident(&self) -> bool {
        self.listing.is_some()
    }
}

// Only unconfirmed visits need extra session metadata. Live IDs survive
// reorders; closed stack offsets stay stable until popped (including bulk
// closes). Neither identity is serialized.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum VisitSlot {
    Live(TabId),
    Closed(usize),
}

/// One ordered strip per window. Closed entries retain metadata only.
#[derive(Debug, PartialEq)]
pub struct WindowState {
    key: WindowKey,
    last_generation: u64,
    pending_release: Vec<ResidencyId>,
    tabs: Vec<TabState>,
    active: TabId,
    last_id: u64,
    closed_tabs: Vec<PaneState>,
    deferred: BTreeMap<VisitSlot, TabDescriptor>,
    pub focus: FocusState,
    pub popups: PopupState,
    pub placement: WindowPlacement,
}

impl WindowState {
    pub fn new(key: WindowKey) -> Self {
        Self {
            key,
            last_generation: 0,
            pending_release: Vec::new(),
            tabs: vec![TabState::new(TabId(1), PaneState::default())],
            active: TabId(1),
            last_id: 1,
            closed_tabs: Vec::new(),
            deferred: BTreeMap::new(),
            focus: FocusState::default(),
            popups: PopupState::default(),
            placement: WindowPlacement::default(),
        }
    }

    /// Install startup descriptors before creating host listings. An explicit
    /// folder wins focus without ever requesting the saved foreground folder.
    pub fn restore_tabs(
        &mut self,
        saved: impl IntoIterator<Item = TabDescriptor>,
        active_index: usize,
        explicit: Option<FolderPath>,
    ) {
        self.pending_release.extend(
            self.tabs
                .drain(..)
                .filter_map(|tab| tab.listing.map(|l| l.id)),
        );
        self.closed_tabs.clear();
        self.deferred.clear();
        for descriptor in saved {
            self.append(PaneState {
                descriptor,
                ..Default::default()
            });
        }
        self.active = if let Some(folder) = explicit {
            let id = self.append(PaneState {
                descriptor: TabDescriptor::folder(folder),
                ..Default::default()
            });
            self.deferred
                .insert(VisitSlot::Live(id), TabDescriptor::Home);
            id
        } else if self.tabs.is_empty() {
            self.append(PaneState::default())
        } else {
            self.tabs.get(active_index).unwrap_or(&self.tabs[0]).id
        };
    }

    fn append(&mut self, pane: PaneState) -> TabId {
        self.last_id = self.last_id.checked_add(1).expect("tab IDs exhausted");
        let id = TabId(self.last_id);
        self.tabs.push(TabState::new(id, pane));
        id
    }

    pub fn tabs(&self) -> &[TabState] {
        &self.tabs
    }

    /// Capture last good visits, never a failed or disconnected replacement.
    pub fn session_tabs(&self) -> impl Iterator<Item = &TabDescriptor> {
        self.tabs.iter().map(|tab| {
            self.deferred
                .get(&VisitSlot::Live(tab.id))
                .unwrap_or(&tab.panes[tab.active_pane].descriptor)
        })
    }

    /// Before committing interactive but disconnected rows, retain the
    /// original fallback across any number of unconfirmed replacements.
    pub fn defer_active_visit(&mut self) {
        let tab = &self.tabs[self.active_index()];
        self.deferred
            .entry(VisitSlot::Live(tab.id))
            .or_insert_with(|| tab.panes[tab.active_pane].descriptor.clone());
    }

    /// Called only after the active residency has installed Ready rows.
    pub fn confirm_active_visit(&mut self) -> bool {
        self.deferred
            .remove(&VisitSlot::Live(self.active))
            .is_some()
    }

    fn index(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    pub fn active_index(&self) -> usize {
        self.index(self.active)
            .expect("active tab belongs to window")
    }

    pub fn active_tab(&self) -> &TabState {
        &self.tabs[self.active_index()]
    }

    pub fn set_activation_blocked(&mut self, blocked: bool) {
        let index = self.active_index();
        let tab = &mut self.tabs[index];
        tab.panes[tab.active_pane].activation_blocked = blocked;
    }

    pub fn invalidate_active_bookmark(&mut self) {
        let index = self.active_index();
        let tab = &mut self.tabs[index];
        tab.uncommitted_input = true;
        let pane = &mut tab.panes[tab.active_pane];
        pane.selection = SelectionState::default();
        pane.scroll = ScrollState::default();
    }

    /// Hidden replay may finish a selection edit but cannot navigate, grant
    /// activation, or publish into a replacement residency of the same tab.
    pub fn update_hidden_bookmark(&mut self, id: ResidencyId, saved: PaneState) -> bool {
        let Some(index) = self.index(id.tab) else {
            return false;
        };
        let tab = &mut self.tabs[index];
        if tab.id == self.active || tab.listing.as_ref().map(|l| l.id) != Some(id) {
            return false;
        }
        let pane = &mut tab.panes[tab.active_pane];
        if pane.descriptor != saved.descriptor || pane.descriptor == TabDescriptor::Home {
            return false;
        }
        pane.selection = saved.selection;
        pane.scroll = saved.scroll;
        true
    }

    /// Keep the path available for explicit travel, but never apply old
    /// native identities to a new volume, including after Reopen or Duplicate.
    pub fn retire_bookmarks(&mut self, changed: impl Fn(&FolderPath) -> bool) {
        let retire = |pane: &mut PaneState, live| {
            if matches!(&pane.descriptor, TabDescriptor::Folder(tab) if changed(&tab.folder)) {
                pane.selection = SelectionState::default();
                pane.scroll = ScrollState::default();
                pane.activation_blocked = true;
                pane.requires_refresh |= live;
            }
        };
        for pane in self.tabs.iter_mut().flat_map(|tab| &mut tab.panes) {
            retire(pane, true);
        }
        for pane in &mut self.closed_tabs {
            retire(pane, false);
        }
    }

    /// Guard a foreground callback, including after a reload of the same path.
    pub fn is_active_residency(&self, id: ResidencyId) -> bool {
        self.active_tab()
            .listing
            .as_ref()
            .is_some_and(|listing| listing.id == id)
    }

    /// Capture the host's current pane after navigation or before switching.
    /// This guards residency, not separate navigations within the same runtime:
    /// the host must also validate its own navigation generation.
    pub fn commit_active_pane(&mut self, id: ResidencyId, pane: PaneState) -> bool {
        if !self.is_active_residency(id) {
            return false;
        }
        let index = self.active_index();
        let tab = &mut self.tabs[index];
        if pane.descriptor == TabDescriptor::Home {
            self.pending_release.push(id);
            tab.listing = None;
        }
        tab.uncommitted_input = false;
        tab.panes[tab.active_pane] = pane;
        true
    }

    /// Home has no residency to commit against. Start a folder load by intent
    /// only; listing completions must use `commit_active_pane`.
    pub fn open_from_home(&mut self, id: TabId, folder: Tab) -> bool {
        let index = self.active_index();
        let tab = &mut self.tabs[index];
        let pane = &mut tab.panes[tab.active_pane];
        if tab.id != id || pane.descriptor != TabDescriptor::Home {
            return false;
        }
        self.deferred
            .insert(VisitSlot::Live(id), TabDescriptor::Home);
        *pane = PaneState {
            descriptor: TabDescriptor::Folder(folder),
            ..Default::default()
        };
        true
    }

    pub fn open_tab(&mut self, descriptor: TabDescriptor, mode: OpenMode, now: Instant) -> TabId {
        let id = self.append(PaneState {
            descriptor,
            ..Default::default()
        });
        if mode == OpenMode::Foreground {
            self.activate(id, now);
        }
        id
    }

    pub fn activate(&mut self, id: TabId, now: Instant) -> bool {
        let Some(next) = self.index(id) else {
            return false;
        };
        if self.active != id {
            let old = self.active_index();
            if let Some(listing) = &mut self.tabs[old].listing {
                listing.deadline = Some(now + KEEP_INACTIVE);
            }
            self.show(next, now);
        }
        true
    }

    fn show(&mut self, index: usize, now: Instant) {
        // Input may beat a delayed timer. Never cancel an already-due deadline.
        self.expire(now);
        let tab = &mut self.tabs[index];
        self.active = tab.id;
        if let Some(listing) = &mut tab.listing {
            listing.deadline = None;
        }
    }

    pub fn next_tab(&mut self, now: Instant) {
        let next = (self.active_index() + 1) % self.tabs.len();
        self.activate(self.tabs[next].id, now);
    }

    pub fn previous_tab(&mut self, now: Instant) {
        let prev = self
            .active_index()
            .checked_sub(1)
            .unwrap_or(self.tabs.len() - 1);
        self.activate(self.tabs[prev].id, now);
    }

    /// Destination is the final zero-based position.
    pub fn reorder(&mut self, id: TabId, to: usize) -> bool {
        let Some(from) = self.index(id) else {
            return false;
        };
        if to >= self.tabs.len() {
            return false;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        true
    }

    pub fn duplicate(&mut self, id: TabId, now: Instant) -> Option<TabId> {
        let index = self.index(id)?;
        let mut pane = self.tabs[index].active_pane()?.clone();
        pane.activation_blocked |= self.tabs[index].uncommitted_input;
        let copy = self.append(pane);
        if let Some(saved) = self.deferred.get(&VisitSlot::Live(id)).cloned() {
            self.deferred.insert(VisitSlot::Live(copy), saved);
        }
        self.reorder(copy, index + 1);
        self.activate(copy, now);
        Some(copy)
    }

    pub fn close_tab(&mut self, id: TabId, now: Instant) -> CloseOutcome {
        let Some(index) = self.index(id) else {
            return CloseOutcome::Stale;
        };
        if self.tabs.len() == 1 {
            return CloseOutcome::LastTab;
        }
        self.close_range(index..index + 1, now);
        CloseOutcome::Closed
    }

    pub fn close_others(&mut self, id: TabId, now: Instant) {
        if let Some(index) = self.index(id) {
            self.close_range(index + 1..self.tabs.len(), now);
            self.close_range(0..index, now);
        }
    }

    pub fn close_right(&mut self, id: TabId, now: Instant) {
        if let Some(index) = self.index(id) {
            self.close_range(index + 1..self.tabs.len(), now);
        }
    }

    // Close right-to-left so reopening a group visits it in strip order.
    fn close_range(&mut self, range: std::ops::Range<usize>, now: Instant) {
        let start = range.start;
        for mut tab in self.tabs.drain(range).rev() {
            if let Some(listing) = tab.listing {
                self.pending_release.push(listing.id);
            }
            if let Some(saved) = self.deferred.remove(&VisitSlot::Live(tab.id)) {
                self.deferred
                    .insert(VisitSlot::Closed(self.closed_tabs.len()), saved);
            }
            let mut pane = tab.panes.swap_remove(tab.active_pane);
            pane.activation_blocked |= tab.uncommitted_input;
            self.closed_tabs.push(pane);
        }
        if self.index(self.active).is_none() {
            self.show(start.min(self.tabs.len() - 1), now);
        }
    }

    pub fn can_reopen(&self) -> bool {
        !self.closed_tabs.is_empty()
    }

    pub fn reopen(&mut self, now: Instant) -> Option<TabId> {
        let pane = self.closed_tabs.pop()?;
        let id = self.append(pane);
        if let Some(saved) = self
            .deferred
            .remove(&VisitSlot::Closed(self.closed_tabs.len()))
        {
            self.deferred.insert(VisitSlot::Live(id), saved);
        }
        self.activate(id, now);
        Some(id)
    }

    /// After tab actions and on timer delivery, release all returned runtimes
    /// before starting the optional active load. Reschedule `next_eviction`.
    pub fn take_listing_changes(&mut self, now: Instant) -> ListingChanges {
        self.expire(now);
        ListingChanges {
            release: std::mem::take(&mut self.pending_release),
            load: self.take_active_load(),
        }
    }

    fn take_active_load(&mut self) -> Option<(ResidencyId, Tab)> {
        let index = self.active_index();
        let tab = &mut self.tabs[index];
        if tab.is_resident() {
            return None;
        }
        let TabDescriptor::Folder(folder) = &tab.active_pane()?.descriptor else {
            return None;
        };
        self.last_generation = self
            .last_generation
            .checked_add(1)
            .expect("listing generations exhausted");
        let id = ResidencyId {
            window: self.key,
            tab: tab.id,
            generation: self.last_generation,
        };
        let request = (id, folder.clone());
        tab.listing = Some(Listing { id, deadline: None });
        Some(request)
    }

    pub fn next_eviction(&self) -> Option<Instant> {
        self.tabs
            .iter()
            .filter_map(|tab| tab.listing.as_ref()?.deadline)
            .min()
    }

    /// Give an expiring snapshot one more tick to finish a selection remap.
    /// No effect on a new residency, active listing or unexpired deadline.
    pub fn defer_eviction(&mut self, id: ResidencyId, now: Instant, retry: Instant) {
        if let Some(index) = self.index(id.tab)
            && let Some(listing) = &mut self.tabs[index].listing
            && listing.id == id
            && listing.deadline.is_some_and(|at| at <= now)
        {
            listing.deadline = Some(retry);
        }
    }

    fn expire(&mut self, now: Instant) {
        for tab in &mut self.tabs {
            if let Some(listing) = tab
                .listing
                .take_if(|l| l.deadline.is_some_and(|d| now >= d))
            {
                self.pending_release.push(listing.id);
            }
        }
    }
}

#[cfg(test)]
mod tests;
