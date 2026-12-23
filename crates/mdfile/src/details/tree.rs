//! Tree view state. Every row index in Details is a projected row while a frame
//! is installed, and a row of the pane's own listing otherwise. A frame owns
//! cheap handles to committed snapshots, so an old one can still answer lookups
//! after the listing has moved on.
use super::*;
use mdfile_core::{
    listing::{CompactEntry, Generation, Snapshot},
    location::FolderPath,
    treelist::{Branch, Projection, Row},
};
use mdshared_app::dirlist::{Kind, ReparseKind};
use std::{
    ffi::{OsStr, OsString},
    ops::Range,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

pub(crate) enum Content {
    Loading,
    Failed(String),
    Listed(Snapshot),
}

/// One open folder as the runtime last reported it.
pub(crate) struct OpenBranch {
    pub path: PathBuf,
    /// Branch instance and its revision. Equal keys mean equal rows.
    pub key: (u64, u64),
    pub content: Content,
    /// The rows are from before a refresh that failed.
    pub stale: Option<String>,
}

/// Larger folders count as moved: this runs on the UI thread.
const COMPARED: usize = 10_000;

impl OpenBranch {
    /// Whether every row keeps its name and place below an unchanged root, and
    /// if so, whether anything else about them differs.
    fn compare(&self, new: &OpenBranch) -> Installed {
        if self.path != new.path {
            return Installed::Moved;
        }
        if self.key == new.key {
            return Installed::Same;
        }
        let mut same = self.stale == new.stale;
        match (&self.content, &new.content) {
            (Content::Loading, Content::Loading) => {}
            (Content::Failed(old), Content::Failed(new)) => same &= old == new,
            (Content::Listed(old), Content::Listed(new))
                if old.len() == new.len() && new.len() <= COMPARED =>
            {
                for row in 0..new.len() {
                    let (Some(a), Some(b)) = (old.entry(row), new.entry(row)) else {
                        return Installed::Moved;
                    };
                    if a.name != b.name || a.kind != b.kind {
                        return Installed::Moved;
                    }
                    same &= (a.size, a.modified, a.created, a.attributes)
                        == (b.size, b.modified, b.created, b.attributes);
                }
            }
            _ => return Installed::Moved,
        }
        if same {
            Installed::Same
        } else {
            Installed::Redraw
        }
    }
}

/// What installing branches did to the rows on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Installed {
    Same,
    /// Every row is where it was. Something else about one changed.
    Redraw,
    Moved,
}

pub(crate) struct Frame {
    root: PathBuf,
    generation: Generation,
    rows: Snapshot,
    branches: Vec<Arc<OpenBranch>>,
    len: usize,
    /// Projected starts of the root's own rows. The rest is nested.
    root_rows: Vec<(usize, Range<usize>)>,
    /// Loading and error rows. Never selected.
    status_rows: Vec<usize>,
    open: usize,
}

impl Frame {
    fn new(
        root: PathBuf,
        generation: Generation,
        rows: Snapshot,
        branches: Vec<Arc<OpenBranch>>,
    ) -> Self {
        let mut frame = Self {
            root,
            generation,
            rows,
            branches,
            len: 0,
            root_rows: vec![],
            status_rows: vec![],
            open: 0,
        };
        let projection = frame.projection();
        let len = projection.len();
        let open = projection.expanded_count();
        let root_rows = projection.root_spans().collect();
        let mut status_rows: Vec<_> = frame
            .branches
            .iter()
            .filter(|branch| !matches!(branch.content, Content::Listed(_)))
            .filter_map(|branch| Some(projection.row_of(&branch.path)? + 1))
            .collect();
        drop(projection);
        status_rows.sort_unstable();
        (frame.len, frame.open) = (len, open);
        frame.root_rows = root_rows;
        frame.status_rows = status_rows;
        frame
    }

