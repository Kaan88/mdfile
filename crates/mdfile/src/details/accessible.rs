//! Virtual list: materialize the viewport and at most one off-screen cursor.
use super::tree::{Toggle, expandable};
use super::*;
use mdfile_core::treelist::{Projection, Row, Status};
use mdshared_ui::a11y::{
    self,
    accesskit::{Action, Node, NodeId, Role},
};
use std::hash::{DefaultHasher, Hash, Hasher};

const LIST: &str = "Details.Items";
const PAGES: [(&str, &str, Action); 2] = [
    ("Details.PreviousPage", "Previous page", Action::ScrollUp),
    ("Details.NextPage", "Next page", Action::ScrollDown),
];

/// Listing generations are pane-local. Namespace interactive nodes by the
/// window's foreground epoch, even when returning to a parked listing.
#[derive(Clone, Copy, Default)]
pub(crate) struct PaneIds(u64);

impl PaneIds {
    pub(crate) fn scope(self, id: NodeId) -> NodeId {
        if self.0 == 0 {
            id
        } else {
            a11y::item_id(id, self.0 as usize)
        }
    }
}

const HEADERS: [&str; 4] = [
    "Details.Name",
    "Details.Modified",
    "Details.Type",
    "Details.Size",
];

/// A nested row is named by its folder too. Two open folders can hold the
/// same name.
fn tree_row_id(
    list: NodeId,
    pane: Option<&RealPaneListing>,
    projection: &Projection<'_>,
    i: usize,
) -> NodeId {
    let mut h = DefaultHasher::new();
    pane.map(|pane| pane.generation().get()).hash(&mut h);
    match projection.row(i) {
        Some(Row::Entry {
            directory, entry, ..
        }) => (directory, entry.name).hash(&mut h),
        Some(Row::Status { directory, .. }) => (directory, "status").hash(&mut h),
        None => i.hash(&mut h),
    }
    a11y::item_id(list, h.finish() as usize)
}

fn row_id(list: NodeId, pane: Option<&RealPaneListing>, i: usize) -> NodeId {
    let mut h = DefaultHasher::new();
    if let Some(pane) = pane
        && let Some(row) = pane.row(i)
    {
        pane.generation().get().hash(&mut h);
        row.name.hash(&mut h);
    } else {
        i.hash(&mut h)
    }
    a11y::item_id(list, h.finish() as usize)
}

impl Details {
    pub(crate) fn pane_ids(&self) -> PaneIds {
        PaneIds(self.owner)
    }

    fn id(&self, author: &str) -> NodeId {
        self.pane_ids().scope(a11y::id(author))
    }

    /// Whether a node is one of this pane's, whatever can be done with it.
    pub fn owns_node(&self, pane: Option<&RealPaneListing>, target: NodeId) -> bool {
        self.id(LIST) == target
            || self.is_header(target)
            || self.paging(target).is_some()
            || pane.is_some_and(|pane| self.row_of_node(pane, target).is_some())
    }

    fn paging(&self, target: NodeId) -> Option<Action> {
        PAGES
            .iter()
            .find(|(id, _, _)| self.id(id) == target)
            .map(|item| item.2)
    }

    /// During quiet Back travel the header can already own focus, but
    /// previous rows and sort actions are not available until commit.
    pub fn pending_header(&self, tree: &mut a11y::Tree) -> Option<(NodeId, NodeId)> {
        let k = self.header_focus?;
        let id = self.id(HEADERS[k]);
        let cell = a11y::clip(self.table.cell(self.grid(self.header), k), self.header)?;
        let mut node = Node::new(Role::ColumnHeader);
        node.set_label(self.table.columns()[k].title.clone());
        node.set_bounds(a11y::bounds(cell));
        tree.add(id, node);
        Some((id, id))
    }

    pub fn action_takes_focus(&self, req: &a11y::accesskit::ActionRequest) -> bool {
        matches!(req.action, Action::Focus | Action::Click)
            && self.paging(req.target_node).is_none()
    }

