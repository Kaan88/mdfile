//! Host of the Tree runtime. One runtime per window serves the active tab.
//! Branches exist only while that tab shows Tree: other tabs, other views and
//! other folders keep just the list of folders that were open.
use super::super::*;
use super::*;
use crate::details::{Activation, Content, Installed, OpenBranch, Toggle};
use mdfile_core::state::{PaneId, WindowState};
use std::collections::{BTreeMap, HashMap};

/// Folders whose open branches are remembered, least recently used first out.
const REMEMBERED: usize = 64;

/// Remembered folders below one of those. More than can be open at once,
/// because closing a folder keeps the ones below it.
const REMEMBERED_BELOW: usize = 96;

/// A share serves two blocking operations at a time. Leave one for the pane's
/// own refresh, other tabs and address completion.
const REMOTE_LOADS: usize = 1;

/// Which folders are open, per folder shown in Tree. In memory only.
#[derive(Clone, Default)]
struct OpenFolders {
    clock: u64,
    /// When the root was last shown, and each folder last opened by hand.
    roots: HashMap<FolderPath, (u64, BTreeMap<PathBuf, u64>)>,
}

impl OpenFolders {
    /// `shown` says which folders are open now. Those are never forgotten here.
    fn open(&mut self, root: &FolderPath, path: PathBuf, shown: impl Fn(&Path) -> bool) {
        self.clock += 1;
        let entry = self.roots.entry(root.clone()).or_default();
        entry.0 = self.clock;
        entry.1.insert(path, self.clock);
        if entry.1.len() > REMEMBERED_BELOW
            && let Some(oldest) = entry
                .1
                .iter()
                .filter(|(path, _)| !shown(path))
                .min_by_key(|(_, opened)| **opened)
                .map(|(path, _)| path.clone())
        {
            entry.1.remove(&oldest);
        }
        if self.roots.len() > REMEMBERED
            && let Some(oldest) = self
                .roots
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(root, _)| root.clone())
        {
            self.roots.remove(&oldest);
        }
    }

    /// Folders open below a closed one stay known, as in Explorer's tree.
    fn close(&mut self, root: &FolderPath, path: &Path) {
        if let Some((_, open)) = self.roots.get_mut(root) {
            open.remove(path);
        }
    }

    /// The folder is gone or no longer one we read in place. A later folder
    /// of the same name starts closed.
    fn forget(&mut self, root: &FolderPath, path: &Path) {
        if let Some((_, open)) = self.roots.get_mut(root) {
            open.retain(|other, _| !other.starts_with(path));
        }
    }

    fn retire(&mut self, update: &DriveUpdate) {
        self.roots.retain(|root, _| {
            !matches!(root.root(), mdfile_core::location::PathRoot::Drive(c) if update.changed(*c))
        });
    }

    /// Take over what a pane showed since it got its copy of this.
    fn learn(&mut self, from: &Self, since: u64) {
        for (root, (used, open)) in &from.roots {
            if *used > since {
                self.roots.insert(root.clone(), (*used, open.clone()));
            }
        }
        self.clock = self.clock.max(from.clock);
        while self.roots.len() > REMEMBERED {
            let oldest = self.roots.iter().min_by_key(|(_, (used, _))| *used);
            let oldest = oldest.expect("not empty").0.clone();
            self.roots.remove(&oldest);
        }
    }

    /// Parents come before their children.
    fn wanted(&mut self, root: &FolderPath) -> Vec<PathBuf> {
        self.clock += 1;
        let clock = self.clock;
        self.roots
            .get_mut(root)
            .map(|(used, open)| {
                *used = clock;
                open.keys().cloned().collect()
            })
            .unwrap_or_default()
    }
}

#[derive(Default)]
pub(in crate::app) struct Live {
    runtime: Option<RealTreeRuntime>,
    /// The window's memory, or this pane's own while the tab is split.
    open: OpenFolders,
    /// Whose memory `open` is, while the tab is split.
    owner: Option<PaneId>,
}

/// Memories that wait. One window has one memory for all its tabs, but two panes on the same
/// folder can have different folders open below it, so each pane of a split tab has a copy.
#[derive(Default)]
pub(in crate::app) struct Folders {
    /// The window's, while the active tab is split.
    window: OpenFolders,
    /// Of the panes of hidden split tabs.
    panes: HashMap<PaneId, OpenFolders>,
}