    pub(super) fn projection(&self) -> Projection<'_> {
        Projection::new(
            &self.root,
            &self.rows,
            self.branches.iter().map(|branch| {
                let content = match &branch.content {
                    Content::Loading => Branch::Loading,
                    Content::Failed(message) => Branch::Failed(message),
                    Content::Listed(rows) => Branch::Listed(rows),
                };
                (branch.path.as_path(), content)
            }),
        )
    }

    fn root_only(&self) -> Self {
        Self::new(
            self.root.clone(),
            self.generation,
            self.rows.clone(),
            vec![],
        )
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn is_status(&self, row: usize) -> bool {
        self.status_rows.binary_search(&row).is_ok()
    }

    /// The root listing's own row, or `None` for anything nested.
    fn local(&self, row: usize) -> Option<usize> {
        let i = self.root_rows.partition_point(|(start, _)| *start <= row);
        let (start, local) = self.root_rows.get(i.checked_sub(1)?)?;
        let at = local.start + (row - start);
        local.contains(&at).then_some(at)
    }

    pub(super) fn root_name(&self, row: usize) -> Option<&OsStr> {
        self.rows.entry(self.local(row)?).map(|entry| entry.name)
    }

    pub(super) fn entry_count(&self) -> usize {
        self.len - self.status_rows.len()
    }

    /// Path below the root. A status row answers with the folder it describes.
    fn relative(&self, projection: &Projection<'_>, row: usize) -> Option<OsString> {
        let path = match projection.row(row)? {
            Row::Entry { .. } => projection.path_at(row)?,
            Row::Status { directory, .. } => directory.to_owned(),
        };
        Some(path.strip_prefix(&self.root).ok()?.as_os_str().to_owned())
    }

    fn stale(&self) -> Option<(&OsStr, &str)> {
        self.branches
            .iter()
            .find_map(|b| Some((b.path.file_name()?, b.stale.as_deref()?)))
    }
}

/// Where the user was inside open folders. Their rows return one branch at a
/// time, so this outlives the first commit.
#[derive(Default)]
pub(super) struct Mark {
    selected: Vec<OsString>,
    cursor: Option<OsString>,
    /// Of any row: one of the pane's own may only fit once the folders around
    /// it have their rows again.
    top: Option<(OsString, f32)>,
}

impl Mark {
    fn is_empty(&self) -> bool {
        self.selected.is_empty() && self.cursor.is_none() && self.top.is_none()
    }
}

struct Restore {
    mark: Mark,
    /// Newer row input wins over the bookmark.
    revision: u64,
    /// The offset we last left. Any other means that the user scrolled.
    scroll: f32,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Toggle {
    pub path: PathBuf,
    pub open: bool,
}

#[derive(Default)]
pub(super) struct Tree {
    pub(super) frame: Option<Arc<Frame>>,
    /// The installed frame has been painted in full.
    pub(super) painted: bool,
    pub(super) toggle: Option<Toggle>,
    restore: Option<Restore>,
}

/// Folders that Tree reads in place. Links and online-only folders are never
/// followed, so they get no chevron.
pub(super) fn expandable(entry: &CompactEntry<'_>) -> bool {
    entry.kind == Kind::Folder
        && entry.attributes.reparse == ReparseKind::None
        && !entry.attributes.offline
        && !entry.attributes.placeholder
}

fn nested(name: &OsStr) -> bool {
    Path::new(name).components().nth(1).is_some()
}

impl Activation {
    /// The folder this row stands for, below `base`.
    pub fn folder(&self, base: &FolderPath) -> Option<FolderPath> {
        let mut folder = base.clone();
        if let Some(directory) = &self.directory {
            for part in directory
                .strip_prefix(base.to_path_buf())
                .ok()?
                .components()
            {
                let Component::Normal(name) = part else {
                    return None;
                };
                folder = folder.join_segment(name.to_str()?);
            }
        }
        Some(folder.join_segment(self.name.to_str()?))
    }
}

impl Details {
    pub fn tree_view(&self) -> bool {
        self.view() == View::Tree
    }

    pub(super) fn tree_len(&self) -> Option<usize> {
        self.tree.frame.as_ref().map(|frame| frame.len())
    }