    fn page_offset(&self, action: Action) -> f32 {
        let delta = (self.rows.view - self.rows.row_h).max(self.rows.row_h);
        self.rows.clamp_scroll(
            self.rows.scroll
                + if action == Action::ScrollDown {
                    delta
                } else {
                    -delta
                },
        )
    }

    pub(super) fn is_header(&self, target: NodeId) -> bool {
        HEADERS.iter().any(|author| self.id(author) == target)
    }

    fn accessible_rows(&self) -> impl Iterator<Item = usize> {
        // Both the served tree and action validation use this same prefix.
        let count = if self.provisional {
            self.painted_stream.map_or(0, |rows| rows.count)
        } else {
            self.rows.count
        };
        let mut visible = self
            .grid
            .shown
            .as_ref()
            .map_or_else(|| self.rows.visible(), |g| g.visible_range());
        visible.end = visible.end.min(count);
        let extra = self
            .selection()
            .cursor()
            .filter(|i| *i < count && !visible.contains(i));
        visible.chain(extra)
    }

    /// The interactive row behind a node, in this frame's order.
    fn row_of_node(&self, pane: &RealPaneListing, target: NodeId) -> Option<usize> {
        let list = self.id(LIST);
        let frame = self.tree.frame.as_ref();
        let projection = frame.map(|frame| frame.projection());
        self.accessible_rows()
            .filter(|&i| !self.is_status_row(i))
            .find(|&i| {
                target
                    == match &projection {
                        Some(projection) => tree_row_id(list, Some(pane), projection, i),
                        None => row_id(list, Some(pane), i),
                    }
            })
    }

    /// Expand or Collapse for a node, when it would change something.
    fn node_toggle(
        &self,
        pane: &RealPaneListing,
        target: NodeId,
        action: Action,
    ) -> Option<Toggle> {
        let open = match action {
            Action::Expand => true,
            Action::Collapse => false,
            _ => return None,
        };
        let row = self.row_of_node(pane, target)?;
        let projection = self.tree.frame.as_ref()?.projection();
        let Row::Entry {
            entry, expanded, ..
        } = projection.row(row)?
        else {
            return None;
        };
        (!self.dimmed && expanded != open && expandable(&entry)).then_some(Toggle {
            path: projection.path_at(row)?,
            open,
        })
    }

    fn tree_node(&self, projection: &Projection<'_>, i: usize) -> Option<Node> {
        Some(match projection.row(i)? {
            Row::Entry {
                entry,
                depth,
                expanded,
                ..
            } => {
                let mut row = Node::new(Role::TreeItem);
                row.set_label(entry.name.to_string_lossy().as_ref());
                row.set_level(depth);
                if expandable(&entry) {
                    row.set_expanded(expanded);
                    if !self.dimmed {
                        row.add_action(if expanded {
                            Action::Collapse
                        } else {
                            Action::Expand
                        });
                    }
                }
                row
            }
            Row::Status { depth, status, .. } => {
                let mut row = Node::new(Role::Label);
                row.set_label(match status {
                    Status::Loading => "Loading…",
                    Status::Failed(message) => message,
                });
                row.set_level(depth);
                row
            }
        })
    }

