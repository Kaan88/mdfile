//! Window-local Details state. All row indices refer to the currently displayed order.
#[cfg(feature = "a11y")]
mod accessible;
#[cfg(feature = "a11y")]
pub(crate) use accessible::PaneIds;
mod commands;
mod jump;
#[cfg(feature = "measure-m1")]
mod measurement;
mod paint;
mod preview;
mod remap;
mod tree;
pub(crate) use tree::{Content, Installed, OpenBranch, Toggle};
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod tree_live_tests;
#[cfg(test)]
mod tree_tests;
mod widths;

use crate::skin::Skin;
use mdfile_core::clipboard::Marks;
use mdfile_core::listing::{Column, ListingUpdate, PanePhase, real::RealPaneListing};
use mdfile_core::{session::View, state::ScrollState};
use mdshared_ui::{
    cursor::{self, Cursor},
    gfx::Rect,
    host::{Button, Event, KeyPress},
    keys::{self, KeyName, Mods},
    rows::{Nav, Rows},
    scroll,
    select::{Marquee, Selection, TypeAhead},
    table::{HeaderHit, Table},
};
use std::{collections::HashSet, ffi::OsString, sync::Arc, time::Instant};

const SORT: [Column; 4] = [Column::Name, Column::Modified, Column::Kind, Column::Size];

pub struct InputEffect {
    pub redraw: bool,
    pub accepted: bool,
    pub reschedule: bool,
    /// Only live input can hand a file to the app. Never replay an external action.
    pub file: Option<Activation>,
}

#[derive(PartialEq)]
enum InputOutcome {
    Ignored,
    Accepted,
    QueueFull,
}

pub(crate) struct SavedScroll {
    source: View,
    position: ScrollState,
}

impl SavedScroll {
    // Only the native name crosses views. Table pixels, Grid cell fractions
    // and absolute fallback coordinates have different units.
    fn into_view(self, view: View) -> ScrollState {
        if (self.source == View::Grid) == (view == View::Grid) {
            self.position
        } else {
            ScrollState {
                top: self.position.top,
                ..Default::default()
            }
        }
    }
}

pub struct Bookmark {
    pub show_hidden: bool,
    scroll: SavedScroll,
    keyboard: bool,
    selected: remap::Saved,
    tree: Option<tree::Mark>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Activation {
    owner: u64,
    pointer_epoch: Option<u64>,
    generation: mdfile_core::listing::Generation,
    /// Set for a row inside an open Tree folder.
    pub directory: Option<std::path::PathBuf>,
    pub name: std::ffi::OsString,
    pub kind: mdshared_app::dirlist::Kind,
}
impl Activation {
    fn at(pane: &RealPaneListing, row: Option<usize>) -> Option<Self> {
        if pane.is_showing_previous() || matches!(pane.phase(), PanePhase::Disconnected { .. }) {
            return None;
        }
        let entry = pane.row(row?)?;
        if entry.kind == mdshared_app::dirlist::Kind::File
            && (!matches!(pane.phase(), PanePhase::Ready { .. }) || pane.view_pending())
        {
            return None;
        }
        Some(Self {
            owner: 0,
            pointer_epoch: None,
            generation: pane.generation(),
            directory: None,
            name: entry.name.into(),
            kind: entry.kind,
        })
    }
    pub fn matches(&self, pane: &RealPaneListing, row: Option<usize>) -> bool {
        Self::at(pane, row).is_some_and(|entry| {
            self.generation == entry.generation
                && self.directory.is_none()
                && self.kind == entry.kind
                && self.name == entry.name
        })
    }
}
/// Where this pane lies in the window, besides its left edge. Zero for a tab that is not split.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Inset {
    /// The pane's own strip above it.
    pub top: f32,
    /// What the other pane takes at the right.
    pub right: f32,
}

struct FirstPress {
    item: Activation,
    point: (f32, f32),
    released: bool,
}

struct DeferredInput {
    header_only: bool,
    event: Event,
    mods: Mods,
    at: Instant,
    double: Option<Activation>,
    focus_epoch: u64,
    header: Option<usize>,
}

pub struct Details {
    owner: u64,
    inset: Inset,
    /// Another pane has the focus, and with it the status bar.
    quiet: bool,
    pub(super) stream_scroll: Option<SavedScroll>,
    reveal_pending: bool,
    input_revision: u64,
    replay_claimed_rows: bool,
    composing: bool,
    open: Option<Activation>,
    first: Option<FirstPress>,
    skin: Skin,
    header: Rect,
    body: Rect,
    dimmed: bool,
    previous_viewport: bool,
    status: Rect,
    table: Table,
    widths: widths::Widths,
    moved_edge: Option<usize>,
    rows: Rows,
    selected: remap::Selected,
    provisional: bool,
    // Streaming batches append without changing the existing row identities.
    // Keep hit testing on the last covered viewport until its replacement draws.
    painted_stream: Option<Rows>,
    typeahead: jump::Jump,
    replay: Vec<DeferredInput>,
    pointer_epoch: u64,
    focus_epoch: u64,
    grid: preview::Preview,
    tree: tree::Tree,
    /// What is cut to the clipboard, in any folder.
    cut: Option<Arc<Marks>>,
    preview_count: Option<usize>,
    pointer: (f32, f32),
    keyboard: bool,
    header_focus: Option<usize>,
    title_down: Option<usize>,
    thumb: Option<f32>,
    across: f32,
    hthumb: Option<f32>,
    marquee: Marquee,
    additive_preview: Option<Selection>,
    // Hover can clear on pointer leave while a captured band keeps scrolling.
    band_pointer: (f32, f32),
    deferred: Option<(Option<usize>, Mods)>,
    // Measured icon/name rectangles for just the last painted viewport.
    hits: Vec<(usize, Rect, Rect)>,
    #[cfg(feature = "measure-m1")]
    painted_files: usize,
}

/// The names in the folder on show that are cut.
fn cut_here<'a>(marks: &'a Marks, pane: &RealPaneListing) -> Option<&'a HashSet<OsString>> {
    marks.folder(&pane.content_location()?.as_folder()?.to_path_buf())
}

impl Details {
    pub fn set_cut(&mut self, marks: Option<&Arc<Marks>>) {
        self.cut = marks.cloned();
    }

    pub fn composing(&self) -> bool {
        self.composing
    }

    pub fn background_folder(
        &self,
        pane: &RealPaneListing,
    ) -> Option<mdfile_core::location::FolderPath> {
        if self.captured()
            || self.blocks_listing()
            || self.grid_transition(pane)
            || pane.view_pending()
            || !matches!(pane.phase(), PanePhase::Ready { .. })
        {
            return None;
        }
        let item = self.item(pane, self.activation_row())?;
        if item.kind != mdshared_app::dirlist::Kind::Folder {
            return None;
        }
        item.folder(pane.content_location()?.as_folder()?)
    }

    // Column geometry and its single persistence worker belong to the window.
    pub fn exchange_tab(&mut self, mut next: Self) -> Self {
        next.owner = self.owner.checked_add(1).expect("tab epochs exhausted");
        std::mem::swap(&mut self.widths, &mut next.widths);
        std::mem::swap(&mut self.table, &mut next.table);
        std::mem::replace(self, next)
    }

    /// The other half of a split tab. Its nodes and gestures never share an identity with the
    /// ones of a pane made earlier: `serial` is new for every split.
    pub fn for_split(&self, serial: u32) -> Self {
        let mut other = Self::new(self.skin);
        other.owner = u64::from(serial) << 32;
        other.copy_columns(self);
        other
    }