    /// The row's identity, or `None` when it must not be opened.
    pub(super) fn item(&self, pane: &RealPaneListing, row: Option<usize>) -> Option<Activation> {
        let Some(frame) = &self.tree.frame else {
            return Activation::at(pane, row);
        };
        if let Some(local) = frame.local(row?) {
            return Activation::at(pane, Some(local));
        }
        if pane.is_showing_previous() || !matches!(pane.phase(), PanePhase::Ready { .. }) {
            return None;
        }
        let projection = frame.projection();
        let Row::Entry {
            directory, entry, ..
        } = projection.row(row?)?
        else {
            return None;
        };
        Some(Activation {
            owner: 0,
            pointer_epoch: None,
            generation: pane.generation(),
            directory: Some(directory.to_owned()),
            name: entry.name.into(),
            kind: entry.kind,
        })
    }

    /// Does the row still hold what was pressed?
    pub fn holds(&self, item: &Activation, pane: &RealPaneListing, row: Option<usize>) -> bool {
        if self.tree.frame.is_none() {
            return item.matches(pane, row);
        }
        self.item(pane, row).is_some_and(|entry| {
            item.generation == entry.generation
                && item.directory == entry.directory
                && item.name == entry.name
                && item.kind == entry.kind
        })
    }

    /// The selected items' paths, for a worker to spell out: a selection can be very large.
    /// Something inside a selected folder goes with that folder and is not listed again.
    pub fn selected_paths(
        &self,
        pane: &RealPaneListing,
    ) -> Option<impl FnOnce() -> Vec<PathBuf> + Send + 'static> {
        let selection = self.selection().clone();
        let frame = self.tree.frame.clone();
        let rows = pane.listing()?.clone();
        Some(move || {
            let Some(frame) = frame else {
                return selection.iter().filter_map(|i| rows.path_at(i)).collect();
            };
            let projection = frame.projection();
            let mut paths: Vec<PathBuf> = vec![];
            // A folder comes right before everything shown inside it.
            for path in selection.iter().filter_map(|i| projection.path_at(i)) {
                if !paths.last().is_some_and(|last| path.starts_with(last)) {
                    paths.push(path);
                }
            }
            paths
        })
    }

    /// The row in the pane's own listing.
    pub fn listing_row(&self, row: usize) -> Option<usize> {
        match &self.tree.frame {
            Some(frame) => frame.local(row),
            None => Some(row),
        }
    }

    /// Name relative to the pane's folder. Nested rows carry their path.
    pub(super) fn row_name(&self, pane: &RealPaneListing, row: usize) -> Option<OsString> {
        match &self.tree.frame {
            Some(frame) => frame.relative(&frame.projection(), row),
            None => pane.row(row).map(|entry| entry.name.to_owned()),
        }
    }

    pub(super) fn is_status_row(&self, row: usize) -> bool {
        self.tree
            .frame
            .as_ref()
            .is_some_and(|frame| frame.is_status(row))
    }

    /// Keyboard travel steps over loading and error rows. One always follows
    /// its folder directly, so there is an entry on at least one side.
    pub(super) fn skip_status_row(&self, row: usize, down: bool) -> usize {
        if !self.is_status_row(row) {
            row
        } else if down && row + 1 < self.rows.count {
            row + 1
        } else {
            row - 1
        }
    }

    /// Ranges and Ctrl+A run over whole spans. Take the status rows back out.
    pub(super) fn drop_status_rows(&mut self) {
        let Some(frame) = self.tree.frame.clone() else {
            return;
        };
        if self.selected.pending() {
            return;
        }
        let value = &self.selected.value;
        let cursor = value.cursor().map(|row| self.skip_status_row(row, false));
        let picked: Vec<_> = frame
            .status_rows
            .iter()
            .copied()
            .filter(|&row| value.contains(row))
            .collect();
        if picked.is_empty() && cursor == value.cursor() {
            return;
        }
        let value = self.selected.edit();
        for row in picked {
            value.toggle(row);
        }
        if let Some(row) = cursor {
            value.set_cursor(row);
        }
    }

