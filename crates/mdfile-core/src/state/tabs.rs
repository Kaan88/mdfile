use super::{FocusState, PopupState, WindowKey, WindowPlacement};
use crate::{
    listing::{Column, Sort},
    location::FolderPath,
    session::{SavedSplit, Tab, View},
};
use std::{
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant},
};

const KEEP_INACTIVE: Duration = Duration::from_secs(60);

/// Pair with the owning WindowKey when dispatching work across windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TabId(u64);

/// One of the one or two panes of a tab. Never used twice in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PaneId(u64);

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
    pub pane: PaneId,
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

/// The left pane's share of a split tab, in thousandths.
pub const EVEN_SPLIT: u16 = 500;

/// What a pane has besides its [`PaneState`], in the same order.
#[derive(Debug, PartialEq)]
struct Slot {
    id: PaneId,
    listing: Option<Listing>,
    // The live stream owns selection. Copies have no stream, so they must
    // not inherit permission to activate a row from its previous snapshot.
    uncommitted_input: bool,
    /// The last good visit, while the current one is unconfirmed. Only the
    /// session needs it.
    deferred: Option<TabDescriptor>,
}

#[derive(Debug, PartialEq)]
pub struct TabState {
    id: TabId,
    /// One, or two while split: left, then right.
    pub panes: Vec<PaneState>,
    /// The pane that `active_*` calls mean. See [`WindowState::visit_other_pane`].
    pub active_pane: usize,
    slots: Vec<Slot>,
    ratio: u16,
    /// Where the closed pane was, and what it showed. Splitting again brings it back.
    closed_pane: Option<(usize, PaneState)>,
}

impl TabState {
    pub fn id(&self) -> TabId {
        self.id
    }

    pub fn active_pane(&self) -> Option<&PaneState> {
        self.panes.get(self.active_pane)
    }

    pub fn is_split(&self) -> bool {
        self.panes.len() == 2
    }

    pub fn pane_id(&self) -> PaneId {
        self.slot().id
    }

    pub fn holds_pane(&self, id: PaneId) -> bool {
        self.slots.iter().any(|slot| slot.id == id)
    }

    pub fn split_ratio(&self) -> u16 {
        self.ratio
    }

    pub fn is_resident(&self) -> bool {
        self.slot().listing.is_some()
    }

    fn slot(&self) -> &Slot {
        &self.slots[self.active_pane]
    }

    fn slot_mut(&mut self) -> &mut Slot {
        &mut self.slots[self.active_pane]
    }

    fn position(&self, id: ResidencyId) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.listing.as_ref().map(|l| l.id) == Some(id))
    }

    /// Panes for a tab or a closed entry that does not share this one's rows.
    fn copy(&self) -> SavedPanes {
        let panes = self.panes.iter().zip(&self.slots);
        SavedPanes {
            panes: panes
                .map(|(pane, slot)| {
                    let mut pane = pane.clone();
                    pane.activation_blocked |= slot.uncommitted_input;
                    (pane, slot.deferred.clone())
                })
                .collect(),
            active: self.active_pane,
            ratio: self.ratio,
            closed: self.closed_pane.clone(),
        }
    }

    fn saved(&self, pane: usize) -> &TabDescriptor {
        self.slots[pane]
            .deferred
            .as_ref()
            .unwrap_or(&self.panes[pane].descriptor)
    }
}

/// A tab's panes without their listings, each with its last good visit.
#[derive(Debug, PartialEq)]
struct SavedPanes {
    panes: Vec<(PaneState, Option<TabDescriptor>)>,
    active: usize,
    ratio: u16,
    closed: Option<(usize, PaneState)>,
}

impl From<PaneState> for SavedPanes {
    fn from(pane: PaneState) -> Self {
        Self {
            panes: vec![(pane, None)],
            active: 0,
            ratio: EVEN_SPLIT,
            closed: None,
        }
    }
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
    last_pane: u64,
    /// While the host works on the pane without the focus. Never seen by a session.
    visiting: bool,
    closed_tabs: Vec<SavedPanes>,
    pub focus: FocusState,
    pub popups: PopupState,
    pub placement: WindowPlacement,
}