    /// Column widths belong to the window, so both panes show the same ones.
    pub fn copy_columns(&mut self, from: &Self) {
        let differ = |(a, b): (&mdshared_ui::table::Column, &mdshared_ui::table::Column)| {
            a.width != b.width || a.flex != b.flex
        };
        let mut columns = self.table.columns().iter().zip(from.table.columns());
        if columns.any(differ) {
            self.table = from.table.clone();
            self.table.release();
            self.table.layout(self.body.w);
        }
    }

    /// The one worker that saves the widths follows the pane that has the focus.
    pub fn take_widths(&mut self, from: &mut Self) {
        std::mem::swap(&mut self.widths, &mut from.widths);
    }

    #[cfg(test)]
    pub fn header_edge_for_test(&self, k: usize) -> f32 {
        self.table.cell(self.grid(self.header), k).right()
    }

    pub fn left(&self) -> f32 {
        self.skin.sidebar_w
    }

    pub fn inset(&self) -> Inset {
        self.inset
    }

    pub fn place(&mut self, inset: Inset, quiet: bool) {
        self.quiet = quiet;
        if self.inset != inset {
            self.invalidate_coordinates();
            self.inset = inset;
        }
    }

    pub fn suspend(&mut self) {
        self.grid.valid = false;
        self.blur();
        self.clear_hover();
        self.hits.clear();
        self.header_focus = None;
        self.replay_claimed_rows = false;
    }

    pub fn settle_hidden(&mut self, pane: &mut RealPaneListing, now: Instant) -> bool {
        // blur removed Enter, double clicks and incomplete gestures. Finish
        // completed edits in their old focus epoch on the original snapshot.
        self.tick(pane, now);
        self.open = None;
        self.tree.toggle = None;
        if self.defer_departure() {
            return false;
        }
        self.park_tree();
        !self.pending()
    }

    pub fn release_worker(&mut self) -> bool {
        self.selected.release_worker()
    }

    #[cfg(test)]
    pub fn has_worker(&self) -> bool {
        self.selected.has_worker()
    }

    // Bound synchronous copies for duplicate/reopen. Live tabs use the full
    // selection; eviction uses History's packed, worker-backed bookmark.
    pub fn tab_state(
        &self,
        pane: &RealPaneListing,
        tab: mdfile_core::session::Tab,
    ) -> mdfile_core::state::PaneState {
        use mdfile_core::state::{PaneState, SelectionState, TabDescriptor};
        let name = |i| self.row_name(pane, i);
        let selection = &self.selected.value;
        let selected = if selection.iter().nth(256).is_none() {
            selection.iter().filter_map(name).collect()
        } else {
            Default::default()
        };
        let scroll = self.save_scroll(pane).into_view(tab.view);
        let mut state = PaneState {
            descriptor: TabDescriptor::Folder(tab),
            activation_blocked: false,
            requires_refresh: false,
            selection: SelectionState {
                selected,
                cursor: selection.cursor().and_then(name),
                anchor: selection.anchor().and_then(name),
            },
            scroll,
        };
        self.merge_mark(&mut state);
        state
    }

    fn save_scroll(&self, pane: &RealPaneListing) -> SavedScroll {
        if !self.provisional
            && let Some(position) = self.grid_position(pane)
        {
            return SavedScroll {
                source: View::Grid,
                position,
            };
        }
        let top = self.row_name(pane, self.rows.visible().start);
        self.table_scroll(top.as_deref())
    }

    fn table_scroll(&self, name: Option<&std::ffi::OsStr>) -> SavedScroll {
        let top = self.rows.visible().start;
        SavedScroll {
            // Provisional rows and Tree fallback both use table geometry.
            source: View::Details,
            position: ScrollState {
                top: name.map(ToOwned::to_owned),
                offset: self.rows.scroll - top as f32 * self.rows.row_h,
                vertical: self.rows.scroll,
                horizontal: self.across,
            },
        }
    }

    pub fn restore_scroll(&mut self, pane: &RealPaneListing, saved: SavedScroll) {
        self.apply_scroll(pane, &saved.into_view(self.view()));
    }

    fn apply_scroll(&mut self, pane: &RealPaneListing, scroll: &ScrollState) {
        let Some(rows) = pane.listing() else { return };
        let Some(folder) = pane.content_location().and_then(|l| l.as_folder()) else {
            return;
        };
        let path = folder.to_path_buf();
        let row = |name: &std::ffi::OsString| rows.row_of(&path.join(name));
        // A row inside an open folder comes back later. Start at its folder.
        let top = scroll.top.as_ref().and_then(|name| {
            row(name).or_else(|| {
                let folder = std::path::Path::new(name).components().next()?;
                row(&folder.as_os_str().to_owned())
            })
        });
        if self.grid_view() {
            self.restore_grid(scroll, top);
        } else {
            let y = top.map_or(scroll.vertical, |i| {
                i as f32 * self.rows.row_h + scroll.offset
            });
            self.rows.scroll = self.rows.clamp_scroll(y);
            self.scroll_x(scroll.horizontal);
        }
    }

    pub fn restore_tab(&mut self, pane: &RealPaneListing, saved: &mdfile_core::state::PaneState) {
        self.apply_scroll(pane, &saved.scroll);
        let Some(rows) = pane.listing() else { return };
        let Some(folder) = pane.content_location().and_then(|l| l.as_folder()) else {
            return;
        };
        let path = folder.to_path_buf();
        let row = |name: &std::ffi::OsString| rows.row_of(&path.join(name));
        let s = &saved.selection;
        let selection = self.selected.edit();
        selection.reset();
        if let Some(anchor) = s.anchor.as_ref().and_then(row) {
            selection.select_only(anchor);
            selection.clear();
        }
        for i in s.selected.iter().filter_map(row) {
            selection.toggle(i);
        }
        // A deleted cursor must not authorize Enter on another selected row.
        let cursor = s.cursor.as_ref().and_then(row);
        selection.set_cursor(cursor.unwrap_or(rows.len()));
        if cursor.is_none() {
            selection.remap(|i| (i < rows.len()).then_some(i));
        }
        self.keep_tab_mark(saved);
    }

    pub fn new(skin: Skin) -> Self {
        let empty = Rect::new(0., 0., 0., 0.);
        let mut result = Self {
            owner: 0,
            inset: Inset::default(),
            quiet: false,
            stream_scroll: None,
            reveal_pending: false,
            input_revision: 0,
            replay_claimed_rows: false,
            composing: false,
            open: None,
            first: None,
            skin,
            header: empty,
            body: empty,
            dimmed: false,
            previous_viewport: false,
            status: empty,
            table: widths::table(skin),
            widths: Default::default(),
            moved_edge: None,
            rows: Rows::new(skin.row_h, 0., 0),
            selected: Default::default(),
            provisional: false,
            painted_stream: None,
            typeahead: Default::default(),
            replay: vec![],
            pointer_epoch: 0,
            focus_epoch: 0,
            grid: Default::default(),
            tree: Default::default(),
            cut: None,
            preview_count: None,
            pointer: (-1., -1.),
            keyboard: false,
            header_focus: None,
            title_down: None,
            thumb: None,
            across: 0.,
            hthumb: None,
            marquee: Default::default(),
            additive_preview: None,
            band_pointer: (-1., -1.),
            deferred: None,
            hits: vec![],
            #[cfg(feature = "measure-m1")]
            painted_files: 0,
        };
        result.layout((skin.window_default_w, skin.window_default_h), 0);
        result
    }