    /// The disclosure target: the chevron's column, the whole row high.
    pub(super) fn chevron_at(&self, x: f32, y: f32) -> Option<Toggle> {
        let frame = self.tree.frame.as_ref()?;
        let row = self.rows.row_at(self.band_area(), x, y)?;
        let projection = frame.projection();
        let Row::Entry {
            entry,
            depth,
            expanded,
            ..
        } = projection.row(row)?
        else {
            return None;
        };
        if self.dimmed || !expandable(&entry) {
            return None;
        }
        let geometry = self.tree_row_geometry(row, depth);
        let slop = self.skin.tree_chevron_gap / 2.;
        let hit = geometry.hit_clip?.contains(x, y)
            && (geometry.chevron.x - slop..geometry.chevron.right() + slop).contains(&x);
        hit.then_some(Toggle {
            path: projection.path_at(row)?,
            open: !expanded,
        })
    }

    /// Right opens a folder, then steps into it. Left closes it, then steps out.
    pub(super) fn tree_key(&mut self, right: bool) {
        let Some(frame) = self.tree.frame.clone() else {
            return;
        };
        let projection = frame.projection();
        let Some(row) = self.selected.value.cursor() else {
            return;
        };
        let Some(Row::Entry {
            entry, expanded, ..
        }) = projection.row(row)
        else {
            return;
        };
        let step = match (right, expanded) {
            (true, true) => (projection.parent_row(row + 1) == Some(row)
                && !frame.is_status(row + 1))
            .then_some(row + 1),
            (false, false) => projection.parent_row(row),
            // Ask for links too: the refusal says why nothing opened.
            (true, false)
                if entry.kind != Kind::Folder
                    && entry.attributes.reparse != ReparseKind::DirectoryLink =>
            {
                None
            }
            (open, _) => {
                self.tree.toggle = projection.path_at(row).map(|path| Toggle { path, open });
                None
            }
        };
        if let Some(row) = step {
            self.selected.edit().click(row, Mods::default());
            self.rows.scroll = self.rows.reveal(row);
        }
    }

    /// Rows that moved in place are not a target until they have been seen.
    pub(super) fn unpainted_tree_press(&self, event: &Event) -> bool {
        self.tree.frame.is_some()
            && !self.tree.painted
            && matches!(*event, Event::Press { x, y, .. } if self.band_area().contains(x, y))
    }

    pub fn take_toggle(&mut self) -> Option<Toggle> {
        self.tree.toggle.take()
    }

    /// Mount the runtime's branches under the pane's current rows. The caller
    /// waits out `blocks_listing`.
    pub fn install_branches(
        &mut self,
        pane: &RealPaneListing,
        branches: Vec<OpenBranch>,
        by_user: bool,
    ) -> Installed {
        let (Some(rows), Some(folder)) = (
            pane.listing(),
            pane.content_location().and_then(|l| l.as_folder()),
        ) else {
            return Installed::Same;
        };
        let current = self
            .tree
            .frame
            .clone()
            .filter(|f| f.generation == pane.generation());
        let change = match &current {
            Some(frame) if frame.branches.len() == branches.len() => frame
                .branches
                .iter()
                .zip(&branches)
                .map(|(old, new)| old.compare(new))
                .max()
                .unwrap_or(Installed::Same),
            _ => Installed::Moved,
        };
        let known = |frame: &Frame| {
            let mut pairs = frame.branches.iter().zip(&branches);
            pairs.all(|(old, new)| old.key == new.key)
        };
        if let Some(frame) = current.as_ref().filter(|_| change != Installed::Moved) {
            if !known(frame) {
                // Rows, selection, hit boxes and what was painted stay good.
                self.tree.frame = Some(Arc::new(Frame {
                    root: frame.root.clone(),
                    generation: frame.generation,
                    rows: frame.rows.clone(),
                    branches: branches.into_iter().map(Arc::new).collect(),
                    len: frame.len,
                    root_rows: frame.root_rows.clone(),
                    status_rows: frame.status_rows.clone(),
                    open: frame.open,
                }));
            }
            return if self.restore_mark() {
                Installed::Moved
            } else {
                change
            };
        }
        let branches = branches.into_iter().map(Arc::new).collect();
        let next = Arc::new(Frame::new(
            folder.to_path_buf(),
            pane.generation(),
            rows.clone(),
            branches,
        ));
        let moved = next.open > 0 || current.is_some_and(|frame| frame.open > 0);
        let painted = self.tree.painted;
        self.set_frame(Some(next), by_user);
        if !moved {
            // The same rows as before. Nobody asks for a new paint.
            self.tree.painted = painted;
        }
        if self.restore_mark() || moved {
            Installed::Moved
        } else {
            Installed::Same
        }
    }