    pub fn nodes(&self, tree: &mut a11y::Tree, pane: Option<&RealPaneListing>) -> (NodeId, NodeId) {
        let list = self.id(LIST);
        let mut focus = list;
        let mut children = vec![];
        let grid = self.grid.shown.as_ref();
        let body = grid.map_or(self.body, |g| g.area());
        for (k, author) in HEADERS.iter().enumerate().filter(|_| grid.is_none()) {
            let id = self.id(author);
            let col = &self.table.columns()[k];
            let mut label = col.title.clone();
            if let Some(view) = pane.and_then(|p| p.displayed_view())
                && view.sort.column == SORT[k]
                && col.sortable
            {
                label.push_str(if view.sort.descending {
                    ", descending"
                } else {
                    ", ascending"
                });
            }
            let cell = self.table.cell(self.grid(self.header), k);
            let mut node = a11y::button(&label, author, cell, !col.sortable || self.dimmed);
            if let Some(r) = a11y::clip(cell, self.header) {
                node.set_bounds(a11y::bounds(r));
            } else {
                node.clear_bounds();
            }
            if self.header_focus == Some(k) {
                focus = id;
            }
            tree.add(id, node);
            children.push(id);
        }
        let mut ids = vec![];
        let frame = self.tree.frame.as_ref();
        let projection = frame.map(|frame| frame.projection());
        for i in self.accessible_rows() {
            let (id, mut row) = if let Some(projection) = &projection {
                let Some(row) = self.tree_node(projection, i) else {
                    continue;
                };
                (tree_row_id(list, pane, projection, i), row)
            } else {
                let mut row = Node::new(if self.tree_view() {
                    Role::TreeItem
                } else {
                    Role::ListBoxOption
                });
                if let Some(entry) = pane.and_then(|p| p.row(i)) {
                    row.set_label(entry.name.to_string_lossy().as_ref());
                }
                (row_id(list, pane, i), row)
            };
            let rect = grid.map_or_else(|| self.rows.rect(self.body, i), |g| g.cell(i));
            if let Some(r) = a11y::clip(rect, body) {
                row.set_bounds(a11y::bounds(r));
            }
            if self.is_status_row(i) {
                tree.add(id, row);
                ids.push(id);
                continue;
            }
            row.set_position_in_set(i);
            row.set_selected(self.selection().contains(i));
            row.add_action(Action::Click);
            row.add_action(Action::Focus);
            row.add_action(Action::ScrollIntoView);
            if self.header_focus.is_none() && self.selection().cursor() == Some(i) {
                focus = id;
            }
            tree.add(id, row);
            ids.push(id);
        }
        let mut node = Node::new(if self.tree_view() {
            Role::Tree
        } else {
            Role::ListBox
        });
        let count = frame.map_or(self.rows.count, |frame| frame.entry_count());
        node.set_label(format!("{count} items"));
        node.set_author_id(LIST);
        node.set_bounds(a11y::bounds(body));
        node.set_multiselectable();
        node.set_size_of_set(self.rows.count);
        if self.dimmed {
            node.set_read_only();
            node.add_action(Action::ScrollUp);
            node.add_action(Action::ScrollDown);
        }
        node.add_action(Action::Focus);
        node.set_children(ids);
        tree.add(list, node);
        children.push(list);
        // accesskit_windows 0.35 does not expose container scroll actions
        // through UIA. Give each half of the scrollbar an Invoke alternative.
        if self.dimmed
            && let Some((track, _)) = self.track()
        {
            for (i, (author, label, action)) in PAGES.into_iter().enumerate() {
                let id = self.id(author);
                let h = track.h / 2.;
                let mut node = Node::new(Role::Button);
                node.set_label(label);
                node.set_author_id(author);
                node.set_bounds(a11y::bounds(Rect {
                    h,
                    y: track.y + i as f32 * h,
                    ..track
                }));
                if self.page_offset(action) == self.rows.scroll {
                    node.set_disabled();
                } else {
                    node.add_action(Action::Click);
                }
                tree.add(id, node);
                children.push(id);
            }
        }
        // The same for every tab, but not for the two panes of one.
        let container = match self.owner >> 32 {
            0 => a11y::id("Details"),
            split => a11y::item_id(a11y::id("Details"), split as usize),
        };
        let area = Rect {
            h: self.body.bottom() - self.header.y,
            ..self.header
        };
        let label = if grid.is_some() {
            "Grid"
        } else if self.tree_view() {
            "Tree"
        } else {
            "Details"
        };
        tree.add(container, a11y::group(label, "Details", area, children));
        (container, focus)
    }

    pub(super) fn accepts(&self, pane: &RealPaneListing, target: NodeId, action: Action) -> bool {
        if self.grid_transition(pane) || (self.grid.shown.is_some() && self.is_header(target)) {
            return false;
        }
        if let Some(direction) = self.paging(target) {
            return self.dimmed
                && action == Action::Click
                && self.track().is_some()
                && self.page_offset(direction) != self.rows.scroll;
        }
        let list = self.id(LIST);
        if target == list {
            return action == Action::Focus
                || (self.dimmed && matches!(action, Action::ScrollUp | Action::ScrollDown));
        }
        if let Some(k) = HEADERS.iter().position(|s| self.id(s) == target) {
            return !self.dimmed
                && self.table.columns()[k].sortable
                && matches!(action, Action::Click | Action::Focus);
        }
        match action {
            Action::Click | Action::Focus | Action::ScrollIntoView => {
                self.row_of_node(pane, target).is_some()
            }
            _ => self.node_toggle(pane, target, action).is_some(),
        }
    }