impl WindowState {
    pub fn new(key: WindowKey) -> Self {
        let mut window = Self {
            key,
            last_generation: 0,
            pending_release: Vec::new(),
            tabs: Vec::new(),
            active: TabId(1),
            last_id: 0,
            last_pane: 0,
            visiting: false,
            closed_tabs: Vec::new(),
            focus: FocusState::default(),
            popups: PopupState::default(),
            placement: WindowPlacement::default(),
        };
        window.append(PaneState::default());
        window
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
                .flat_map(|tab| tab.slots)
                .filter_map(|slot| slot.listing.map(|l| l.id)),
        );
        self.closed_tabs.clear();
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
            let tab = self.tabs.last_mut().expect("just added");
            tab.slot_mut().deferred = Some(TabDescriptor::Home);
            id
        } else if self.tabs.is_empty() {
            self.append(PaneState::default())
        } else {
            self.tabs.get(active_index).unwrap_or(&self.tabs[0]).id
        };
    }

    fn slot(&mut self, deferred: Option<TabDescriptor>) -> Slot {
        self.last_pane = self.last_pane.checked_add(1).expect("pane IDs exhausted");
        Slot {
            id: PaneId(self.last_pane),
            listing: None,
            uncommitted_input: false,
            deferred,
        }
    }

    fn append(&mut self, panes: impl Into<SavedPanes>) -> TabId {
        self.last_id = self.last_id.checked_add(1).expect("tab IDs exhausted");
        let id = TabId(self.last_id);
        let saved = panes.into();
        let (panes, deferred): (Vec<_>, Vec<_>) = saved.panes.into_iter().unzip();
        let slots = deferred.into_iter().map(|d| self.slot(d)).collect();
        self.tabs.push(TabState {
            id,
            panes,
            active_pane: saved.active,
            slots,
            ratio: saved.ratio,
            closed_pane: saved.closed,
        });
        id
    }

    pub fn tabs(&self) -> &[TabState] {
        &self.tabs
    }

    /// The pane with the focus, also while the host visits the other one.
    fn focused_pane(&self, tab: &TabState) -> usize {
        if self.visiting && tab.id == self.active {
            1 - tab.active_pane
        } else {
            tab.active_pane
        }
    }

    /// Capture last good visits, never a failed or disconnected replacement.
    /// Of a split tab, the pane with the focus.
    pub fn session_tabs(&self) -> impl Iterator<Item = &TabDescriptor> {
        self.tabs
            .iter()
            .map(|tab| tab.saved(self.focused_pane(tab)))
    }

    /// The other half of every split tab, by the tab's position.
    pub fn session_splits(&self) -> impl Iterator<Item = (usize, SavedSplit)> {
        self.tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.is_split())
            .map(|(index, tab)| {
                let focused = self.focused_pane(tab);
                let split = SavedSplit {
                    other: tab.saved(1 - focused).clone(),
                    active_right: focused == 1,
                    ratio: tab.ratio,
                };
                (index, split)
            })
    }

    /// Give a restored tab its other half. Its folder is not read before the tab shows.
    pub fn restore_split(&mut self, index: usize, split: SavedSplit) {
        if self.tabs.get(index).is_none_or(TabState::is_split) {
            return;
        }
        let slot = self.slot(None);
        let tab = &mut self.tabs[index];
        let at = usize::from(!split.active_right);
        let pane = PaneState {
            descriptor: split.other,
            ..Default::default()
        };
        tab.panes.insert(at, pane);
        tab.slots.insert(at, slot);
        tab.active_pane = 1 - at;
        tab.ratio = split.ratio;
    }

    fn active_tab_mut(&mut self) -> &mut TabState {
        let index = self.active_index();
        &mut self.tabs[index]
    }

    /// Divide the active tab. The new pane has the folder it last had in this tab, or this
    /// pane's own, and takes the focus: the next thing to do is to choose where it goes.
    pub fn split(&mut self) -> bool {
        if self.active_tab().is_split() {
            return false;
        }
        let slot = self.slot(None);
        let tab = self.active_tab_mut();
        let (at, pane) = tab.closed_pane.take().unwrap_or_else(|| {
            let descriptor = tab.panes[0].descriptor.clone();
            let pane = PaneState {
                descriptor,
                ..Default::default()
            };
            (1, pane)
        });
        tab.panes.insert(at, pane);
        tab.slots.insert(at, slot);
        tab.active_pane = at;
        true
    }

    /// End the split by closing the pane without the focus, or this one.
    pub fn unsplit(&mut self, close_focused: bool) -> bool {
        debug_assert!(!self.visiting);
        let tab = self.active_tab_mut();
        if !tab.is_split() {
            return false;
        }
        let at = if close_focused {
            tab.active_pane
        } else {
            1 - tab.active_pane
        };
        let mut pane = tab.panes.remove(at);
        let slot = tab.slots.remove(at);
        tab.active_pane = 0;
        pane.activation_blocked |= slot.uncommitted_input;
        tab.closed_pane = Some((at, pane));
        self.pending_release.extend(slot.listing.map(|l| l.id));
        true
    }

    pub fn focus_other_pane(&mut self) -> bool {
        debug_assert!(!self.visiting);
        let tab = self.active_tab_mut();
        if tab.is_split() {
            tab.active_pane = 1 - tab.active_pane;
        }
        tab.is_split()
    }

    /// The panes change places. The focus stays with its folder.
    pub fn swap_panes(&mut self) -> bool {
        debug_assert!(!self.visiting);
        let tab = self.active_tab_mut();
        if tab.is_split() {
            tab.panes.swap(0, 1);
            tab.slots.swap(0, 1);
            tab.active_pane = 1 - tab.active_pane;
        }
        tab.is_split()
    }

    pub fn set_split_ratio(&mut self, ratio: u16) {
        self.active_tab_mut().ratio = ratio.min(1000);
    }

    /// Turn every `active_*` call to the pane without the focus, or back again. The host does
    /// so for the length of one call, to give that pane its results. It is not a focus change.
    pub fn visit_other_pane(&mut self) -> bool {
        let tab = self.active_tab_mut();
        if !tab.is_split() {
            return false;
        }
        tab.active_pane = 1 - tab.active_pane;
        self.visiting = !self.visiting;
        true
    }

    /// Before committing interactive but disconnected rows, retain the
    /// original fallback across any number of unconfirmed replacements.
    pub fn defer_active_visit(&mut self) {
        let tab = self.active_tab_mut();
        let current = &tab.panes[tab.active_pane].descriptor;
        tab.slots[tab.active_pane]
            .deferred
            .get_or_insert_with(|| current.clone());
    }

    /// Called only after the active residency has installed Ready rows.
    pub fn confirm_active_visit(&mut self) -> bool {
        self.active_tab_mut().slot_mut().deferred.take().is_some()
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
        let tab = self.active_tab_mut();
        tab.panes[tab.active_pane].activation_blocked = blocked;
    }

    pub fn invalidate_active_bookmark(&mut self) {
        let tab = self.active_tab_mut();
        tab.slot_mut().uncommitted_input = true;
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
        if tab.id == self.active {
            return false;
        }
        let Some(at) = tab.position(id) else {
            return false;
        };
        let pane = &mut tab.panes[at];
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
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                retire(pane, true);
            }
            if let Some((_, pane)) = &mut tab.closed_pane {
                retire(pane, false);
            }
        }
        for tab in &mut self.closed_tabs {
            for (pane, _) in &mut tab.panes {
                retire(pane, false);
            }
            if let Some((_, pane)) = &mut tab.closed {
                retire(pane, false);
            }
        }
    }

    /// Guard a foreground callback, including after a reload of the same path.
    pub fn is_active_residency(&self, id: ResidencyId) -> bool {
        self.active_tab()
            .slot()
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
        if pane.descriptor == TabDescriptor::Home {
            self.pending_release.push(id);
        }
        let tab = self.active_tab_mut();
        let slot = tab.slot_mut();
        if pane.descriptor == TabDescriptor::Home {
            slot.listing = None;
        }
        slot.uncommitted_input = false;
        tab.panes[tab.active_pane] = pane;
        true
    }

    /// Home has no residency to commit against. Start a folder load by intent
    /// only; listing completions must use `commit_active_pane`.
    pub fn open_from_home(&mut self, id: TabId, folder: Tab) -> bool {
        let tab = self.active_tab_mut();
        let pane = &mut tab.panes[tab.active_pane];
        if tab.id != id || pane.descriptor != TabDescriptor::Home {
            return false;
        }
        *pane = PaneState {
            descriptor: TabDescriptor::Folder(folder),
            ..Default::default()
        };
        tab.slot_mut().deferred = Some(TabDescriptor::Home);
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
            for listing in self.tabs[old].slots.iter_mut().flat_map(|s| &mut s.listing) {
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
        for listing in tab.slots.iter_mut().flat_map(|s| &mut s.listing) {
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
        let copy = self.append(self.tabs[index].copy());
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
        for tab in self.tabs.drain(range).rev() {
            self.closed_tabs.push(tab.copy());
            let listings = tab.slots.into_iter().filter_map(|slot| slot.listing);
            self.pending_release.extend(listings.map(|l| l.id));
        }
        if self.index(self.active).is_none() {
            self.show(start.min(self.tabs.len() - 1), now);
        }
    }

    pub fn can_reopen(&self) -> bool {
        !self.closed_tabs.is_empty()
    }

    pub fn reopen(&mut self, now: Instant) -> Option<TabId> {
        let panes = self.closed_tabs.pop()?;
        let id = self.append(panes);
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
            pane: tab.pane_id(),
            generation: self.last_generation,
        };
        let request = (id, folder.clone());
        tab.slot_mut().listing = Some(Listing { id, deadline: None });
        Some(request)
    }

    pub fn next_eviction(&self) -> Option<Instant> {
        self.tabs
            .iter()
            .flat_map(|tab| &tab.slots)
            .filter_map(|slot| slot.listing.as_ref()?.deadline)
            .min()
    }

    /// Give an expiring snapshot one more tick to finish a selection remap.
    /// No effect on a new residency, active listing or unexpired deadline.
    pub fn defer_eviction(&mut self, id: ResidencyId, now: Instant, retry: Instant) {
        if let Some(index) = self.index(id.tab)
            && let Some(at) = self.tabs[index].position(id)
            && let Some(listing) = &mut self.tabs[index].slots[at].listing
            && listing.deadline.is_some_and(|at| at <= now)
        {
            listing.deadline = Some(retry);
        }
    }

    fn expire(&mut self, now: Instant) {
        for slot in self.tabs.iter_mut().flat_map(|tab| &mut tab.slots) {
            if let Some(listing) = slot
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