impl Folders {
    pub(in crate::app) fn retire(&mut self, update: &DriveUpdate) {
        self.window.retire(update);
        for open in self.panes.values_mut() {
            open.retire(update);
        }
    }
}

fn refusal(reject: ExpandReject, limits: TreeLimits) -> Option<String> {
    Some(match reject {
        ExpandReject::Ineligible(IneligibleReason::ReparsePoint(_)) => {
            "Links are not opened in place in Tree view".into()
        }
        ExpandReject::Ineligible(IneligibleReason::Offline | IneligibleReason::Placeholder) => {
            "Online-only folders are not opened in place in Tree view".into()
        }
        ExpandReject::Ineligible(
            IneligibleReason::LossyNativeName | IneligibleReason::UnsafeComponent,
        ) => "This folder's name cannot be opened in place".into(),
        ExpandReject::MaxBranchesReached => format!(
            "{} folders are already open here · Close one first",
            limits.max_expanded_branches
        ),
        ExpandReject::MaxDepthReached => {
            format!("Tree view stops at {} levels", limits.max_depth)
        }
        _ => return None,
    })
}

impl<F: BranchFactory> TreeRuntime<F> {
    /// Rows may still come: some folder waits for its first answer or for its
    /// server, or the pane itself does. A server that did not answer is waited
    /// for too, although only F5 asks it again.
    pub(super) fn waiting_for_rows(&self) -> bool {
        use mdfile_core::listing::ListingErrorKind::{TimedOut, Unreachable};
        self.root
            .as_ref()
            .is_some_and(|root| root.phase != RootPhase::Ready)
            || self.branches.values().any(|slot| match &slot.state {
                BranchState::Queued => true,
                BranchState::BindingMismatch => false,
                BranchState::Live { pane, .. } => match pane.phase() {
                    PanePhase::Ready { .. } => false,
                    PanePhase::Failed(error) => {
                        pane.read_due().is_some() || matches!(error.kind, TimedOut | Unreachable)
                    }
                    _ => true,
                },
            })
    }

    /// Owned copy for Details, in path order.
    fn open_branches(&self) -> Vec<OpenBranch> {
        self.branches
            .values()
            .map(|slot| {
                let rows = match &slot.state {
                    BranchState::Live { pane, .. } => pane.listing().cloned(),
                    _ => None,
                };
                let content = match (slot.projection_branch(), rows) {
                    (Branch::Listed(_), Some(rows)) => Content::Listed(rows),
                    (Branch::Failed(message), _) => Content::Failed(message.to_owned()),
                    _ => Content::Loading,
                };
                let stale = match (&slot.state, &content) {
                    (BranchState::Live { pane, .. }, Content::Listed(_)) => pane
                        .refresh_error()
                        .map(|error| error.summary.clone())
                        .or_else(|| Some(format!("Could not update view: {}", pane.view_error()?))),
                    _ => None,
                };
                // Stages of one load all show the same row.
                let revision = match content {
                    Content::Loading => 0,
                    _ => slot.revision + 1,
                };
                OpenBranch {
                    path: slot.native_path.clone(),
                    key: (slot.id.get(), revision),
                    content,
                    stale,
                }
            })
            .collect()
    }

    fn parent_ready(&self, path: &Path) -> bool {
        let Some(parent) = path.parent() else {
            return false;
        };
        self.root
            .as_ref()
            .is_some_and(|root| root.phase == RootPhase::Ready && root.native_path == parent)
            || self
                .branches
                .get(parent)
                .is_some_and(|slot| slot.ready_source().is_some())
    }
}

