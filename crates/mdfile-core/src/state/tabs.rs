use super::{FocusState, PopupState, WindowPlacement};
use crate::{
    listing::{Column, Sort},
    location::FolderPath,
    session::{Tab, View},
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

#[derive(Debug, PartialEq, Eq)]
enum Listing {
    Cold,
    Active,
    HiddenUntil(Instant),
}

#[derive(Debug, PartialEq)]
pub struct TabState {
    id: TabId,
    pub panes: Vec<PaneState>,
    pub active_pane: usize,
    listing: Listing,
}

impl TabState {
    fn new(id: TabId, pane: PaneState) -> Self {
        Self {
            id,
            panes: vec![pane],
            active_pane: 0,
            listing: Listing::Cold,
        }
    }

    pub fn id(&self) -> TabId {
        self.id
    }

    pub fn active_pane(&self) -> Option<&PaneState> {
        self.panes.get(self.active_pane)
    }

    pub fn is_resident(&self) -> bool {
        self.listing != Listing::Cold
    }
}

/// One ordered strip per window. Closed entries retain metadata only.
#[derive(Debug, PartialEq)]
pub struct WindowState {
    tabs: Vec<TabState>,
    active: TabId,
    last_id: u64,
    closed_tabs: Vec<PaneState>,
    pub focus: FocusState,
    pub popups: PopupState,
    pub placement: WindowPlacement,
}

impl Default for WindowState {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowState {
    pub fn new() -> Self {
        Self {
            tabs: vec![TabState::new(TabId(1), PaneState::default())],
            active: TabId(1),
            last_id: 1,
            closed_tabs: Vec::new(),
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
        self.tabs.clear();
        self.closed_tabs.clear();
        for descriptor in saved {
            self.append(PaneState {
                descriptor,
                ..Default::default()
            });
        }
        self.active = if let Some(folder) = explicit {
            self.append(PaneState {
                descriptor: TabDescriptor::folder(folder),
                ..Default::default()
            })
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

    /// Capture the host's current pane after navigation or before switching.
    /// A committed folder already has a listing; returning Home releases it.
    pub fn commit_active_pane(&mut self, id: TabId, pane: PaneState) -> bool {
        if self.active != id {
            return false;
        }
        let index = self.active_index();
        let tab = &mut self.tabs[index];
        tab.listing = match pane.descriptor {
            TabDescriptor::Home => Listing::Cold,
            TabDescriptor::Folder(_) => Listing::Active,
        };
        tab.panes[tab.active_pane] = pane;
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
            if self.tabs[old].is_resident() {
                self.tabs[old].listing = Listing::HiddenUntil(now + KEEP_INACTIVE);
            }
            self.show(next);
        }
        true
    }

    fn show(&mut self, index: usize) {
        let tab = &mut self.tabs[index];
        self.active = tab.id;
        if tab.is_resident() {
            tab.listing = Listing::Active;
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
        let pane = self.tabs[index].active_pane()?.clone();
        let copy = self.append(pane);
        self.reorder(copy, index + 1);
        self.activate(copy, now);
        Some(copy)
    }

    pub fn close_tab(&mut self, id: TabId) -> CloseOutcome {
        let Some(index) = self.index(id) else {
            return CloseOutcome::Stale;
        };
        if self.tabs.len() == 1 {
            return CloseOutcome::LastTab;
        }
        self.close_range(index..index + 1);
        CloseOutcome::Closed
    }

    pub fn close_others(&mut self, id: TabId) {
        if let Some(index) = self.index(id) {
            self.close_range(index + 1..self.tabs.len());
            self.close_range(0..index);
        }
    }

    pub fn close_right(&mut self, id: TabId) {
        if let Some(index) = self.index(id) {
            self.close_range(index + 1..self.tabs.len());
        }
    }

    // Close right-to-left so reopening a group visits it in strip order.
    fn close_range(&mut self, range: std::ops::Range<usize>) {
        let start = range.start;
        for mut tab in self.tabs.drain(range).rev() {
            self.closed_tabs
                .push(tab.panes.swap_remove(tab.active_pane));
        }
        if self.index(self.active).is_none() {
            self.show(start.min(self.tabs.len() - 1));
        }
    }

    pub fn can_reopen(&self) -> bool {
        !self.closed_tabs.is_empty()
    }

    pub fn reopen(&mut self, now: Instant) -> Option<TabId> {
        let pane = self.closed_tabs.pop()?;
        let id = self.append(pane);
        self.activate(id, now);
        Some(id)
    }

    /// Claim a host listing exactly once per residency. Home has no listing.
    pub fn take_active_load(&mut self) -> Option<(TabId, Tab)> {
        let index = self.active_index();
        let tab = &mut self.tabs[index];
        if tab.is_resident() {
            return None;
        }
        let TabDescriptor::Folder(folder) = &tab.active_pane()?.descriptor else {
            return None;
        };
        let request = (tab.id, folder.clone());
        tab.listing = Listing::Active;
        Some(request)
    }

    pub fn next_eviction(&self) -> Option<Instant> {
        self.tabs
            .iter()
            .filter_map(|tab| match tab.listing {
                Listing::HiddenUntil(deadline) => Some(deadline),
                _ => None,
            })
            .min()
    }

    /// At the scheduled deadline, release the returned IDs' host listings.
    #[must_use]
    pub fn evict_inactive(&mut self, now: Instant) -> Vec<TabId> {
        let mut expired = Vec::new();
        for tab in &mut self.tabs {
            if matches!(tab.listing, Listing::HiddenUntil(deadline) if now >= deadline) {
                tab.listing = Listing::Cold;
                expired.push(tab.id);
            }
        }
        expired
    }
}

#[cfg(test)]
mod tests;