    pub fn start(&mut self, wake: impl FnOnce() + Send + 'static) {
        if std::env::var_os("MDFILE_NO_STATE").is_some() {
            return;
        }
        if let Some(dir) = mdshared_app::settings::data_dir("mdfile") {
            self.widths.start(dir.join("details.ini"), wake);
        }
    }

    pub fn loaded(&mut self) -> bool {
        let changed = self.table.dragging().is_none() && self.widths.apply(&mut self.table);
        if changed {
            self.invalidate_coordinates();
        }
        changed
    }

    // Reflow is not a focus change. Keep keyboard edits in order, including
    // the boundary between previously blurred input and newly queued keys.
    fn invalidate_coordinates(&mut self) {
        self.grid.valid = false;
        self.pointer_epoch = self.pointer_epoch.wrapping_add(1);
        let mut discarded = false;
        self.replay.retain(|input| {
            let event = &input.event;
            let pointer = matches!(
                event,
                Event::Press { .. }
                    | Event::Release { .. }
                    | Event::PointerMove { .. }
                    | Event::Wheel { .. }
            );
            discarded |= pointer;
            // Enter following a discarded click could now open another item.
            !pointer
                && !(discarded && matches!(event,Event::Key(k) if k.name==Some(KeyName::Enter)))
        });
        self.cancel();
        self.hits.clear();
        self.clear_hover();
    }

    #[cfg(feature = "measure-m1")]
    pub fn widths_started(&self) -> bool {
        self.widths.started()
    }

    pub fn close(&mut self) -> std::io::Result<()> {
        self.blur();
        self.widths.close().map_err(std::io::Error::other)
    }

    #[cfg(test)]
    pub fn reserve(&mut self, size: (f32, f32), sidebar: f32, count: usize) {
        self.reserve_below(size, sidebar, count, false);
    }

    pub fn reserve_below(&mut self, size: (f32, f32), sidebar: f32, count: usize, lost: bool) {
        let count = self.tree_len().unwrap_or(count);
        let resized = self.dimmed != lost
            || self.skin.sidebar_w != sidebar
            || (self.status.w, self.status.bottom()) != size;
        let cursor = self
            .selection()
            .cursor()
            .filter(|row| self.rows.visible().contains(row));
        if resized {
            self.invalidate_coordinates();
        }
        self.skin.sidebar_w = sidebar;
        self.layout_below(size, count, if lost { self.skin.page_banner } else { 0. });
        if resized {
            if let Some(k) = self.header_focus {
                self.focus_column(k);
            }
            if let Some(row) = cursor.filter(|i| *i < count) {
                self.rows.scroll = self.rows.reveal(row);
            }
        }
    }

    pub fn header_active(&self) -> bool {
        self.header_focus.is_some()
    }

    pub fn focus(&mut self, header: bool) {
        self.keyboard = true;
        if header && !self.grid_view() {
            self.focus_column(0)
        } else {
            self.focus_rows()
        }
    }

    pub fn layout(&mut self, (w, h): (f32, f32), count: usize) {
        self.layout_below((w, h), count, 0.);
    }

    pub fn pane_rect(&self, (w, h): (f32, f32)) -> Rect {
        let s = self.skin;
        let y = s.bar_rect(w).bottom() + self.inset.top;
        Rect::new(
            s.sidebar_w,
            y,
            (w - s.sidebar_w - self.inset.right).max(0.),
            (h - y - s.status_h).max(0.),
        )
    }

    pub fn layout_below(&mut self, (w, h): (f32, f32), count: usize, banner: f32) {
        let s = self.skin;
        let pane = self.pane_rect((w, h));
        self.dimmed = banner > 0.;
        self.status = Rect::new(0., h - s.status_h, w, s.status_h);
        let x = pane.x + s.row_inset;
        self.header = Rect::new(
            x,
            pane.y + banner,
            (pane.right() - x - s.row_inset).max(0.),
            s.header_h,
        );
        let y = self.header.bottom() + s.rows_pad;
        self.body = Rect::new(
            x,
            y,
            self.header.w,
            (self.status.y - y - s.rows_pad).max(0.),
        );
        self.rows.count = self.tree_len().unwrap_or(count);
        self.table.layout(self.body.w);
        self.scroll_x(self.across);
        if let Some((track, _)) = self.horizontal() {
            self.body.h = (track.y - self.body.y).max(0.);
        }
        self.rows.view = self.body.h;
        self.rows.scroll = self.rows.clamp_scroll(self.rows.scroll);
    }

    fn horizontal(&self) -> Option<(Rect, Rect)> {
        let full = Rect {
            h: self.status.y - self.skin.rows_pad - self.body.y,
            ..self.body
        };
        scroll::hscrollbar(full, self.table.width(), self.body.w, self.across)
    }

    fn scroll_x(&mut self, x: f32) {
        self.across = x.clamp(0., (self.table.width() - self.body.w).max(0.));
    }

    fn grid(&self, rect: Rect) -> Rect {
        Rect {
            x: rect.x - self.across,
            ..rect
        }
    }

    fn focus_column(&mut self, k: usize) {
        self.header_focus = Some(k);
        let span = self.table.spans()[k];
        let right = span.x + span.w - self.header.w;
        self.scroll_x(if k == 3 && span.w > self.header.w {
            right
        } else {
            self.across.max(right).min(span.x)
        });
    }

    pub(crate) fn focus_rows(&mut self) {
        self.header_focus = None;
        self.scroll_x(0.);
    }

    // Once the user actually moves a divider, the columns preceding it
    // must not absorb its motion. Only Name has flex in this layout.
    fn resize(&mut self, k: usize, change: impl FnOnce(&mut Table) -> bool) -> bool {
        let name = self.table.spans()[0].w;
        if !change(&mut self.table) {
            return false;
        }
        if k != 0 && self.table.columns()[0].flex > 0. {
            self.table.set_width(0, name);
        }
        true
    }

    fn drag(&mut self, x: f32) -> bool {
        if let Some(k) = self.table.dragging()
            && self.resize(k, |table| table.drag(x))
        {
            self.moved_edge = Some(k);
            return true;
        }
        false
    }

    fn band_area(&self) -> Rect {
        Rect {
            w: self.body.w - self.track().map_or(0., |(track, _)| track.w),
            ..self.body
        }
    }

    fn hovered_row(&self) -> Option<usize> {
        self.rows
            .row_at(self.band_area(), self.pointer.0, self.pointer.1)
    }

    pub fn clear_hover(&mut self) -> bool {
        let old = self.hover();
        self.pointer = (-1., -1.);
        old != self.hover()
    }

    fn track(&self) -> Option<(Rect, Rect)> {
        self.rows.thumb(Rect {
            w: self.header.w,
            ..self.body
        })
    }

    pub fn depart(&mut self, pane: &RealPaneListing) -> Option<Bookmark> {
        let rows = pane.listing()?;
        let scroll = self.save_scroll(pane);
        let tree = self.mark();
        let selected = match &self.tree.frame {
            Some(frame) => self
                .selected
                .save_rows(remap::SaveRows::Tree(frame.clone())),
            None => self.selected.save(rows),
        };
        Some(Bookmark {
            show_hidden: pane.show_hidden(),
            scroll,
            keyboard: self.keyboard,
            selected,
            tree,
        })
    }