    pub(super) fn action(
        &mut self,
        pane: &mut RealPaneListing,
        target: NodeId,
        action: Action,
        now: Instant,
    ) -> bool {
        if !self.accepts(pane, target, action) {
            return false;
        }
        let list = self.id(LIST);
        if let Some(k) = HEADERS.iter().position(|s| self.id(s) == target) {
            self.focus_column(k);
            if action == Action::Click {
                pane.toggle_sort(SORT[k], now);
            }
        } else if let Some(direction) = self.paging(target) {
            self.rows.scroll = self.page_offset(direction);
            return true;
        } else if target == list {
            if matches!(action, Action::ScrollUp | Action::ScrollDown) {
                self.rows.scroll = self.page_offset(action);
                return true;
            }
            self.focus_rows();
        } else if let Some(toggle) = self.node_toggle(pane, target, action) {
            // The control stays where it is; only the rows below it move.
            self.tree.toggle = Some(toggle);
            return true;
        } else {
            let Some(i) = self.row_of_node(pane, target) else {
                return false;
            };
            self.rows.scroll = self.rows.reveal(i);
            let moved = self.reveal_grid(i);
            if action == Action::ScrollIntoView {
                if moved {
                    self.grid_scrolled(pane);
                }
                return true;
            }
            self.focus_rows();
            if action == Action::Click {
                self.reveal(i);
            } else {
                self.selected.edit().set_cursor(i);
            }
        }
        self.keyboard = true;
        self.typeahead.reset();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actions_focus_without_selecting_and_only_invoke_sortable_headers() {
        use crate::details::tests::{Fixture, finish};
        let root = Fixture::new("accessible");
        for name in ["a", "b"] {
            std::fs::write(root.0.join(name), []).unwrap();
        }
        let (mut pane, rx) = root.pane();
        let mut d = Details::new(Skin::look_a());
        finish(&mut d, &mut pane, &rx);
        let now = Instant::now();
        let a = row_id(d.id(LIST), Some(&pane), 0);
        let b = row_id(d.id(LIST), Some(&pane), 1);
        assert!(d.action(&mut pane, a, Action::Click, now));
        assert!(d.action(&mut pane, b, Action::Focus, now));
        assert_eq!(d.selection().single(), Some(0));
        assert_eq!(d.selection().cursor(), Some(1));
        d.focus_column(1);
        assert!(d.action(&mut pane, a, Action::ScrollIntoView, now));
        assert_eq!(d.header_focus, Some(1));
        assert_eq!(d.selection().cursor(), Some(1));
        assert!(!d.action(&mut pane, a11y::id(HEADERS[2]), Action::Click, now));
        assert!(d.action(&mut pane, a11y::id(HEADERS[3]), Action::Click, now));
        assert_eq!(pane.sort().column, Column::Size);
    }
    #[test]
    fn bounds_tree_for_100k_and_keeps_offscreen_cursor() {
        let mut d = Details::new(Skin::look_a());
        d.layout((1280., 800.), 100_000);
        d.selected.edit().select_only(99_999);
        let root = a11y::id("window");
        let mut tree = a11y::Tree::new(root);
        tree.begin();
        let (group, focus) = d.nodes(&mut tree, None);
        tree.add(root, a11y::window("mdfile", 1., vec![group]));
        let update = tree.end(focus);
        assert_eq!(update.nodes.len(), d.rows.visible().len() + 8);
        assert_eq!(focus, row_id(d.id(LIST), None, 99_999));
        let node = |id| &update.nodes.iter().find(|(k, _)| *k == id).unwrap().1;
        assert_eq!(node(focus).is_selected(), Some(true));
        assert_eq!(node(a11y::id(LIST)).size_of_set(), Some(100_000));
    }
}