impl Live {
    /// The committed listing and row that an activated file belongs to.
    pub(in crate::app) fn target<'a>(
        &'a self,
        pane: &'a RealPaneListing,
        details: &Details,
        intent: &Activation,
        row: usize,
    ) -> Option<(&'a RealPaneListing, usize)> {
        let Some(directory) = &intent.directory else {
            return Some((pane, details.listing_row(row)?));
        };
        let slot = self.runtime.as_ref()?.branches.get(directory.as_path())?;
        let BranchState::Live { pane, .. } = &slot.state else {
            return None;
        };
        if pane.view_pending() {
            return None;
        }
        let source = slot.ready_source()?;
        let row = source.row_of(&directory.join(&intent.name))?;
        (source.entry(row)?.kind == intent.kind).then_some((&**pane, row))
    }

    /// Before any pane or branch is polled again.
    pub(in crate::app) fn retire(&mut self, update: &DriveUpdate, now: Instant) {
        if let Some(runtime) = &mut self.runtime {
            runtime.drives_changed(update, now);
        }
        self.open.retire(update);
    }

    pub(in crate::app) fn close(&mut self) {
        if let Some(runtime) = &mut self.runtime {
            runtime.shutdown(Instant::now());
        }
    }

    pub(in crate::app) fn refresh(&mut self, pane: &RealPaneListing, now: Instant) {
        if let (Some(runtime), Some(root)) = (&mut self.runtime, RootSnapshot::from_pane(pane))
            && runtime.is_active()
        {
            runtime.refresh_visible(&root, now);
        }
    }

    pub(in crate::app) fn recover(&mut self, pane: &RealPaneListing, now: Instant) {
        if let (Some(runtime), Some(root)) = (&mut self.runtime, RootSnapshot::from_pane(pane))
            && runtime.is_active()
        {
            runtime.recover_remote(&root, now);
        }
    }

    /// Open remembered folders whose parent is listed. Everything else waits
    /// for a later poll. Returns what to say about folders beyond the limit.
    fn reopen(
        &mut self,
        pane: &RealPaneListing,
        root: &FolderPath,
        now: Instant,
    ) -> Option<String> {
        let runtime = self.runtime.as_mut()?;
        let mut left_closed = false;
        for path in self.open.wanted(root) {
            if runtime.branch_id(&path).is_some() || !runtime.parent_ready(&path) {
                continue;
            }
            match runtime.expand_for_pane(pane, &path, now) {
                ExpandOutcome::Rejected(ExpandReject::Ineligible(_)) => {
                    self.open.forget(root, &path);
                }
                // A filter hides folders without closing them.
                ExpandOutcome::Rejected(ExpandReject::NotVisibleInParent)
                    if pane.filter().is_empty() =>
                {
                    self.open.forget(root, &path);
                }
                // Forgotten, or it would open by itself when another closes.
                ExpandOutcome::Rejected(ExpandReject::MaxBranchesReached) => {
                    self.open.forget(root, &path);
                    left_closed = true;
                }
                _ => {}
            }
        }
        left_closed.then(|| {
            format!(
                "Some folders stayed closed · Tree view keeps up to {} open",
                runtime.limits().max_expanded_branches
            )
        })
    }

    #[cfg(test)]
    pub(in crate::app) fn runtime(&self) -> Option<&RealTreeRuntime> {
        self.runtime.as_ref()
    }

    #[cfg(test)]
    pub(in crate::app) fn remembered(&self, root: &FolderPath) -> Vec<PathBuf> {
        self.open
            .roots
            .get(root)
            .map(|(_, open)| open.keys().cloned().collect())
            .unwrap_or_default()
    }
}