    pub fn depart_stream(
        &mut self,
        rows: mdfile_core::listing::StreamRows,
        show_hidden: bool,
    ) -> Bookmark {
        let top = self.rows.visible().start;
        // Don't substitute a pre-remap cursor for an unresolved user edit.
        if self.blocks_listing() {
            self.selected.edit().reset();
        }
        Bookmark {
            show_hidden,
            scroll: self.table_scroll(rows.name(top)),
            keyboard: self.keyboard,
            selected: self.selected.save_rows(remap::SaveRows::Stream(rows)),
            tree: None,
        }
    }

    pub fn restore(&mut self, pane: &RealPaneListing, saved: Bookmark) {
        self.reset_for_target(pane.row_count());
        let Some(rows) = pane.listing() else { return };
        let Some(folder) = pane.content_location().and_then(|l| l.as_folder()) else {
            return;
        };
        self.restore_scroll(pane, saved.scroll);
        if let Some(column) = self.header_focus {
            self.focus_column(column);
        }
        self.keyboard |= saved.keyboard;
        self.selected
            .restore(saved.selected, rows, folder.to_path_buf());
        self.keep_mark(saved.tree);
    }

    pub fn take_open(&mut self) -> Option<Activation> {
        self.open.take()
    }
    pub fn current_hit(&self, intent: &Activation) -> bool {
        intent.owner == self.owner
            && intent
                .pointer_epoch
                .is_none_or(|epoch| epoch == self.pointer_epoch)
    }

    pub fn activation_row(&self) -> Option<usize> {
        if self.header_focus.is_some() || self.composing {
            return None;
        }
        let selection = self.selection();
        selection
            .single()
            .filter(|&row| selection.cursor() == Some(row))
    }

    pub fn reset_for_target(&mut self, count: usize) {
        // A snapshot install is not a focus change. The IME may still own
        // the next Enter even when the cursor has just been restored.
        let composing = self.composing;
        let header = self.header_focus;
        let scroll = self.stream_scroll.take();
        self.navigation();
        self.stream_scroll = scroll;
        self.composing = composing;
        self.header_focus = header;
        self.rows.count = count;
    }

    pub fn navigation(&mut self) {
        self.grid.valid = false;
        self.grid.shown = None;
        self.stream_scroll = None;
        self.tree = Default::default();
        self.grid.layout = None;
        self.previous_viewport = false;
        self.reveal_pending = false;
        self.blur();
        self.replay.clear();
        self.selected.edit().reset();
        self.provisional = false;
        self.painted_stream = None;
        self.rows.scroll = 0.;
        self.across = 0.;
        self.header_focus = None;
        self.typeahead.reset();
        self.hits.clear();
        self.rows.count = 0;
    }

    pub fn begin_visit(&mut self, pane: &RealPaneListing) {
        let previous = (self.rows.scroll, self.across);
        let frame = self.tree.frame.take();
        self.navigation();
        if pane.is_showing_previous() {
            self.previous_viewport = true;
            // Open folders stay up with the rows they belong to.
            self.tree.frame = frame;
            (self.rows.scroll, self.across) = previous;
            self.rows.count = self.tree_len().unwrap_or(pane.row_count());
        }
    }

    pub fn reset_page_input(&mut self) {
        self.blur();
        self.clear_hover();
        self.header_focus = None;
    }

    pub fn update(&mut self, pane: &RealPaneListing, update: ListingUpdate) {
        self.grid.valid = false;
        if self.grid.shown.is_some() {
            self.first = None;
        }
        // A small folder can go straight from Quiet to Ready, with no
        // intermediate empty layout to clamp the previous scroll offsets.
        if self.previous_viewport && !pane.is_showing_previous() {
            self.previous_viewport = false;
            self.tree.frame = None;
            self.rows.scroll = 0.;
            self.across = 0.;
        }
        // The painted page owns releases until redraw. End captures both
        // entering and leaving the snapshot, but not on ordinary refreshes.
        if matches!(pane.phase(), PanePhase::Disconnected { .. }) != self.dimmed
            || (matches!(pane.phase(), PanePhase::Ready { .. })
                && pane.row_count() == 0
                && !pane.view_pending())
        {
            self.reset_page_input();
        }
        let maps = if self.provisional {
            update.provisional_remap.into_iter().collect()
        } else {
            update.remaps
        };
        if !maps.is_empty()
            && let Some(frame) = self.tree.frame.clone()
            && let Some(rows) = pane.listing()
        {
            self.replace_root_rows(&frame, rows);
        } else if !maps.is_empty() {
            let cursor = self
                .selected
                .value
                .cursor()
                .and_then(|i| maps.iter().try_fold(i, |row, map| map.get(row)));
            self.typeahead.refresh(pane.row_count(), cursor);
            let top = self.rows.visible().start;
            let offset = self.rows.scroll - top as f32 * self.rows.row_h;
            if let Some(next) = maps.iter().try_fold(top, |row, map| map.get(row)) {
                self.rows.scroll = next as f32 * self.rows.row_h + offset;
            }
            self.remap_grid(pane.row_count(), |i| {
                maps.iter().try_fold(i, |row, map| map.get(row))
            });
            self.selected.remap(maps);
            self.hits.clear();
        } else if self.provisional != pane.is_provisional()
            || matches!(pane.phase(), PanePhase::Failed(_))
        {
            self.reset_for_target(pane.row_count());
        }
        self.provisional = pane.is_provisional();
        self.rows.count = self.tree_len().unwrap_or(pane.row_count());
        self.rows.scroll = self.rows.clamp_scroll(self.rows.scroll);
        if let Some(first) = &self.first
            && !self.holds(
                &first.item,
                pane,
                self.rows.row_at(self.body, first.point.0, first.point.1),
            )
        {
            self.first = None;
        }
    }

    pub fn reveal(&mut self, row: usize) {
        self.reveal_target(row);
        self.focus_rows();
    }

    pub fn reveal_target(&mut self, row: usize) {
        self.reveal_grid(row);
        self.reveal_pending = false;
        self.selected.edit().select_only(row);
        self.rows.scroll = self.rows.reveal(row);
        self.keyboard = true;
    }

    // Windows accepts a typed/CLI path whose spelling differs from the
    // directory entry. Only fall back for Up, and only on an unambiguous hit.
    pub fn find_departed(&mut self, rows: &mdfile_core::listing::Snapshot, name: String) {
        let rows = rows.clone();
        self.reveal_pending = true;
        self.selected.background(move |cancelled| {
            let mut value = Selection::new();
            let needle = name.to_lowercase();
            for i in 0..rows.len() {
                if cancelled() {
                    return None;
                }
                if let Some(e) = rows.entry(i)
                    && e.kind == mdshared_app::dirlist::Kind::Folder
                    && e.name.to_str().is_some_and(|s| s.to_lowercase() == needle)
                {
                    if !value.is_empty() {
                        return Some(Selection::new());
                    }
                    value.select_only(i);
                }
            }
            Some(value)
        });
    }

    pub fn selection(&self) -> &Selection {
        self.additive_preview
            .as_ref()
            .or_else(|| self.marquee.preview())
            .unwrap_or(&self.selected.value)
    }

    pub fn pending(&self) -> bool {
        self.selected.pending()
    }

    pub fn queued_edits(&self) -> bool {
        !self.replay.is_empty()
    }

    // Don't let repeated travel queue up old directory snapshots behind
    // name packing. The UI stays live; the Details timer retries departure.
    pub fn defer_departure(&mut self) -> bool {
        self.queued_edits() || !self.selected.prepare_save()
    }

