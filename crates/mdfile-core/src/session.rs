//! M1 persistence. One settings read, with distinct process and window owners.
//! No default paths, target probes, shell resolution or launch actions.

use crate::{
    listing::{FolderReader, FolderWatcher, PaneListing, PanePhase, Reachability, Sort},
    location::FolderPath,
};
use std::path::Path;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Details,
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
