//! One settings read, with distinct process and window owners.
//! No default paths, target probes, shell resolution or launch actions.

use crate::{
    listing::{FolderReader, FolderWatcher, PaneListing, PanePhase, Reachability, Sort},
    location::FolderPath,
    state::TabDescriptor,
};
use std::{collections::BTreeMap, io, path::Path};

mod codec;
mod store;
pub use store::Store;

#[cfg(test)]
mod tests;

/// Shared Win+E / pinned Explorer button preference for an already open app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenIn {
    #[default]
    NewTab,
    NewWindow,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
    pub open_in: OpenIn,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Details,
    Grid,
    Tree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    pub folder: FolderPath,
    pub view: View,
    pub sort: Sort,
}

impl Tab {
    /// Use after navigation reconciliation. A pending sort is not necessarily
    /// the sort that succeeded; take the one installed with these rows.
    pub fn committed<R: FolderReader, W: FolderWatcher, C: Reachability>(
        pane: &PaneListing<R, W, C>,
    ) -> Option<Self> {
        let PanePhase::Ready { location } = pane.phase() else {
            return None;
        };
        Some(Self {
            folder: location.as_folder()?.clone(),
            view: View::Details,
            sort: pane.displayed_view()?.sort,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowSession {
    /// `mdshared_ui::window_state::WindowState::to_setting`, validated by
    /// the host's injected `from_setting` predicate, never by screen queries.
    pub placement: Option<String>,
    pub tab: Option<Tab>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub preferences: Preferences,
    pub window: WindowSession,
}

/// The half of a split tab that did not have the focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedSplit {
    pub other: TabDescriptor,
    /// Which side had the focus.
    pub active_right: bool,
    /// The left pane's share, in thousandths.
    pub ratio: u16,
}

/// Complete settings. The original snapshot projects only the active folder
/// (None for Home). Keep that projection and the strip in sync by construction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabSession {
    snapshot: Snapshot,
    /// Of a split tab, the pane with the focus.
    tabs: Vec<TabDescriptor>,
    splits: BTreeMap<usize, SavedSplit>,
    active_index: usize,
}

impl TabSession {
    /// Parse the complete settings file with a pure placement validator.
    pub fn decode(text: &str, validate: fn(&str) -> bool) -> Option<Self> {
        codec::decode(text, validate)
    }

    pub fn encode(&self) -> String {
        codec::encode(self)
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Empty for first run or a v1 file without a committed visit.
    pub fn tabs(&self) -> &[TabDescriptor] {
        &self.tabs
    }

    pub fn active_index(&self) -> usize {
        self.active_index
    }

    /// The other half of the split tabs, by position in `tabs`.
    pub fn splits(&self) -> &BTreeMap<usize, SavedSplit> {
        &self.splits
    }

    /// Can the single-visit Details host save this without losing tab state?
    pub fn fits_single_visit(&self) -> bool {
        self.splits.is_empty()
            && matches!(
                self.tabs(),
                [] | [TabDescriptor::Folder(Tab {
                    view: View::Details,
                    ..
                })]
            )
    }

    /// Replace the whole strip or fail without changing any settings.
    pub fn set_tabs(&mut self, tabs: &[TabDescriptor], active_index: usize) -> io::Result<()> {
        self.set_split_tabs(tabs, BTreeMap::new(), active_index)
    }

    pub fn set_split_tabs(
        &mut self,
        tabs: &[TabDescriptor],
        splits: BTreeMap<usize, SavedSplit>,
        active_index: usize,
    ) -> io::Result<()> {
        if active_index >= tabs.len() || !codec::valid_tabs(tabs, &splits) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.install(tabs.to_vec(), splits, active_index);
        Ok(())
    }

    fn install(
        &mut self,
        tabs: Vec<TabDescriptor>,
        splits: BTreeMap<usize, SavedSplit>,
        active_index: usize,
    ) {
        self.snapshot.window.tab = match tabs.get(active_index) {
            Some(TabDescriptor::Folder(tab)) => Some(tab.clone()),
            _ => None,
        };
        self.tabs = tabs;
        self.splits = splits;
        self.active_index = active_index;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Start<'a> {
    Explicit(&'a Path),
    Restore(&'a Tab),
    Default,
}

impl WindowSession {
    /// Decide before interpreting the OS argument. Even a malformed explicit
    /// argument belongs to navigation's error path, never implicit restore.
    pub fn start<'a>(&'a self, explicit: Option<&'a Path>) -> Start<'a> {
        match (explicit, &self.tab) {
            (Some(path), _) => Start::Explicit(path),
            (None, Some(tab)) => Start::Restore(tab),
            (None, None) => Start::Default,
        }
    }
}