    pub fn blocks_listing(&self) -> bool {
        self.pending()
            || self.queued_edits()
            || self.deferred.is_some()
            || self.typeahead.blocks_listing()
    }

    pub fn captured(&self) -> bool {
        self.deferred.is_some()
            || self.thumb.is_some()
            || self.hthumb.is_some()
            || self.title_down.is_some()
            || self.table.dragging().is_some()
            || self
                .replay
                .iter()
                .rev()
                .find_map(|input| match &input.event {
                    Event::Press {
                        button: Button::Left,
                        ..
                    } => Some(true),
                    Event::Release {
                        button: Button::Left,
                        ..
                    } => Some(false),
                    _ => None,
                })
                .unwrap_or(false)
    }

    pub fn tick(&mut self, pane: &mut RealPaneListing, now: Instant) -> bool {
        self.replay_claimed_rows = false;
        if !self.selected.poll() {
            self.replay.clear();
            self.reveal_pending = false;
        }
        if self.reveal_pending && !self.pending() {
            self.reveal_pending = false;
            if let Some(i) = self.selected.value.single() {
                self.reveal_target(i);
            } else {
                self.selected.error = Some("Folder no longer visible");
            }
        }
        if !self.pending() && !self.typeahead.pending() && !self.replay.is_empty() {
            let focus = (self.header_focus, self.keyboard, self.pointer);
            let mut epoch = self.focus_epoch;
            let mut events = std::mem::take(&mut self.replay).into_iter();
            while let Some(input) = events.next() {
                // Restore only at boundaries. Within a run, a header key or
                // click may intentionally change the target of the next key.
                if epoch != input.focus_epoch {
                    epoch = input.focus_epoch;
                    (self.header_focus, self.keyboard, self.pointer) = focus;
                    if epoch != self.focus_epoch {
                        self.header_focus = input.header;
                    }
                }
                // An earlier deferred key can scroll the stream before replay.
                if self.unpainted_press(&input.event) {
                    self.first = None;
                    continue;
                }
                if !input.header_only || self.header_focus.is_some() {
                    let before = self.input_revision;
                    self.apply_input(pane, &input.event, input.mods, input.at, input.double);
                    // Older focus epochs may finish selection edits, but cannot
                    // reclaim activation from a subsequent focus transfer.
                    if epoch == self.focus_epoch
                        && before != self.input_revision
                        && !self.replay_claimed_rows
                    {
                        self.replay_claimed_rows = true;
                        // Only later Enter events in this epoch inherit the
                        // takeover, even when type search splits replay across ticks.
                        for later in events.as_mut_slice() {
                            if later.focus_epoch == epoch {
                                later.header_only = false;
                            }
                        }
                    }
                }
                // Deferred input may navigate folders, never dispatch files.
                self.take_file();
                if epoch != self.focus_epoch {
                    self.open = None;
                    self.typeahead.reset();
                }
                // Navigation must see the search result, even when finding
                // it takes multiple frames. Leave the tail in arrival order.
                // A folder opened or closed in place moves the rows below it.
                if self.open.is_some() || self.tree.toggle.is_some() || self.typeahead.pending() {
                    self.replay.extend(events);
                    break;
                }
            }
            if epoch != self.focus_epoch {
                (self.header_focus, self.keyboard, self.pointer) = focus;
            }
        }
        if !self.pending() && self.typeahead.pending() {
            let cursor = self.selected.value.cursor();
            let frame = self.tree.frame.clone();
            let found = if let Some(frame) = &frame {
                let projection = frame.projection();
                self.typeahead
                    .step(self.rows.count, cursor, |i| match projection.row(i) {
                        Some(mdfile_core::treelist::Row::Entry { entry, .. }) => {
                            entry.name.to_string_lossy()
                        }
                        _ => Default::default(),
                    })
            } else {
                self.typeahead.step(self.rows.count, cursor, |i| {
                    pane.row(i)
                        .map(|e| e.name.to_string_lossy())
                        .unwrap_or_default()
                })
            };
            if let Some(row) = found {
                self.reveal(row);
            }
        }
        let area = self.band_area();
        let before = self.rows.scroll;
        let active = self.marquee.tick(&mut self.rows, area, now);
        if active && self.provisional {
            // tick advances the live scroll *and* rebuilds the preview, even
            // on its first (zero-delta) frame. Only the scroll is live.
            self.preview_band();
        } else if before != self.rows.scroll {
            self.preview_count = self.marquee.preview().map(Selection::len);
        }
        active || self.pending() || self.typeahead.pending() || !self.replay.is_empty()
    }

    pub fn blur(&mut self) {
        self.composing = false;
        self.release_press();
        self.replay
            .retain(|input| !matches!(&input.event,Event::Key(k) if k.name==Some(KeyName::Enter)));
        self.focus_epoch = self.focus_epoch.wrapping_add(1);
        self.typeahead.reset();
    }

    fn release_press(&mut self) {
        // Keep completed selections and keyboard work in order, but discard
        // unfinished drags and any double-click measured before the change.
        self.cancel_queued_press();
        self.pointer_epoch = self.pointer_epoch.wrapping_add(1);
        for input in &mut self.replay {
            input.double = None;
        }
        self.cancel();
    }

    fn cancel_queued_press(&mut self) {
        if let Some(index) = self.replay.iter().rposition(|input| {
            matches!(
                input.event,
                Event::Press {
                    button: Button::Left,
                    ..
                } | Event::Release {
                    button: Button::Left,
                    ..
                }
            )
        }) && matches!(self.replay[index].event, Event::Press { .. })
        {
            self.replay.truncate(index);
        }
    }

    fn drag_band(&mut self) -> bool {
        self.band_pointer = self.pointer;
        self.preview_band()
    }

    fn band_rows(&self) -> Rows {
        if self.provisional {
            self.painted_stream.unwrap_or(Rows {
                count: 0,
                ..self.rows
            })
        } else {
            self.rows
        }
    }

    fn preview_band(&mut self) -> bool {
        let changed = self
            .marquee
            .drag(&self.band_rows(), self.band_area(), self.band_pointer);
        if changed {
            if let Some(sum) = &mut self.additive_preview
                && let Some(band) = self.marquee.preview()
            {
                // The non-additive preview is one clipped run. Union it with
                // the untouched base as ranges, even for very large bands.
                if let ([run], Some(anchor), Some(cursor)) =
                    (band.ranges(), band.anchor(), band.cursor())
                {
                    // set_band with no additional rows copies the compact
                    // base runs without moving the new anchor.
                    sum.select_only(anchor);
                    sum.set_band([], Some(&self.selected.value), true);
                    let extend = Mods {
                        ctrl: true,
                        shift: true,
                        ..Mods::default()
                    };
                    sum.click(run.start, extend);
                    sum.click(run.end - 1, extend);
                    sum.set_cursor(cursor);
                } else {
                    sum.clone_from(&self.selected.value);
                }
            }
            self.preview_count = Some(self.selection().len());
        }
        changed
    }

    pub fn ime(&self) -> Option<Rect> {
        if self.header_focus.is_some() || self.captured() || self.rows.count == 0 {
            return None;
        }
        let i = self
            .selected
            .value
            .cursor()
            .filter(|i| self.rows.visible().contains(i))
            .unwrap_or(self.rows.visible().start);
        let row = self.rows.rect(self.body, i);
        Some(Rect::new(
            self.tree_name_x(i).unwrap_or(row.x + self.skin.name_pad),
            (row.y).max(self.body.y),
            1.,
            row.h,
        ))
    }