    /// The pane's own rows changed. Keep the open folders below them.
    pub(super) fn replace_root_rows(&mut self, frame: &Frame, rows: &Snapshot) {
        let next = Frame::new(
            frame.root.clone(),
            frame.generation,
            rows.clone(),
            frame.branches.clone(),
        );
        self.set_frame(Some(Arc::new(next)), false);
    }

    /// Move selection, cursor and scroll to another frame by native path.
    /// `None` goes back to the pane's own rows.
    fn set_frame(&mut self, next: Option<Arc<Frame>>, by_user: bool) {
        self.note_scroll();
        let old = match (&self.tree.frame, &next) {
            (Some(old), _) => old.clone(),
            // No frame yet: the rows are the ones this frame starts from.
            (None, Some(next)) => Arc::new(next.root_only()),
            (None, None) => return,
        };
        let target = next.clone().unwrap_or_else(|| Arc::new(old.root_only()));
        {
            let from = old.projection();
            let to = target.projection();
            let top = self.rows.visible().start;
            let offset = self.rows.scroll - top as f32 * self.rows.row_h;
            if let Some(row) = to.remap_anchor(&from, top) {
                let offset = if to.remap_row(&from, top).is_some() {
                    offset
                } else {
                    0.
                };
                self.rows.scroll = row as f32 * self.rows.row_h + offset;
            }
            let cursor = self.selected.value.cursor();
            self.typeahead.refresh(
                target.len(),
                cursor.and_then(|row| to.remap_anchor(&from, row)),
            );
        }
        self.tree.painted = false;
        self.rows.count = target.len();
        self.rows.scroll = self.rows.clamp_scroll(self.rows.scroll);
        self.hits.clear();
        self.tree.frame = next;
        if let Some(restore) = &mut self.tree.restore {
            restore.scroll = self.rows.scroll;
        }
        if self.selected.pending() {
            // Callers wait for this. The result still counts in old rows.
            self.selected.edit().reset();
            return;
        }
        self.selected
            .remap_with(move |value| remap(value, &old, &target, by_user));
    }

    /// Leave the open folders, for another view or a hidden tab.
    pub(super) fn drop_frame(&mut self) {
        self.set_frame(None, false);
    }

    /// A hidden tab keeps no branch rows, only where the user was in them.
    pub fn park_tree(&mut self) {
        if self.tree.frame.is_none() || self.pending() {
            return;
        }
        let mark = self.mark();
        self.drop_frame();
        self.keep_mark(mark);
    }

    /// Nothing more will load, so an unmatched bookmark has nowhere to go.
    pub fn tree_settled(&mut self) {
        if !self.blocks_listing() {
            self.tree.restore = None;
        }
    }

