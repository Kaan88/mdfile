//! Process-owned vs window-owned state split (PLAN §5.2, S6).
//!
//! Keeping process-scoped state (operation queue, journal, undo history, settings, shared caches)
//! separate from per-window state (tabs, panes, selection, focus, popups, placement) keyed by
//! [`WindowKey`] prepares mdfile for multi-window W1b without rework across M1–M5.
//!
//! Types and ownership only for M1 task 1; most fields stay empty until their tasks arrive.

use crate::net::NetServices;
use std::collections::BTreeMap;

/// Stable key identifying a top-level window inside the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowKey(pub u64);

/// Root application state held by the process.
#[derive(Debug, Default)]
pub struct AppState {
    pub process: ProcessState,
    windows: BTreeMap<WindowKey, WindowState>,
    next_window_id: u64,
}

impl AppState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates root application state with caller-configured process-wide [`NetServices`].
    pub fn with_net(net: NetServices) -> Self {
        Self {
            process: ProcessState::with_net(net),
            windows: BTreeMap::new(),
            next_window_id: 0,
        }
    }

    /// Registers a new window with its initial default state and returns its key.
    pub fn open_window(&mut self) -> WindowKey {
        self.next_window_id += 1;
        let key = WindowKey(self.next_window_id);
        self.windows.insert(key, WindowState::new());
        key
    }

    /// Removes a window's state when that window closes. Process-owned state is unaffected.
    pub fn close_window(&mut self, key: WindowKey) -> Option<WindowState> {
        self.windows.remove(&key)
    }

    pub fn window(&self, key: WindowKey) -> Option<&WindowState> {
        self.windows.get(&key)
    }

    pub fn window_mut(&mut self, key: WindowKey) -> Option<&mut WindowState> {
        self.windows.get_mut(&key)
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }
}

/// State owned by the process and shared across all windows.
#[derive(Debug, Default)]
pub struct ProcessState {
    pub queue: OpQueue,
    pub journal: OpJournal,
    pub history: UndoHistory,
    pub settings: Settings,
    pub caches: SharedCaches,
}

impl ProcessState {
    /// Creates process state with caller-configured [`NetServices`].
    pub fn with_net(net: NetServices) -> Self {
        Self {
            caches: SharedCaches::with_net(net),
            ..Self::default()
        }
    }
}

/// File-operation queue (M3).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct OpQueue {}

/// Write-ahead operation journal (M3).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct OpJournal {}

/// Undo/redo history surviving restarts (M3).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UndoHistory {}

/// Process-wide user settings (M1 task 13).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settings {}

/// Shared caches: icons, thumbnails, reachability, volumes (M1+).
#[derive(Debug, Default)]
pub struct SharedCaches {
    /// Process-wide network host reachability cache, deadlines, and per-server concurrency caps.
    pub net: NetServices,
}

impl SharedCaches {
    /// Creates shared caches wired to the supplied [`NetServices`].
    pub fn with_net(net: NetServices) -> Self {
        Self { net }
    }
}

/// State owned by a single top-level window, keyed by [`WindowKey`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WindowState {
    pub tabs: Vec<TabState>,
    pub active_tab: usize,
    pub closed_tabs: Vec<TabState>,
    pub focus: FocusState,
    pub popups: PopupState,
    pub placement: WindowPlacement,
}

impl WindowState {
    /// Creates a window with one initial tab containing one pane.
    pub fn new() -> Self {
        Self {
            tabs: vec![TabState::new()],
            active_tab: 0,
            closed_tabs: Vec::new(),
            focus: FocusState::default(),
            popups: PopupState::default(),
            placement: WindowPlacement::default(),
        }
    }

    pub fn active_tab(&self) -> Option<&TabState> {
        self.tabs.get(self.active_tab)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut TabState> {
        self.tabs.get_mut(self.active_tab)
    }
}

/// One tab inside a window; owns one pane normally, or two when split.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TabState {
    pub panes: Vec<PaneState>,
    pub active_pane: usize,
}

impl TabState {
    pub fn new() -> Self {
        Self {
            panes: vec![PaneState::default()],
            active_pane: 0,
        }
    }

    pub fn active_pane(&self) -> Option<&PaneState> {
        self.panes.get(self.active_pane)
    }

    pub fn active_pane_mut(&mut self) -> Option<&mut PaneState> {
        self.panes.get_mut(self.active_pane)
    }
}

/// One pane inside a tab; owns its selection, listing, and navigation history.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PaneState {
    pub selection: SelectionState,
}

/// Selection state of a pane (M1 task 6).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SelectionState {}

/// Keyboard focus state of a window.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FocusState {}

/// Transient popups, menus, sheets and palette open in a window.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PopupState {}

/// Saved window bounds and maximized state (M1 task 13).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WindowPlacement {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_have_distinct_keys_and_isolated_state() {
        let mut app = AppState::new();
        let w1 = app.open_window();
        let w2 = app.open_window();
        assert_ne!(w1, w2);
        assert_eq!(app.window_count(), 2);

        // Mutating w1's tabs does not affect w2.
        app.window_mut(w1)
            .expect("w1 exists")
            .tabs
            .push(TabState::new());
        assert_eq!(app.window(w1).expect("w1 exists").tabs.len(), 2);
        assert_eq!(app.window(w2).expect("w2 exists").tabs.len(), 1);
    }

    #[test]
    fn closing_a_window_keeps_process_state_and_other_windows() {
        use crate::location::{FolderPath, Location, PathRoot};
        use std::time::Instant;

        let mut app = AppState::new();
        let w1 = app.open_window();
        let w2 = app.open_window();

        let nas = Location::folder(FolderPath::new(PathRoot::unc("nas", "media"), Vec::new()));
        let now = Instant::now();
        app.process
            .caches
            .net
            .reachability()
            .record_timeout_location(&nas, now);

        let closed = app.close_window(w1);
        assert!(closed.is_some());
        assert!(app.window(w1).is_none());
        assert!(app.window(w2).is_some());
        assert_eq!(app.window_count(), 1);

        // Process-owned state (including reachability cache) stays intact after window close.
        assert_eq!(app.process.queue, OpQueue::default());
        assert_eq!(app.process.journal, OpJournal::default());
        assert_eq!(app.process.history, UndoHistory::default());
        assert_eq!(app.process.settings, Settings::default());
        assert!(
            app.process
                .caches
                .net
                .reachability()
                .check_location(&nas, now)
                .is_some()
        );
    }

    #[test]
    fn new_window_starts_with_one_tab_and_one_pane() {
        let win = WindowState::new();
        assert_eq!(win.tabs.len(), 1);
        let tab = win.active_tab().expect("active tab");
        assert_eq!(tab.panes.len(), 1);
        assert!(tab.active_pane().is_some());
    }
}