    pub fn cancel(&mut self) {
        self.first = None;
        self.open = None;
        self.cancel_gesture();
    }

    fn cancel_gesture(&mut self) {
        self.marquee.cancel();
        self.additive_preview = None;
        self.preview_count = None;
        self.deferred = None;
        self.thumb = None;
        self.hthumb = None;
        self.title_down = None;
        if self.table.release() {
            if let Some(k) = self.moved_edge.take() {
                self.widths.save(&self.table, k);
            }
            self.loaded();
        }
    }

    fn hover(&self) -> (Option<HeaderHit>, Option<usize>, bool) {
        let (x, y) = self.pointer;
        (
            self.hit(),
            self.hovered_row(),
            self.track().is_some_and(|(r, _)| r.contains(x, y))
                || self.horizontal().is_some_and(|(r, _)| r.contains(x, y)),
        )
    }

    fn hit(&self) -> Option<HeaderHit> {
        let (x, y) = self.pointer;
        self.header
            .contains(x, y)
            .then(|| self.table.hit(self.grid(self.header), x, y))
            .flatten()
    }

    pub fn cursor(&self) -> Option<Cursor> {
        if self.grid.shown.is_some() {
            return None;
        }
        if matches!(self.hit(), Some(HeaderHit::Title(2))) {
            return None;
        }
        cursor::of_header(
            self.table
                .dragging()
                .map(HeaderHit::Edge)
                .or_else(|| self.hit()),
        )
    }

    fn press(&mut self, button: Button, clicks: u32, mods: Mods) -> bool {
        let (x, y) = self.pointer;
        if x < self.header.x
            || y < self.header.y
            || y >= self.status.y
            || (self.inset.right > 0. && x >= self.header.right() + self.skin.row_inset)
        {
            return false;
        }
        self.cancel_gesture();
        self.typeahead.reset();
        self.keyboard = false;
        if self.header.contains(x, y) && button == Button::Left {
            let grid = self.grid(self.header);
            if clicks == 2
                && let Some(k) = self
                    .table
                    .reset_edge(grid, x, y, &widths::columns(self.skin))
            {
                self.header_focus = Some(k);
                self.widths.save(&self.table, k);
            } else {
                match self.table.press(grid, x, y) {
                    Some(HeaderHit::Title(2)) => return true,
                    Some(HeaderHit::Title(k)) => {
                        self.title_down = Some(k);
                        self.header_focus = Some(k);
                    }
                    Some(HeaderHit::Edge(k)) => self.header_focus = Some(k),
                    None => {}
                }
            }
            return true;
        }
        if let Some((track, thumb)) = self.horizontal()
            && track.contains(x, y)
            && button == Button::Left
        {
            if thumb.contains(x, y) {
                self.hthumb = Some(x - thumb.x);
            } else {
                self.scroll_x(self.across + self.body.w * (x - thumb.x).signum());
            }
            return true;
        }
        if let Some((track, thumb)) = self.track()
            && track.contains(x, y)
            && button == Button::Left
        {
            if thumb.contains(x, y) {
                self.thumb = Some(y - thumb.y);
            } else {
                self.rows.scroll = self
                    .rows
                    .clamp_scroll(self.rows.scroll + self.rows.view * (y - thumb.y).signum());
            }
            return true;
        }
        if !self.band_area().contains(x, y) || !matches!(button, Button::Left | Button::Right) {
            return false;
        }
        self.header_focus = None;
        if button == Button::Left
            && let Some(toggle) = self.chevron_at(x, y)
        {
            self.tree.toggle = Some(toggle);
            return true;
        }
        let row = self
            .rows
            .row_at(self.body, x, y)
            .filter(|&i| !self.is_status_row(i));
        let item = self
            .hits
            .iter()
            .any(|(i, icon, name)| Some(*i) == row && (icon.contains(x, y) || name.contains(x, y)));
        // Marquee truncates even its Ctrl base to the supplied row count.
        // When End has already selected beyond the paint, let the toolkit
        // clip just the new band and keep the original selection separately.
        let rows = self.band_rows();
        let last = self.selected.value.ranges().last();
        let preserve_tail =
            mods.ctrl && self.provisional && last.is_some_and(|r| r.end > rows.count);
        if button == Button::Left
            && self.marquee.press(
                &rows,
                self.band_area(),
                self.pointer,
                item,
                Mods {
                    ctrl: mods.ctrl && !preserve_tail,
                    ..mods
                },
                &self.selected.value,
            )
        {
            if preserve_tail {
                self.additive_preview = Some(self.selected.value.clone());
            }
            self.deferred = Some((row, mods));
        } else if let Some(i) = row {
            if button == Button::Right {
                self.selected.edit().context(i);
            } else {
                self.selected.edit().click(i, mods);
            }
        } else if !mods.ctrl && !mods.shift {
            self.selected.edit().clear();
        }
        true
    }

    fn release(&mut self, pane: &mut RealPaneListing, now: Instant) -> bool {
        if self.table.dragging().is_some() {
            self.drag(self.pointer.0);
            self.cancel();
        } else if let Some(k) = self.title_down.take() {
            if self.hit() == Some(HeaderHit::Title(k)) {
                pane.toggle_sort(SORT[k], now);
            }
        } else if let Some((row, mods)) = self.deferred.take() {
            self.drag_band();
            self.preview_count = None;
            let additive = self.additive_preview.take();
            if self.marquee.preview().is_some() {
                if let Some(sum) = additive {
                    self.marquee.cancel();
                    *self.selected.edit() = sum;
                } else {
                    self.marquee.release(self.selected.edit());
                }
            } else {
                self.marquee.cancel();
                if let Some(i) = row {
                    self.selected.edit().click(i, mods);
                } else if !mods.ctrl && !mods.shift {
                    self.selected.edit().clear();
                }
            }
        } else if self.thumb.take().is_none() && self.hthumb.take().is_none() {
            return false;
        }
        true
    }

    fn take_file(&mut self) -> Option<Activation> {
        self.open
            .take_if(|item| item.kind == mdshared_app::dirlist::Kind::File)
    }

    pub fn disarm_file_click(&mut self) {
        if self
            .first
            .as_ref()
            .is_some_and(|p| p.item.kind == mdshared_app::dirlist::Kind::File)
        {
            self.first = None;
        }
    }

    pub fn input_revision(&self) -> u64 {
        self.input_revision
    }

    fn claim_rows(&mut self) {
        self.stream_scroll = None;
        self.input_revision = self.input_revision.wrapping_add(1);
    }

    pub fn replay_claimed_rows(&self) -> bool {
        self.replay_claimed_rows
    }

    pub fn row_key_intent(&self, event: &Event) -> bool {
        !self.composing && matches!(event, Event::Key(_)) && self.row_intent(event)
    }

    fn row_intent(&self, event: &Event) -> bool {
        let printable = |s: &str| s.chars().any(|c| !c.is_control());
        match event {
            Event::Key(k) => {
                use KeyName::*;
                let m = k.mods;
                if self.header_focus.is_some() {
                    k.name == Some(Down) && m.none()
                } else {
                    (keys::types_text(m) && k.text.as_deref().is_some_and(printable))
                        || (!m.alt
                            && !m.control
                            && match k.name {
                                Some(Up | Down | Home | End | PageUp | PageDown) => true,
                                Some(Left | Right) => {
                                    self.grid_view() || (self.tree_view() && m.none())
                                }
                                Some(Char('a')) => m.ctrl && !m.shift,
                                Some(Space) => m.ctrl,
                                _ => false,
                            })
                }
            }
            Event::Text(s) => self.header_focus.is_none() && printable(s),
            Event::Press {
                x,
                y,
                button: button @ (Button::Left | Button::Right),
                ..
            } => {
                // Opening a folder in place chooses no row.
                self.band_area().contains(*x, *y)
                    && (*button == Button::Right || self.chevron_at(*x, *y).is_none())
            }
            Event::Release {
                button: Button::Left,
                ..
            } => self.deferred.is_some(),
            #[cfg(feature = "a11y")]
            // Neither header actions nor snapshot paging rearm row activation.
            Event::Action(req) => !self.is_header(req.target_node) && self.action_takes_focus(req),
            _ => false,
        }
    }