impl MdfileApp {
    /// Bring branches and rows in step with the active pane. Cheap when nothing
    /// changed; called after every listing, input and remap step.
    pub(in crate::app) fn sync_tree(&mut self, cx: &mut impl InputHost) {
        let toggle = self.details.take_toggle();
        let now = cx.now();
        let root = self
            .pane
            .as_ref()
            .filter(|pane| {
                self.details.tree_view()
                    && matches!(
                        pane.phase(),
                        PanePhase::Ready { .. } | PanePhase::Disconnected { .. }
                    )
            })
            .and_then(|pane| pane.content_location()?.as_folder().cloned());
        let (Some(root), Some(pane)) = (root, &self.pane) else {
            self.stop_tree(cx);
            return;
        };
        let runtime = self.tree.runtime.get_or_insert_with(|| {
            let send = cx.sender();
            RealTreeRuntime::new(
                self.state.process.caches.net.clone(),
                TreeLimits::default(),
                move |wake| send(Msg::Tree(wake)),
            )
        });
        let remote = pane
            .content_location()
            .is_some_and(|location| pane.reachability().is_remote_location(location));
        runtime.set_load_limit(if remote {
            REMOTE_LOADS
        } else {
            TreeLimits::default().max_concurrent_loads
        });
        runtime.sync_root_pane(Some(pane), now);
        let mut notice = None;
        let by_user = toggle.is_some();
        if let Some(Toggle { path, open }) = toggle {
            if !open {
                runtime.collapse(&path, now);
                self.tree.open.close(&root, &path);
            } else {
                match runtime.expand_for_pane(pane, &path, now) {
                    ExpandOutcome::Rejected(reject) => notice = refusal(reject, runtime.limits()),
                    _ => self
                        .tree
                        .open
                        .open(&root, path, |path| runtime.branch_id(path).is_some()),
                }
            }
        }
        let left_closed = self.tree.reopen(pane, &root, now);
        let notice = notice.or(left_closed);
        let runtime = self.tree.runtime.as_ref().unwrap();
        // A remap still owns the old rows. The Details timer comes back here.
        if !self.details.blocks_listing() {
            let installed = self
                .details
                .install_branches(pane, runtime.open_branches(), by_user);
            if installed == Installed::Moved && !by_user {
                self.pages.rows_changed();
            }
            if installed != Installed::Same {
                cx.request_redraw_all();
            }
            if !runtime.waiting_for_rows() {
                self.details.tree_settled();
            }
        }
        let due = runtime.next_deadline();
        if let Some(at) = due {
            cx.timer_at(self.lane("tree"), at);
        } else {
            cx.cancel_timer(self.lane("tree"));
        }
        if let Some(notice) = notice {
            self.toast = Some(notice);
            cx.timer_at("toast", now + Duration::from_secs(3));
            cx.request_redraw_all();
        }
        if self.details.blocks_listing() {
            cx.timer_at(self.lane("details"), now + mdshared_ui::dnd::FRAME);
        }
    }

    /// The active tab is being split. `divide_folders` follows once each pane has its place.
    pub(in crate::app) fn lend_folders(&mut self) {
        self.folders.window = std::mem::take(&mut self.tree.open);
    }

    /// Each pane goes on with a memory of its own.
    pub(in crate::app) fn divide_folders(&mut self) {
        self.own_folders();
        self.on_other(Self::own_folders);
    }

    fn own_folders(&mut self) {
        let id = self.window().active_tab().pane_id();
        let window = &self.folders.window;
        let mut open = self
            .folders
            .panes
            .remove(&id)
            .unwrap_or_else(|| window.clone());
        // So that whatever is shown from now on counts as newer than the window's.
        open.clock = open.clock.max(window.clock);
        self.tree.open = open;
        self.tree.owner = Some(id);
    }

    /// The split tab hides or is whole again. The window learns what both panes showed, last
    /// from the one with the focus, and each pane finds its own again with its tab.
    pub(in crate::app) fn unite_folders(&mut self, mut other: Live) {
        let since = self.folders.window.clock;
        for live in [&mut other, &mut self.tree] {
            let open = std::mem::take(&mut live.open);
            self.folders.window.learn(&open, since);
            if let Some(id) = live.owner.take() {
                self.folders.panes.insert(id, open);
            }
        }
        self.tree.open = std::mem::take(&mut self.folders.window);
        let tabs = self
            .state
            .window(self.window_key)
            .map_or(&[][..], WindowState::tabs);
        self.folders
            .panes
            .retain(|id, _| tabs.iter().any(|tab| tab.is_split() && tab.holds_pane(*id)));
    }

    /// Cancel every branch: another view, folder or tab is in front.
    pub(in crate::app) fn stop_tree(&mut self, cx: &mut impl InputHost) {
        if let Some(runtime) = &mut self.tree.runtime
            && runtime.is_active()
        {
            runtime.leave_tree(cx.now());
        }
        cx.cancel_timer(self.lane("tree"));
    }

    /// A branch worker reported (`Some`), or a branch timer is due.
    pub(in crate::app) fn poll_tree(&mut self, cx: &mut impl InputHost, wake: Option<BranchWake>) {
        let now = cx.now();
        if let (Some(runtime), Some(pane)) = (&mut self.tree.runtime, &self.pane)
            && runtime.is_active()
        {
            let root = RootSnapshot::from_pane(pane);
            match wake {
                Some(wake) => runtime.poll_wake(wake, root.as_ref(), now),
                None => runtime.poll(root.as_ref(), now),
            };
        }
        self.sync_tree(cx);
    }
}