    /// The scroll and the nested part of the selection. Selected rows of the
    /// pane itself use the ordinary bookmark. A selection over 256 rows keeps
    /// only those.
    pub(super) fn mark(&mut self) -> Option<Mark> {
        self.note_scroll();
        let mut mark = self
            .tree
            .restore
            .take()
            .filter(|restore| restore.revision == self.input_revision)
            .map(|restore| restore.mark)
            .unwrap_or_default();
        if let Some(frame) = self.tree.frame.clone().filter(|frame| frame.open > 0) {
            let projection = frame.projection();
            let name = |row| frame.relative(&projection, row).filter(|name| nested(name));
            let value = &self.selected.value;
            if value.iter().nth(256).is_none() {
                mark.selected.extend(value.iter().filter_map(name));
            }
            // A saved cursor that still waits for its folder. Leaving moved
            // the present one to that folder.
            if mark.cursor.is_none() {
                mark.cursor = value.cursor().and_then(name);
            }
            if mark.top.is_none() {
                let top = self.rows.visible().start;
                let offset = self.rows.scroll - top as f32 * self.rows.row_h;
                mark.top = frame.relative(&projection, top).map(|name| (name, offset));
            }
        }
        (!mark.is_empty()).then_some(mark)
    }

    pub(super) fn keep_mark(&mut self, mark: Option<Mark>) {
        self.tree.restore = mark.filter(|_| self.tree_view()).map(|mark| Restore {
            mark,
            revision: self.input_revision,
            scroll: self.rows.scroll,
        });
    }

    /// Names saved by a tab: the nested ones wait for their folders, and so
    /// does the scroll.
    pub(super) fn keep_tab_mark(&mut self, saved: &mdfile_core::state::PaneState) {
        let s = &saved.selection;
        let mark = Mark {
            selected: s.selected.iter().filter(|n| nested(n)).cloned().collect(),
            cursor: s.cursor.clone().filter(|n| nested(n)),
            top: saved
                .scroll
                .top
                .clone()
                .map(|name| (name, saved.scroll.offset)),
        };
        self.keep_mark((!mark.is_empty()).then_some(mark));
    }

    /// Put unmatched parts of a parked bookmark back into a tab's saved names.
    pub(super) fn merge_mark(&self, state: &mut mdfile_core::state::PaneState) {
        let Some(restore) = &self.tree.restore else {
            return;
        };
        if restore.revision != self.input_revision {
            return;
        }
        let mark = &restore.mark;
        let selection = &mut state.selection;
        if !mark.selected.is_empty() {
            selection.selected = selection
                .selected
                .iter()
                .chain(&mark.selected)
                .cloned()
                .collect();
        }
        if mark.cursor.is_some() {
            selection.cursor = mark.cursor.clone();
        }
        if let Some((name, offset)) = &mark.top {
            state.scroll.top = Some(name.clone());
            state.scroll.offset = *offset;
        }
    }

    fn restore_mark(&mut self) -> bool {
        if self.pending() {
            return false;
        }
        self.note_scroll();
        let Some(mut restore) = self.tree.restore.take() else {
            return false;
        };
        let Some(frame) = self.tree.frame.clone() else {
            self.tree.restore = Some(restore);
            return false;
        };
        if restore.revision != self.input_revision {
            return false;
        }
        let projection = frame.projection();
        let row = |name: &OsString| projection.row_of(&frame.root.join(name));
        let mut found = vec![];
        restore.mark.selected.retain(|name| match row(name) {
            Some(row) => {
                found.push(row);
                false
            }
            None => true,
        });
        let cursor = restore.mark.cursor.as_ref().and_then(row);
        if !found.is_empty() || cursor.is_some() {
            let value = self.selected.edit();
            let keep = value.cursor();
            for row in &found {
                if !value.contains(*row) {
                    value.toggle(*row);
                }
            }
            // Adding a row moves the cursor. Only the saved one may do that.
            match cursor.or(keep) {
                Some(row) => value.set_cursor(row),
                None => {
                    let end = frame.len();
                    value.set_cursor(end);
                    value.remap(|row| (row < end).then_some(row));
                }
            }
        }
        if cursor.is_some() {
            restore.mark.cursor = None;
        }
        let mut moved = !found.is_empty();
        if let Some((name, offset)) = &restore.mark.top
            && let Some(row) = row(name)
        {
            let wanted = row as f32 * self.rows.row_h + offset;
            let scroll = self.rows.clamp_scroll(wanted);
            moved |= scroll != self.rows.scroll;
            self.rows.scroll = scroll;
            if scroll == wanted {
                restore.mark.top = None;
            }
            // Else the rows below it are still to come. `tree_settled` ends it.
        }
        restore.scroll = self.rows.scroll;
        if !restore.mark.is_empty() {
            self.tree.restore = Some(restore);
        }
        moved
    }