    pub fn route_owned_input(
        &mut self,
        pane: &mut RealPaneListing,
        event: &Event,
        mods: Mods,
        now: Instant,
        rows_disarmed: bool,
    ) -> InputEffect {
        let blocked = self.blocks_listing();
        // A queued header click may not have set header_focus yet. Retain the
        // restriction through replay even if a later row gesture rearms Enter.
        let header_only =
            rows_disarmed && matches!(event, Event::Key(k) if k.name == Some(KeyName::Enter));
        let outcome = self.process_input(pane, event, mods, now, header_only);
        let redraw = outcome != InputOutcome::Ignored;
        let accepted = outcome == InputOutcome::Accepted;
        InputEffect {
            redraw,
            accepted,
            reschedule: redraw || blocked != self.blocks_listing(),
            file: self.take_file(),
        }
    }

    fn process_input(
        &mut self,
        pane: &mut RealPaneListing,
        event: &Event,
        mods: Mods,
        now: Instant,
        header_only: bool,
    ) -> InputOutcome {
        use InputOutcome::*;
        if matches!(event, Event::Focus(false)) {
            self.blur();
            return Accepted;
        }
        if matches!(event, Event::PressLost { .. } | Event::Scale(_)) {
            self.release_press();
            return Accepted;
        }
        // Observe composition before queueing input. Enter can precede the
        // committed text, and must never be replayed against the old cursor.
        match event {
            // winit maps WM_IME_STARTCOMPOSITION to Enabled. Other platforms
            // can enable the input method without starting a composition.
            Event::ImeEnabled if cfg!(windows) => {
                self.composing = true;
                self.first = None;
                self.open = None;
                return Ignored;
            }
            Event::Preedit(preedit) => {
                self.composing = preedit.is_some();
                self.first = None;
                self.open = None;
                return Ignored;
            }
            Event::ImeDisabled | Event::Text(_) => self.composing = false,
            Event::Key(k) if self.composing && k.name == Some(KeyName::Enter) => return Ignored,
            _ => {}
        }
        if pane.is_showing_previous() {
            return Ignored;
        }
        if self.unpainted_press(event) {
            self.first = None;
            return Ignored;
        }
        if self.grid_input(pane, event, mods, header_only) {
            return Accepted;
        }
        if matches!(pane.phase(), PanePhase::Disconnected { .. }) {
            // Read-only snapshot: allow inspection, never header edits,
            // context menus, activation or other command shortcuts.
            match event {
                Event::PointerMove { .. }
                | Event::PointerLeave
                | Event::Wheel { .. }
                | Event::Release {
                    button: Button::Left,
                    ..
                } => {}
                Event::Press {
                    button: Button::Left,
                    y,
                    ..
                } if *y >= self.body.y => {}
                Event::Key(k)
                    if matches!(
                        k.name,
                        Some(
                            KeyName::Up
                                | KeyName::Down
                                | KeyName::Home
                                | KeyName::End
                                | KeyName::PageUp
                                | KeyName::PageDown
                                | KeyName::Escape
                        )
                    ) => {}
                #[cfg(feature = "a11y")]
                Event::Action(_) => {}
                _ => return Ignored,
            }
        }
        if matches!(event,Event::Key(k) if k.name==Some(KeyName::Escape)) {
            self.blur();
            self.focus_rows();
            return Accepted;
        }
        #[cfg(feature = "a11y")]
        if let Event::Action(req) = event
            && !self.accepts(pane, req.target_node, req.action)
        {
            return Ignored;
        }
        let double = if self.composing {
            None
        } else {
            self.track_click(pane, event, mods)
        };
        // These actions need the mapped runs, cursor or range anchor. Keep
        // their input order, coalescing motion during a pending band gesture.
        if self.pending() || self.typeahead.pending() || !self.replay.is_empty() {
            // Don't pair a deferred first press with a later live file press.
            self.disarm_file_click();
            let queue = match event {
                // Replay scrollbar and header presses too: their releases
                // must not cross a queued selection or change its hit geometry.
                Event::Press { x, y, .. } => {
                    self.body.contains(*x, *y)
                        || self.header.contains(*x, *y)
                        || self
                            .horizontal()
                            .is_some_and(|(track, _)| track.contains(*x, *y))
                }
                Event::PointerMove { .. } | Event::Release { .. } => {
                    !self.replay.is_empty() && self.captured()
                }
                Event::Wheel { .. } => !self.replay.is_empty(),
                Event::Key(_) | Event::Text(_) => !self.captured(),
                #[cfg(feature = "a11y")]
                Event::Action(_) => true,
                _ => false,
            };
            if queue {
                if matches!(event, Event::PointerMove { .. })
                    && self
                        .replay
                        .last()
                        .is_some_and(|input| matches!(input.event, Event::PointerMove { .. }))
                {
                    self.replay.pop();
                }
                if self.replay.len() < 128 {
                    self.replay.push(DeferredInput {
                        header_only,
                        event: event.clone(),
                        mods,
                        at: now,
                        double,
                        focus_epoch: self.focus_epoch,
                        header: self.header_focus,
                    });
                } else {
                    self.first = None;
                    self.cancel_queued_press();
                    self.selected.error = Some("Selection input queue full · Try again");
                    return QueueFull;
                }
                return Accepted;
            }
        }
        if (!header_only || self.header_focus.is_some())
            && self.apply_input(pane, event, mods, now, double)
        {
            Accepted
        } else {
            Ignored
        }
    }

    fn unpainted_press(&self, event: &Event) -> bool {
        if self.unpainted_tree_press(event) {
            return true;
        }
        if !self.provisional {
            return false;
        }
        let Event::Press {
            button: Button::Left | Button::Right,
            x,
            y,
            ..
        } = *event
        else {
            return false;
        };
        let area = self.band_area();
        self.rows.row_at(area, x, y) != self.painted_stream.and_then(|rows| rows.row_at(area, x, y))
    }

    // Bind presses before coalescing motion or replaying a deferred gesture:
    // a scroll or type search may put a different entry under the pointer.
    fn track_click(
        &mut self,
        pane: &RealPaneListing,
        event: &Event,
        mods: Mods,
    ) -> Option<Activation> {
        match *event {
            Event::PointerMove { x, y }
            | Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                let holds = self.first.as_ref().is_some_and(|first| {
                    self.holds(&first.item, pane, self.rows.row_at(self.body, x, y))
                });
                if let Some(first) = &mut self.first {
                    if (x - first.point.0).abs() >= 4. || (y - first.point.1).abs() >= 4. || !holds
                    {
                        self.first = None;
                    } else if matches!(event, Event::Release { .. }) {
                        first.released = true;
                    }
                }
            }
            Event::Press {
                x,
                y,
                button,
                clicks,
            } => {
                let prior = self.first.take();
                if button == Button::Left
                    && mods.none()
                    && self.band_area().contains(x, y)
                    && !self
                        .horizontal()
                        .is_some_and(|(track, _)| track.contains(x, y))
                    && !self.track().is_some_and(|(track, _)| track.contains(x, y))
                    && self.chevron_at(x, y).is_none()
                    && let Some(i) = self.rows.row_at(self.body, x, y)
                    && let Some(mut item) = self.item(pane, Some(i))
                {
                    item.pointer_epoch = Some(self.pointer_epoch);
                    item.owner = self.owner;
                    if clicks == 2 && prior.is_some_and(|p| p.released && p.item == item) {
                        return Some(item);
                    }
                    if clicks == 1 {
                        self.first = Some(FirstPress {
                            item,
                            point: (x, y),
                            released: false,
                        });
                    }
                }
            }
            _ => self.first = None,
        }
        None
    }

    fn apply_input(
        &mut self,
        pane: &mut RealPaneListing,
        event: &Event,
        mods: Mods,
        now: Instant,
        double: Option<Activation>,
    ) -> bool {
        // Classify at execution, after preceding queued focus changes. Listing
        // installation waits for replay, so cancelled presses never supersede
        // a bookmark. A pending marquee commits its selection on release.
        let intent = self.row_intent(event);
        let applied = self.execute_input(pane, event, mods, now, double);
        if applied && self.deferred.is_none() {
            self.drop_status_rows();
        }
        if applied && intent && self.deferred.is_none() {
            self.claim_rows();
        }
        applied
    }

    fn execute_input(
        &mut self,
        pane: &mut RealPaneListing,
        event: &Event,
        mods: Mods,
        now: Instant,
        double: Option<Activation>,
    ) -> bool {
        match *event {
            Event::PointerLeave => self.clear_hover(),
            Event::PointerMove { x, y } => {
                let was = self.hover();
                self.pointer = (x, y);
                if let (Some(grab), Some((track, thumb))) = (self.hthumb, self.horizontal()) {
                    self.scroll_x(scroll::offset_for_hthumb(
                        track,
                        thumb.w,
                        x - grab,
                        self.table.width(),
                        self.body.w,
                    ));
                    return true;
                }
                if let (Some(grab), Some((track, thumb))) = (self.thumb, self.track()) {
                    self.rows.scroll = scroll::offset_for_thumb(
                        track,
                        thumb.h,
                        y - grab,
                        self.rows.content(),
                        self.rows.view,
                    );
                    return true;
                }
                self.drag(x) || self.drag_band() || was != self.hover()
            }
            Event::Press {
                x,
                y,
                button,
                clicks,
            } => {
                self.pointer = (x, y);
                if let Some(item) = double
                    && self.current_hit(&item)
                    && let Some(i) = self.rows.row_at(self.body, x, y)
                    && self.holds(&item, pane, Some(i))
                {
                    self.cancel();
                    self.typeahead.reset();
                    self.header_focus = None;
                    self.selected.edit().select_only(i);
                    self.open = Some(item);
                    return true;
                }
                self.press(button, clicks, mods)
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                self.pointer = (x, y);
                self.release(pane, now)
            }
            Event::Wheel { dx, dy, .. }
                if !mods.ctrl
                    && self.pointer.0 >= self.header.x
                    && self.pointer.1 >= self.header.y
                    && self.pointer.1 < self.status.y =>
            {
                let before = (self.rows.scroll, self.across);
                self.rows.scroll = self.rows.clamp_scroll(self.rows.scroll - dy);
                self.scroll_x(self.across - dx);
                // A hidden-child reveal can outlive the provisional rows.
                if !pane.is_showing_previous()
                    && (pane.is_provisional() || self.stream_scroll.is_some())
                    && before != (self.rows.scroll, self.across)
                {
                    self.stream_scroll = Some(self.save_scroll(pane));
                }
                self.drag_band();
                true
            }
            Event::Key(ref key) => self.key(pane, key, now),
            #[cfg(feature = "a11y")]
            Event::Action(ref request) => {
                self.action(pane, request.target_node, request.action, now)
            }
            Event::Text(ref text) if !self.captured() && self.header_focus.is_none() => {
                self.jump(text, now)
            }
            _ => false,
        }
    }

    fn jump(&mut self, text: &str, now: Instant) -> bool {
        self.typeahead.push(text, now);
        true
    }

    fn key(&mut self, pane: &mut RealPaneListing, key: &KeyPress, now: Instant) -> bool {
        use KeyName::*;
        let m = key.mods;
        let name = key.name.as_ref();
        if name == Some(&Escape) {
            self.cancel();
            self.typeahead.reset();
            self.focus_rows();
            return true;
        }
        if self.captured() {
            return false;
        }
        if name == Some(&Tab) && !m.ctrl && !m.alt {
            self.typeahead.reset();
            if self.header_focus.is_some() {
                self.focus_rows();
            } else {
                self.focus_column(0);
            }
            self.keyboard = true;
            return true;
        }
        if let (Some(k), Some(n)) = (self.header_focus, name) {
            self.keyboard = true;
            if self.resize(k, |table| table.resize_key(k, n, m)) {
                self.focus_column(k);
                self.widths.save(&self.table, k);
                return true;
            }
            if !m.none() {
                return false;
            }
            match n {
                Left => self.focus_column(k.saturating_sub(1)),
                Right => self.focus_column((k + 1).min(SORT.len() - 1)),
                Enter | Space if self.table.columns()[k].sortable => pane.toggle_sort(SORT[k], now),
                Down => {
                    self.focus_rows();
                    if self.rows.count > 0 && self.selected.value.cursor().is_none() {
                        self.reveal(0);
                    }
                }
                _ => return false,
            }
            return true;
        }
        if keys::types_text(m)
            && let Some(text) = key.text.as_deref()
            && text.chars().any(|c| !c.is_control())
        {
            return self.jump(text, now);
        }
        if m.alt || m.control {
            return false;
        }
        match name {
            Some(Enter) if m.none() && !key.repeat => {
                self.open = self.item(pane, self.activation_row());
                if let Some(item) = &mut self.open {
                    item.owner = self.owner;
                }
            }
            Some(Char('a')) if m.ctrl && !m.shift => {
                self.selected.edit().select_all(self.rows.count)
            }
            Some(Space) if m.ctrl && self.rows.count > 0 => {
                let i = self.selected.value.cursor().unwrap_or(0);
                self.selected.edit().toggle(i);
                self.rows.scroll = self.rows.reveal(i);
            }
            Some(Left | Right) if self.tree_view() && m.none() => {
                self.tree_key(name == Some(&Right));
            }
            _ => {
                let nav = match name {
                    Some(Up) => Nav::Up,
                    Some(Down) => Nav::Down,
                    Some(Home) => Nav::Home,
                    Some(End) => Nav::End,
                    Some(PageUp) => Nav::PageUp,
                    Some(PageDown) => Nav::PageDown,
                    _ => return false,
                };
                if let Some(i) = self.rows.nav(self.selected.value.cursor(), nav) {
                    let i = self
                        .skip_status_row(i, matches!(nav, Nav::Down | Nav::PageDown | Nav::End));
                    if m.ctrl && !m.shift {
                        self.selected.edit().set_cursor(i);
                    } else {
                        self.selected.edit().click(i, m);
                    }
                    self.rows.scroll = self.rows.reveal(i);
                }
            }
        }
        self.typeahead.reset();
        self.focus_rows();
        self.keyboard = true;
        true
    }
}