    /// A user scroll outranks the saved one. Call before rows move.
    fn note_scroll(&mut self) {
        if let Some(restore) = &mut self.tree.restore
            && restore.scroll != self.rows.scroll
        {
            restore.mark.top = None;
        }
    }

    /// Left edge of the name, below its indent. For the composition window.
    pub(super) fn tree_name_x(&self, row: usize) -> Option<f32> {
        let depth = match &self.tree.frame {
            Some(frame) => frame.projection().row(row)?.depth(),
            None => 0,
        };
        self.tree_view()
            .then(|| self.tree_row_geometry(row, depth).name_x)
    }

    /// An open folder still shows rows from before a failed refresh.
    pub(super) fn tree_error(&self) -> Option<String> {
        let (name, error) = self.tree.frame.as_ref()?.stale()?;
        Some(format!(
            "{}: {error} · Showing previous items · F5 to retry",
            name.to_string_lossy()
        ))
    }

    pub(super) fn tree_status(&self) -> Option<String> {
        let frame = self.tree.frame.as_ref()?;
        let items = |n: usize| {
            format!(
                "{} {}",
                mdshared_app::fmt::count(n as u64),
                if n == 1 { "item" } else { "items" }
            )
        };
        let own = frame.rows.len();
        let mut label = items(own);
        if frame.open > 0 {
            label.push_str(&format!(
                " ({} more shown inside {} open {})",
                mdshared_app::fmt::count((frame.entry_count() - own) as u64),
                frame.open,
                if frame.open == 1 { "folder" } else { "folders" }
            ));
        }
        Some(label)
    }

    /// Selected status rows can only occur while a band is still being drawn.
    pub(super) fn selected_status_rows(&self) -> usize {
        self.tree.frame.as_ref().map_or(0, |frame| {
            frame
                .status_rows
                .iter()
                .filter(|&&row| self.selection().contains(row))
                .count()
        })
    }
}

#[cfg(test)]
impl Details {
    /// `depth:name`, `+` for an open folder. Plain rows before a first frame.
    pub fn tree_rows_for_test(&self) -> Vec<String> {
        let Some(frame) = &self.tree.frame else {
            return vec![];
        };
        let projection = frame.projection();
        (0..projection.len())
            .map(|i| match projection.row(i).unwrap() {
                Row::Entry {
                    entry,
                    depth,
                    expanded,
                    ..
                } => format!(
                    "{depth}:{}{}",
                    entry.name.to_string_lossy(),
                    if expanded { "+" } else { "" }
                ),
                Row::Status { depth, status, .. } => match status {
                    mdfile_core::treelist::Status::Loading => format!("{depth}:…"),
                    mdfile_core::treelist::Status::Failed(text) => format!("{depth}:!{text}"),
                },
            })
            .collect()
    }

    pub fn top_row_for_test(&self) -> usize {
        self.rows.visible().start
    }

    pub fn scroll_for_test(&self) -> f32 {
        self.rows.scroll
    }

    pub fn holds_tree_rows_for_test(&self) -> bool {
        self.tree.frame.is_some()
    }
}

fn remap(value: &mut Selection, old: &Frame, new: &Frame, by_user: bool) {
    let from = old.projection();
    let to = new.projection();
    let cursor = value.cursor();
    let had_rows = !value.is_empty();
    value.remap(|row| to.remap_row(&from, row));
    if value.cursor().is_none()
        && let Some(row) = cursor.and_then(|row| to.remap_anchor(&from, row))
    {
        if by_user && had_rows && value.is_empty() {
            // As in Explorer, closing a folder selects it when it held the
            // selection.
            value.select_only(row);
        } else {
            // A branch that went away on its own moves the cursor only: Enter
            // must not open a folder that nobody chose.
            value.set_cursor(row);
        }
    }
}
