//! Two panes in one tab (PLAN §3.3, mockup 08).
//!
//! The pane with the focus lives in `MdfileApp`'s own fields, as the only pane of an ordinary
//! tab does. The other one waits in [`Side`]. When it has work to do (a listing answer, a
//! wheel, painting) the two change places for the length of that call: `on_other`. Everything
//! below then works on it as on any pane, but it has no focus: `away` keeps it from the
//! address bar, the sidebar, composition and the status bar, and gives its timers a name of
//! their own.

use super::*;
use crate::details::Inset;
use mdfile_core::{
    clipboard::{Effect, ToOtherPane},
    location::FolderPath,
    state::{EVEN_SPLIT, ResidencyId},
};
use mdshared_ui::{
    cursor::Cursor,
    splitter::{self, Axis, Hold, Splitter},
};

/// Below this a pane has no room for a name and a scroll bar.
const LEAST: f32 = 180.;
/// One press of the keyboard, in thousandths of the width.
const STEP: f32 = 0.05;

/// The state of the pane that does not have the focus.
struct Side {
    history: History,
    queued_visit: Option<(Destination, Option<u64>)>,
    hidden_reveal: Option<(Generation, u64)>,
    details_disarmed: bool,
    /// Never started. It only remembers where the pane is.
    address: AddressBar,
    pane: Option<RealPaneListing>,
    listing_wake: ListingWake,
    select_name: Option<String>,
    select_parent_entry: bool,
    details: Details,
    tree: tree::Live,
    thumbs: thumbs::Thumbs,
    pages: pages::Pages,
    active: Option<ResidencyId>,
    restore: Option<Generation>,
    awaiting_ready: Option<Generation>,
}

/// Things of the split that can be pressed. Panes are 0 on the left and 1 on the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Button,
    /// The folder this many parts below the root.
    Crumb(usize, usize),
    Close(usize),
}

/// A pane's strip as it was last painted in full.
struct Strip {
    bounds: Rect,
    /// `None` for Home.
    folder: Option<FolderPath>,
    crumbs: Vec<(usize, String, Rect)>,
    close: Rect,
}

pub(super) struct Split {
    other: Side,
    /// The panes have changed places for one call.
    away: bool,
    splitter: Splitter,
    /// The focus moved. Timers and the session still have to follow.
    moved: bool,
    strips: [Option<Strip>; 2],
    over_divider: bool,
}

/// What stays when the tab is not split.
#[derive(Default)]
pub(super) struct Parts {
    /// Counts splits, so that no two share node identities.
    serial: u32,
    pointer: Option<(f32, f32)>,
    hover: Option<Part>,
    pressed: Option<Part>,
}

fn cut(ratio: u16) -> Splitter {
    let mut cut = Splitter::new(Hold::Ratio(0.5)).min(LEAST, LEAST);
    if ratio != EVEN_SPLIT {
        // Any length will do. The least sizes are for the real one, at layout.
        let len = 1000. * LEAST;
        cut.set_position(len * f32::from(ratio) / 1000., len);
    }
    cut
}

fn show_at(address: &mut AddressBar, folder: Option<FolderPath>) {
    match folder {
        Some(folder) => address.show(folder),
        None => address.show_home(),
    }
}

#[cfg(feature = "a11y")]
fn place_name(folder: Option<&FolderPath>) -> String {
    let Some(folder) = folder else {
        return "Home".into();
    };
    match folder.leaf_name() {
        Some(name) => name.into(),
        None => folder.root().display_string(),
    }
}

/// The most a strip shows: the folder itself, and as many of the ones above it as fit.
fn fitting(widths: &[f32], gap: f32, dots: f32, room: f32) -> usize {
    let mut first = widths.len().saturating_sub(1);
    let mut used = widths.last().copied().unwrap_or(0.);
    while first > 0 {
        let next = used + gap + widths[first - 1];
        let rest = if first > 1 { dots + gap } else { 0. };
        if next + rest > room {
            break;
        }
        used = next;
        first -= 1;
    }
    first
}

impl MdfileApp {
    pub(super) fn away(&self) -> bool {
        self.split.as_ref().is_some_and(|split| split.away)
    }

    /// The name of a timer that each pane needs for itself.
    pub(super) fn lane(&self, name: &'static str) -> &'static str {
        if !self.away() {
            return name;
        }
        match name {
            "details" => "other-details",
            "listing" => "other-listing",
            "tree" => "other-tree",
            "recovery" => "other-recovery",
            _ => unreachable!("{name} belongs to the window"),
        }
    }

    fn swap_sides(&mut self) {
        let Some(split) = &mut self.split else { return };
        let side = &mut split.other;
        std::mem::swap(&mut self.history, &mut side.history);
        std::mem::swap(&mut self.queued_visit, &mut side.queued_visit);
        std::mem::swap(&mut self.hidden_reveal, &mut side.hidden_reveal);
        std::mem::swap(&mut self.details_disarmed, &mut side.details_disarmed);
        std::mem::swap(&mut self.address, &mut side.address);
        std::mem::swap(&mut self.pane, &mut side.pane);
        std::mem::swap(&mut self.listing_wake, &mut side.listing_wake);
        std::mem::swap(&mut self.select_name, &mut side.select_name);
        std::mem::swap(&mut self.select_parent_entry, &mut side.select_parent_entry);
        std::mem::swap(&mut self.details, &mut side.details);
        self.details.take_widths(&mut side.details);
        std::mem::swap(&mut self.tree, &mut side.tree);
        std::mem::swap(&mut self.thumbs, &mut side.thumbs);
        std::mem::swap(&mut self.pages, &mut side.pages);
        std::mem::swap(&mut self.tabs.active, &mut side.active);
        std::mem::swap(&mut self.tabs.restore, &mut side.restore);
        self.session.exchange_visit(&mut side.awaiting_ready);
    }

    fn turn(&mut self) {
        self.swap_sides();
        let window = self.state.window_mut(self.window_key).expect("live window");
        if let Some(split) = &mut self.split
            && window.visit_other_pane()
        {
            split.away = !split.away;
        }
    }

    /// Work on the pane without the focus. `None` when the tab is not split.
    pub(super) fn on_other<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> Option<R> {
        self.split.as_ref()?;
        let here = !self.away();
        if here {
            self.turn();
        }
        let result = work(self);
        if here {
            self.turn();
        }
        Some(result)
    }

    /// Work on the pane with the focus, also from inside `on_other`.
    pub(super) fn on_focused<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> R {
        let away = self.away();
        if away {
            self.turn();
        }
        let result = work(self);
        if away {
            self.turn();
        }
        result
    }

    /// The other pane, as a `&self` reader sees it.
    pub(super) fn other_view(&self) -> Option<pages::PaneView<'_>> {
        let side = &self.split.as_ref()?.other;
        Some(pages::PaneView {
            scope: "Other.",
            pane: side.pane.as_ref(),
            pages: &side.pages,
            details: &side.details,
            toast: None,
        })
    }

    /// Where the pane is, or is going. `None` on Home, whose address bar has a base all the same.
    fn here(&self) -> Option<&FolderPath> {
        self.pane.as_ref()?;
        self.address.base().as_folder()
    }

    fn there(&self) -> Option<&FolderPath> {
        let side = &self.split.as_ref()?.other;
        side.pane.as_ref()?;
        side.address.base().as_folder()
    }

    /// 0 for the left pane, 1 for the right one: where the current fields belong.
    fn side(&self) -> usize {
        self.window().active_tab().active_pane
    }

    fn folder_of(&self, side: usize) -> Option<&FolderPath> {
        if side == self.side() {
            self.here()
        } else {
            self.there()
        }
    }

    // ---- geometry ----

    /// Everything between the sidebar and the window's right edge, strips included.
    fn split_area(&self, size: (f32, f32), left: f32) -> Rect {
        let top = self.skin.bar_rect(size.0).bottom();
        Rect::new(
            left,
            top,
            (size.0 - left).max(0.),
            (size.1 - top - self.skin.status_h).max(0.),
        )
    }

    fn halves(&self, size: (f32, f32), left: f32) -> Option<(Rect, Rect, Rect)> {
        let area = self.split_area(size, left);
        Some(self.split.as_ref()?.splitter.rects(area, Axis::Horizontal))
    }

    fn content_left(&self, size: (f32, f32)) -> f32 {
        self.sidebar.area(Rect::new(0., 0., size.0, size.1)).right()
    }

    fn half(&self, size: (f32, f32), side: usize) -> Option<Rect> {
        let (a, _, b) = self.halves(size, self.content_left(size))?;
        Some(if side == 0 { a } else { b })
    }

    pub(super) fn layout_panes(&mut self, size: (f32, f32), left: f32) {
        let Some((a, _, b)) = self.halves(size, left) else {
            self.layout_pane(size, left, Inset::default());
            return;
        };
        let top = self.skin.strip_h;
        let place = |app: &mut Self| {
            let half = if app.side() == 0 { a } else { b };
            let right = size.0 - half.right();
            app.layout_pane(size, half.x, Inset { top, right });
        };
        self.on_focused(place);
        if let Some(split) = &mut self.split
            && !split.away
        {
            split.other.details.copy_columns(&self.details);
        }
        self.on_other(place);
    }

    fn layout_pane(&mut self, size: (f32, f32), left: f32, inset: Inset) {
        if self.details.left() != left || self.details.inset() != inset {
            self.pages.geometry_changed();
        }
        let away = self.away();
        self.details.place(inset, away);
        self.details.reserve_below(
            size,
            left,
            self.pane.as_ref().map_or(0, RealPaneListing::row_count),
            self.pane.as_ref().is_some_and(|pane| self.pages.lost(pane)),
        );
    }

    pub(super) fn split_button_rect(&self, w: f32) -> Option<Rect> {
        let more = self.command_button_rect(w)?;
        let x = more.x - self.skin.nav_gap - more.w;
        (x >= self.skin.address_rect(w).right() + self.skin.nav_gap).then_some(Rect { x, ..more })
    }

    // ---- life of a split ----

    fn new_side(&mut self) -> Side {
        self.parts.serial = self.parts.serial.checked_add(1).expect("splits exhausted");
        Side {
            history: History::default(),
            queued_visit: None,
            hidden_reveal: None,
            details_disarmed: false,
            address: AddressBar::new(self.skin, self.state.process.caches.net.clone()),
            pane: None,
            listing_wake: ListingWake::default(),
            select_name: None,
            select_parent_entry: false,
            details: self.details.for_split(self.parts.serial),
            tree: tree::Live::default(),
            thumbs: self.thumbs.sibling(),
            pages: pages::Pages::default(),
            active: None,
            restore: None,
            awaiting_ready: None,
        }
    }

    fn install_split(&mut self) {
        self.lend_folders();
        let other = self.new_side();
        let ratio = self.window().active_tab().split_ratio();
        self.split = Some(Split {
            other,
            away: false,
            splitter: cut(ratio),
            moved: false,
            strips: [None, None],
            over_divider: false,
        });
        self.thumbs.share(true);
        self.on_other(|app| app.thumbs.share(true));
    }

    /// The app's fields follow the core's active tab, which may have one pane or two.
    /// The pane with the focus is shown by the caller.
    pub(super) fn sync_split(&mut self, cx: &mut impl InputHost, now: Instant) {
        if !self.window().active_tab().is_split() {
            self.drop_split();
            return;
        }
        if self.split.is_none() {
            self.install_split();
            self.divide_folders();
            self.on_other(|app| app.show_pane(cx, now, true));
        }
    }

    fn drop_split(&mut self) {
        if let Some(split) = self.split.take() {
            self.unite_folders(split.other.tree);
            self.thumbs.share(false);
            self.parts.pressed = None;
            self.parts.hover = None;
        }
    }

    /// Before the tab hides. Runs after the core has already moved on, so without it.
    pub(super) fn park_other(&mut self, cx: &mut impl InputHost) {
        if self.split.is_none() {
            return;
        }
        // Its timers have their own names only while it is away.
        for name in [
            "other-details",
            "other-listing",
            "other-tree",
            "other-recovery",
        ] {
            cx.cancel_timer(name);
        }
        self.swap_sides();
        self.park_pane(cx);
        self.swap_sides();
        self.drop_split();
    }

    pub(super) fn cancel_other(&mut self) {
        self.on_other(|app| {
            app.thumbs.retire();
            app.pages.cancel();
            app.tree.close();
        });
    }

    /// Divide the tab. The new pane gets the focus.
    fn begin_split(&mut self, cx: &mut impl InputHost) {
        let now = cx.now();
        self.commit_tab(true);
        self.leave_pane();
        if !self.window_mut().split() {
            return;
        }
        self.install_split();
        self.swap_focus();
        self.divide_folders();
        self.show_pane(cx, now, true);
        self.settle_focus(cx);
    }

    /// Close the pane without the focus. What it showed is kept for the next split.
    fn end_split(&mut self, cx: &mut impl InputHost) {
        let now = cx.now();
        self.on_other(|app| {
            app.commit_tab(true);
            app.finish_travel_to_other(cx);
            app.stop_tree(cx);
            app.thumbs.retire();
            app.pages.cancel();
            if let Some(pane) = &mut app.pane {
                pane.suspend_with_rows(now);
            }
        });
        for name in ["other-details", "other-listing", "other-recovery"] {
            cx.cancel_timer(name);
        }
        self.window_mut().unsplit(false);
        self.drop_split();
        self.capture_session();
        self.sync_tabs(cx, now, false);
        self.invalidate_view_buttons();
        self.layout_content(cx.size());
        self.schedule_details(cx);
        cx.request_redraw_all();
    }

    fn finish_travel_to_other(&mut self, cx: &mut impl InputHost) {
        self.queued_visit = None;
        cx.cancel_timer(self.lane("details"));
    }

    pub(super) fn capture_session(&mut self) {
        self.session
            .capture(self.state.window(self.window_key).expect("live window"));
    }

    /// What Windows still sends of a composition that is about to be cancelled is for
    /// nobody, least of all for the pane that has the focus by then.
    fn abandon_composition(&mut self) {
        self.tabs
            .abandon_composition(self.details.composing() || self.address.composing());
    }

    /// The pane loses the focus but stays on screen.
    fn leave_pane(&mut self) {
        self.abandon_composition();
        self.queued_visit = None;
        self.pages.blur();
        self.details.blur();
        self.details.clear_hover();
        self.invalidate_view_buttons();
    }

    fn swap_focus(&mut self) {
        self.swap_sides();
        let Some(split) = &mut self.split else { return };
        // The bar with the workers stays in the bar. Only where it stands changes hands.
        std::mem::swap(&mut self.address, &mut split.other.address);
        let side = &mut split.other;
        let to = |pane: &Option<RealPaneListing>, address: &AddressBar| {
            pane.as_ref()?;
            address.base().as_folder().cloned()
        };
        let here = to(&self.pane, &side.address);
        let there = to(&side.pane, &self.address);
        show_at(&mut self.address, here);
        show_at(&mut side.address, there);
        split.moved = true;
    }

    /// Give the focus to the other pane. `settle_focus` must follow.
    pub(super) fn switch_pane(&mut self) -> bool {
        if self.split.is_none() {
            return false;
        }
        self.leave_pane();
        self.window_mut().focus_other_pane();
        self.swap_focus();
        true
    }

    /// After the focus moved: each pane's timers under its new name, the bar and the session.
    pub(super) fn settle_focus(&mut self, cx: &mut impl InputHost) {
        if !self
            .split
            .as_mut()
            .is_some_and(|split| std::mem::take(&mut split.moved))
        {
            return;
        }
        cx.cancel_ime_composition();
        cx.clear_ime_focus();
        cx.schedule_address(&self.address);
        self.layout_content(cx.size());
        self.schedule_recovery(cx);
        self.schedule_details(cx);
        self.on_other(|app| {
            app.schedule_recovery(cx);
            app.schedule_details(cx);
        });
        self.capture_session();
        cx.request_redraw_all();
    }

    fn focus_side(&mut self, cx: &mut impl InputHost, side: usize) {
        if self.split.is_some() && self.side() != side {
            self.abandon_composition();
            self.address.blur();
            self.sidebar.blur();
            self.switch_pane();
            self.settle_focus(cx);
        }
    }

    pub(super) fn split_command(&mut self, cx: &mut impl InputHost, id: palette_ui::CommandId) {
        use palette_ui::CommandId as Id;
        match id {
            Id::Split if self.split.is_none() => self.begin_split(cx),
            Id::Split => self.end_split(cx),
            Id::SwitchPane => {
                self.switch_pane();
                self.settle_focus(cx);
            }
            Id::SwapPanes => {
                self.window_mut().swap_panes();
                self.parts.pressed = None;
                self.layout_content(cx.size());
                self.capture_session();
            }
            Id::SameFolder => {
                if let Some(folder) = self.here().cloned() {
                    self.on_other(|app| {
                        let dest = Destination {
                            folder,
                            select: None,
                        };
                        app.navigate(cx, dest);
                    });
                }
            }
            Id::DividerLeft => self.nudge(cx, -STEP),
            Id::DividerRight => self.nudge(cx, STEP),
            Id::EvenSplit => {
                if let Some(split) = &mut self.split {
                    split.splitter.reset();
                }
                self.divider_moved(cx, true);
            }
            _ => return,
        }
        cx.request_redraw_all();
    }

    fn nudge(&mut self, cx: &mut impl InputHost, by: f32) {
        let area = self.split_area(cx.size(), self.content_left(cx.size()));
        if let Some(split) = &mut self.split {
            let at = split.splitter.position(area.w) + by * area.w;
            split.splitter.set_position(at, area.w);
        }
        self.divider_moved(cx, true);
    }

    fn ratio(&self) -> u16 {
        match self.split.as_ref().map(|split| split.splitter.hold()) {
            Some(Hold::Ratio(ratio)) => (ratio * 1000.).round() as u16,
            _ => EVEN_SPLIT,
        }
    }

    fn divider_moved(&mut self, cx: &mut impl InputHost, settled: bool) {
        if settled {
            let ratio = self.ratio();
            self.window_mut().set_split_ratio(ratio);
            self.capture_session();
        }
        self.layout_content(cx.size());
        cx.request_redraw_all();
    }

    // ---- input ----

    pub(super) fn divider_held(&self) -> bool {
        self.split
            .as_ref()
            .is_some_and(|split| split.splitter.dragging())
    }

    fn part_at(&self, w: f32, x: f32, y: f32) -> Option<Part> {
        if self.split_button_rect(w).is_some_and(|r| r.contains(x, y)) {
            return Some(Part::Button);
        }
        let split = self.split.as_ref()?;
        for (side, strip) in split.strips.iter().enumerate() {
            let Some(strip) = strip else { continue };
            if !strip.bounds.contains(x, y) || self.folder_of(side) != strip.folder.as_ref() {
                continue;
            }
            if strip.close.contains(x, y) {
                return Some(Part::Close(side));
            }
            let crumb = strip.crumbs.iter().find(|(_, _, r)| r.contains(x, y));
            return crumb.map(|(depth, _, _)| Part::Crumb(side, *depth));
        }
        None
    }

    #[cfg(test)]
    pub(super) fn part_center(&self, part: Part) -> Option<(f32, f32)> {
        let rect = match part {
            Part::Button => self.split_button_rect(1280.)?,
            Part::Close(side) => self.split.as_ref()?.strips[side].as_ref()?.close,
            Part::Crumb(side, depth) => {
                let strip = self.split.as_ref()?.strips[side].as_ref()?;
                strip.crumbs.iter().find(|(i, _, _)| *i == depth)?.2
            }
        };
        Some((rect.cx(), rect.cy()))
    }

    #[cfg(test)]
    pub(super) fn half_for_test(&self, side: usize) -> Rect {
        self.half((1280., 800.), side).unwrap()
    }

    #[cfg(test)]
    pub(super) fn hovered_part_for_test(&self) -> Option<Part> {
        self.parts.hover
    }

    fn act_on(&mut self, cx: &mut impl InputHost, part: Part) {
        match part {
            Part::Button => self.split_command(cx, palette_ui::CommandId::Split),
            Part::Close(side) => {
                self.focus_side(cx, 1 - side);
                self.end_split(cx);
            }
            Part::Crumb(side, depth) => {
                self.focus_side(cx, side);
                let folder = self.address.base().as_folder().and_then(|folder| {
                    let segments = folder.segments().get(..depth)?.to_vec();
                    Some(FolderPath::new(folder.root().clone(), segments))
                });
                if let Some(folder) = folder {
                    self.navigate(
                        cx,
                        Destination {
                            folder,
                            select: None,
                        },
                    );
                }
            }
        }
    }

    /// A key, a command or a lost window lets go of the divider where it is, and then does
    /// its own work.
    pub(super) fn interrupt_divider(&mut self, cx: &mut impl InputHost, event: &Event) {
        let ends = match event {
            Event::Key(_) | Event::MenuKey { .. } | Event::CloseRequested => true,
            #[cfg(feature = "a11y")]
            Event::Action(_) => true,
            _ => press::is_lost(event),
        };
        if ends && self.divider_held() {
            self.let_go(cx);
        }
    }

    fn let_go(&mut self, cx: &mut impl InputHost) {
        if let Some(split) = &mut self.split {
            split.splitter.release();
        }
        self.divider_moved(cx, true);
    }

    /// The address bar has something open over the panes, and this event is for that.
    pub(super) fn under_address(&self, event: &Event) -> bool {
        let point = match event {
            Event::Press { x, y, .. }
            | Event::Release { x, y, .. }
            | Event::PointerMove { x, y } => Some((*x, *y)),
            Event::Wheel { .. } => self.parts.pointer,
            _ => return false,
        };
        // An open menu also takes the press that closes it.
        self.address.modal_popup() || point.is_some_and(|(x, y)| self.address.covers(x, y))
    }

    /// Nothing below the pointer is hovered or pressed any more.
    pub(super) fn pointer_covered(&mut self, cx: &mut impl InputHost, event: &Event) {
        match event {
            Event::PointerMove { x, y } => {
                self.parts.pointer = Some((*x, *y));
                self.hover_parts(cx, -1., -1.);
                self.on_other(|app| app.dispatch_details(cx, &Event::PointerLeave, false));
            }
            Event::Release {
                button: Button::Left,
                ..
            } if self.parts.pressed.take().is_some() => cx.request_redraw_all(),
            _ => {}
        }
    }

    /// Over the column edges of the pane without the focus.
    pub(super) fn other_cursor(&mut self, cx: &mut impl InputHost) {
        if let Some(cursor) = self.other_view().and_then(|view| view.details.cursor()) {
            cx.set_cursor(cursor);
        }
    }

    /// A gesture on the divider owns the pointer, before any pane sees it.
    pub(super) fn divider_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if !self.divider_held() {
            return false;
        }
        let area = self.split_area(cx.size(), self.content_left(cx.size()));
        let Some(split) = &mut self.split else {
            return false;
        };
        match event {
            Event::PointerMove { x, y } => {
                self.parts.pointer = Some((*x, *y));
                cx.set_cursor(Cursor::ResizeEw);
                if split.splitter.drag(area, Axis::Horizontal, *x, *y) {
                    self.divider_moved(cx, false);
                }
                true
            }
            Event::Release {
                button: Button::Left,
                ..
            } => {
                self.let_go(cx);
                true
            }
            Event::Press { .. } | Event::Wheel { .. } | Event::PointerLeave => true,
            _ => false,
        }
    }

    /// The divider, the strips, the Split button, and what the pane under the pointer needs
    /// without having the focus. Runs when no pane, menu or field holds the pointer.
    pub(super) fn split_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        let size = cx.size();
        match event {
            Event::PointerMove { x, y } => {
                self.parts.pointer = Some((*x, *y));
                self.hover_parts(cx, *x, *y);
                self.on_other(|app| app.dispatch_details(cx, event, false));
                if self.split.as_ref().is_some_and(|split| split.over_divider) {
                    cx.set_cursor(Cursor::ResizeEw);
                    self.details.clear_hover();
                    return true;
                }
                false
            }
            Event::PointerLeave => {
                self.parts.pointer = None;
                self.hover_parts(cx, -1., -1.);
                self.on_other(|app| app.dispatch_details(cx, event, false));
                false
            }
            Event::Wheel { .. } => {
                let side = 1 - self.side();
                let over = self.parts.pointer.is_some_and(|(x, y)| {
                    self.half(size, side)
                        .is_some_and(|half| half.contains(x, y))
                });
                over && self
                    .on_other(|app| app.dispatch_details(cx, event, false))
                    .is_some()
            }
            Event::Press {
                x,
                y,
                button,
                clicks,
            } => {
                self.parts.pointer = Some((*x, *y));
                let left = *button == Button::Left;
                if left && self.press_divider(cx, *x, *y, *clicks) {
                    return true;
                }
                if left && let Some(part) = self.part_at(size.0, *x, *y) {
                    if let Part::Crumb(side, _) | Part::Close(side) = part {
                        self.focus_side(cx, side);
                    }
                    self.details.disarm_file_click();
                    self.parts.pressed = Some(part);
                    cx.forget_click();
                    cx.request_redraw_all();
                    return true;
                }
                let side = 1 - self.side();
                if self
                    .half(size, side)
                    .is_some_and(|half| half.contains(*x, *y))
                {
                    self.focus_side(cx, side);
                }
                // Nothing on a strip is for the rows below it.
                self.half(size, self.side())
                    .is_some_and(|half| half.contains(*x, *y) && *y < half.y + self.skin.strip_h)
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                let Some(part) = self.parts.pressed.take() else {
                    return false;
                };
                cx.request_redraw_all();
                if self.part_at(size.0, *x, *y) == Some(part) {
                    self.act_on(cx, part);
                }
                true
            }
            #[cfg(feature = "a11y")]
            Event::Action(request) => self.split_action(cx, request, event),
            _ if press::is_lost(event) => {
                self.parts.pressed = None;
                self.on_other(|app| {
                    app.pages.blur();
                    if !matches!(event, Event::Focus(false)) {
                        app.pages.geometry_changed();
                    }
                    app.dispatch_details(cx, event, false);
                });
                false
            }
            _ => false,
        }
    }

    fn press_divider(&mut self, cx: &mut impl InputHost, x: f32, y: f32, clicks: u32) -> bool {
        let area = self.split_area(cx.size(), self.content_left(cx.size()));
        let Some(split) = &mut self.split else {
            return false;
        };
        if !split.splitter.press(area, Axis::Horizontal, x, y) {
            return false;
        }
        if clicks == 2 {
            split.splitter.release();
            split.splitter.reset();
            self.divider_moved(cx, true);
        }
        self.details.disarm_file_click();
        cx.set_cursor(Cursor::ResizeEw);
        cx.request_redraw_all();
        true
    }

    fn hover_parts(&mut self, cx: &mut impl InputHost, x: f32, y: f32) {
        let size = cx.size();
        let part = self.part_at(size.0, x, y);
        let area = self.split_area(size, self.content_left(size));
        let over = self
            .split
            .as_ref()
            .is_some_and(|split| split.splitter.hit(area, Axis::Horizontal, x, y));
        let mut changed = std::mem::replace(&mut self.parts.hover, part) != part;
        if let Some(split) = &mut self.split {
            changed |= std::mem::replace(&mut split.over_divider, over) != over;
        }
        if changed {
            cx.request_redraw_all();
        }
    }

    /// Alt+Shift+Left and Right move the divider, as in Windows Terminal.
    pub(super) fn split_key(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        use palette_ui::CommandId as Id;
        let Event::Key(k) = event else { return false };
        let mods = |ctrl, alt| Mods {
            ctrl,
            alt,
            shift: true,
            ..Mods::default()
        };
        let id = match &k.name {
            Some(KeyName::Char('s' | 'S')) if k.mods == mods(true, false) && !k.repeat => Id::Split,
            Some(KeyName::Left) if k.mods == mods(false, true) => Id::DividerLeft,
            Some(KeyName::Right) if k.mods == mods(false, true) => Id::DividerRight,
            _ => return false,
        };
        if cx.focused()
            && self.address.permits_shortcut(event)
            && !self.details.composing()
            && !self.details.captured()
            && !self.pages.captured()
            && self.pressed.held().is_none()
            && self.command_availability(id).is_ok()
        {
            self.split_command(cx, id);
        }
        true
    }

    /// The next stop of Tab or F6 when it leaves the pane: the panes come left before right.
    /// `true` when the focus went to the other pane.
    pub(super) fn step_panes(&mut self, from: Region, to: Region, back: bool) -> bool {
        if self.split.is_none() {
            return false;
        }
        let in_pane = |region| matches!(region, Region::Rows | Region::Header);
        let left = self.side() == 0;
        let other = match (in_pane(from), in_pane(to)) {
            // Into the panes from the front or from behind.
            (false, true) => left == back,
            (true, false) => left != back,
            _ => false,
        };
        other && self.switch_pane()
    }

    // ---- painting ----

    pub(super) fn draw_split(&mut self, p: &mut Painter, size: (f32, f32)) {
        let Some(rects) = self.halves(size, self.content_left(size)) else {
            return;
        };
        let focused = self.side();
        for side in 0..2 {
            let half = if side == 0 { rects.0 } else { rects.2 };
            let bounds = Rect::new(half.x, half.y, half.w, self.skin.strip_h.min(half.h));
            let strip = self.draw_strip(p, bounds, side, side == focused);
            if let Some(split) = &mut self.split {
                split.strips[side] = strip;
            }
        }
        let split = self.split.as_ref().expect("checked above");
        let hot = split.over_divider || split.splitter.dragging();
        splitter::draw(p, &self.pal, rects, Axis::Horizontal, hot);
    }

    fn draw_strip(
        &self,
        p: &mut Painter,
        bounds: Rect,
        side: usize,
        focused: bool,
    ) -> Option<Strip> {
        let (s, pal) = (self.skin, &self.pal);
        let folder = self.folder_of(side).cloned();
        let clip = p.clip(bounds);
        let px = p.px();
        p.fill(bounds, pal.page);
        if focused {
            p.fill(Rect { h: 2., ..bounds }, pal.accent);
        }
        p.fill(
            Rect::new(bounds.x, bounds.bottom() - px, bounds.w, px),
            pal.line,
        );
        let cy = bounds.y + 2. + (bounds.h - 2. - px) / 2.;
        let ink = if focused { pal.text } else { pal.muted };
        let look = |part| {
            if self.parts.pressed == Some(part) {
                Some(pal.press)
            } else {
                (self.parts.hover == Some(part)).then_some(pal.hover)
            }
        };
        let close = Rect::new(bounds.right() - 26., cy - 10., 20., 20.);
        if let Some(fill) = look(Part::Close(side)) {
            p.rbox(close, s.small_radius, fill);
        }
        p.icon(glyph::CLOSE, 8.5, close.cx(), close.cy(), ink);

        let names: Vec<String> = match &folder {
            Some(folder) => std::iter::once(folder.root().display_string())
                .chain(folder.segments().iter().cloned())
                .collect(),
            None => vec!["Home".into()],
        };
        const PAD: f32 = 6.;
        const CHEVRON: f32 = 12.;
        const GAP: f32 = 2.;
        let last = names.len() - 1;
        let face = |i| if i == last { Face::Semibold } else { Face::Ui };
        let size = s.strip_font;
        let widths: Vec<f32> = names
            .iter()
            .enumerate()
            .map(|(i, name)| p.measure(face(i), size, name) + 2. * PAD)
            .collect();
        let dots = p.measure(Face::Ui, size, "…") + 2. * PAD;
        let gap = CHEVRON + 2. * GAP;
        let start = bounds.x + 10.;
        let room = (close.x - GAP - start).max(0.);
        let first = fitting(&widths, gap, dots, room);
        let mut x = start;
        let mut crumbs = vec![];
        if first > 0 && dots + gap + widths[last] <= room {
            p.text(Face::Ui, size, x + PAD, cy, "…", ink, dots);
            x += dots + GAP;
            p.icon(glyph::RIGHT, CHEVRON, x + CHEVRON / 2., cy, pal.faint);
            x += CHEVRON + GAP;
        }
        for i in first..=last {
            let w = widths[i].min((close.x - GAP - x).max(0.));
            let rect = Rect::new(x, cy - 10.5, w, 21.);
            // Home has no folder to go to.
            if folder.is_some() {
                if let Some(fill) = look(Part::Crumb(side, i)) {
                    p.rbox(rect, s.small_radius, fill);
                }
                crumbs.push((i, names[i].clone(), rect));
            }
            let room = (w - 2. * PAD).max(0.);
            p.text(face(i), size, x + PAD, cy, &names[i], ink, room);
            x += w + GAP;
            if i < last {
                p.icon(glyph::RIGHT, CHEVRON, x + CHEVRON / 2., cy, pal.faint);
                x += CHEVRON + GAP;
            }
        }
        let (left, top, right, bottom) = p.dev_rect(bounds);
        p.restore(clip);
        let whole = clip.0 <= left && clip.1 <= top && clip.2 >= right && clip.3 >= bottom;
        let old = self.split.as_ref()?.strips[side].as_ref();
        // A clipped frame leaves an unchanged strip as usable as it was.
        (whole || old.is_some_and(|old| old.bounds == bounds && old.folder == folder)).then_some(
            Strip {
                bounds,
                folder,
                crumbs,
                close,
            },
        )
    }

    pub(super) fn draw_split_button(&self, p: &mut Painter, w: f32) {
        let Some(rect) = self.split_button_rect(w) else {
            return;
        };
        let (s, pal) = (self.skin, &self.pal);
        let hover = self.parts.hover == Some(Part::Button);
        let fill = if hover && self.parts.pressed == Some(Part::Button) {
            Some(pal.press)
        } else if self.split.is_some() {
            Some(pal.on)
        } else {
            hover.then_some(pal.hover)
        };
        if let Some(fill) = fill {
            p.rbox(rect, s.radius, fill);
        }
        let cy = ((s.title_h + s.bar_h * 0.5) * p.scale - 0.5).round() / p.scale;
        p.icon(glyph::SPLIT, s.icon_size, rect.cx(), cy, pal.text);
    }

    // ---- the other pane as a destination ----

    /// Copy or move the selection into the other pane's folder. The paths are spelled out by
    /// whoever runs the result: a selection can be large, so not on the window's thread.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "asked for by the operation queue, M3 task 6")
    )]
    pub(super) fn to_other_pane(
        &self,
        effect: Effect,
    ) -> Result<impl FnOnce() -> ToOtherPane + Send + 'static, &'static str> {
        let split = self.split.as_ref().ok_or("not split")?;
        self.selection_ready()?;
        let to = match split.other.pane.as_ref().map(RealPaneListing::phase) {
            Some(PanePhase::Ready { location }) => location.as_folder().cloned(),
            None => None,
            _ => return Err("the other pane is not ready"),
        }
        .ok_or("the other pane shows no folder")?;
        if self.address.base().as_folder() == Some(&to) {
            return Err("both panes show the same folder");
        }
        let paths = self
            .pane
            .as_ref()
            .and_then(|pane| self.details.selected_paths(pane))
            .ok_or("folder is loading")?;
        Ok(move || ToOtherPane {
            effect,
            sources: paths(),
            to,
        })
    }

    pub(super) fn split_available(&self, id: palette_ui::CommandId) -> Result<(), &'static str> {
        use palette_ui::CommandId as Id;
        match id {
            Id::Split => return Ok(()),
            _ if self.split.is_none() => return Err("not split"),
            Id::SameFolder if self.here().is_none() => {
                return Err("no folder open");
            }
            Id::SameFolder if self.here() == self.there() => {
                return Err("already the same folder");
            }
            Id::EvenSplit if self.ratio() == EVEN_SPLIT => return Err("already even"),
            _ => {}
        }
        Ok(())
    }

    pub(super) fn split_label(&self) -> &'static str {
        if self.split.is_some() {
            "End split"
        } else {
            "Split"
        }
    }
}

#[cfg(feature = "a11y")]
mod accessible {
    use super::*;
    use accesskit::{Action, ActionRequest, Node, NodeId, Role};

    const SIDES: [&str; 2] = ["Left pane", "Right pane"];
    const DIVIDER: &str = "Split.Divider";
    const BUTTON: &str = "Split.Button";

    fn author(part: Part) -> String {
        match part {
            Part::Button => BUTTON.into(),
            Part::Crumb(side, depth) => format!("Split.{side}.Folder.{depth}"),
            Part::Close(side) => format!("Split.{side}.Close"),
        }
    }

    impl MdfileApp {
        pub(super) fn split_action(
            &mut self,
            cx: &mut impl InputHost,
            request: &ActionRequest,
            event: &Event,
        ) -> bool {
            let target = request.target_node;
            if target == a11y::id(DIVIDER) {
                match request.action {
                    Action::Increment => self.nudge(cx, STEP),
                    Action::Decrement => self.nudge(cx, -STEP),
                    _ => {}
                }
                return true;
            }
            if let Some(part) = self
                .parts()
                .into_iter()
                .find(|part| a11y::id(&author(*part)) == target)
            {
                if request.action == Action::Click {
                    self.act_on(cx, part);
                }
                return true;
            }
            let Some(split) = &self.split else {
                return false;
            };
            let side = &split.other;
            if side.pages.owns_node(target) || side.details.owns_node(side.pane.as_ref(), target) {
                if matches!(request.action, Action::ScrollIntoView) {
                    self.on_other(|app| app.dispatch_details(cx, event, false));
                    return true;
                }
                // Then it is an ordinary action on the pane with the focus.
                self.focus_side(cx, 1 - self.side());
            }
            false
        }

        fn parts(&self) -> Vec<Part> {
            let mut parts = vec![Part::Button];
            for (side, strip) in self.split.iter().flat_map(|s| s.strips.iter().enumerate()) {
                let Some(strip) = strip else { continue };
                if self.folder_of(side) == strip.folder.as_ref() {
                    parts.extend(strip.crumbs.iter().map(|(i, _, _)| Part::Crumb(side, *i)));
                    parts.push(Part::Close(side));
                }
            }
            parts
        }

        pub(in crate::app) fn split_button_node(
            &self,
            tree: &mut a11y::Tree,
            children: &mut Vec<NodeId>,
        ) {
            let Some(rect) = self.split_button_rect(self.commands.window_size().0) else {
                return;
            };
            let id = a11y::id(BUTTON);
            let mut node = a11y::button(self.split_label(), BUTTON, rect, false);
            node.remove_action(Action::Focus);
            node.set_toggled(self.split.is_some().into());
            tree.add(id, node);
            children.push(id);
        }

        /// The two panes in reading order, the divider between them. `focused` and `other`
        /// are the roots of their contents.
        pub(in crate::app) fn split_nodes(
            &self,
            tree: &mut a11y::Tree,
            children: &mut Vec<NodeId>,
            focused: NodeId,
            other: NodeId,
        ) {
            let Some(split) = &self.split else { return };
            let size = self.commands.window_size();
            for (side, name) in SIDES.into_iter().enumerate() {
                let folder = self.folder_of(side);
                let mut inside = vec![];
                if let Some(strip) = &split.strips[side]
                    && folder == strip.folder.as_ref()
                {
                    for (depth, folder, rect) in &strip.crumbs {
                        let name = format!("Go to {folder}");
                        let author = author(Part::Crumb(side, *depth));
                        let mut node = a11y::button(&name, &author, *rect, false);
                        node.remove_action(Action::Focus);
                        tree.add(a11y::id(&author), node);
                        inside.push(a11y::id(&author));
                    }
                    let author = author(Part::Close(side));
                    let close = format!("Close {}", name.to_lowercase());
                    let mut node = a11y::button(&close, &author, strip.close, false);
                    node.remove_action(Action::Focus);
                    tree.add(a11y::id(&author), node);
                    inside.push(a11y::id(&author));
                }
                inside.push(if side == self.side() { focused } else { other });
                let id = a11y::id(&format!("Split.{side}"));
                let mut group = Node::new(Role::Group);
                group.set_label(format!("{name}: {}", place_name(folder)));
                if let Some(half) = self.half(size, side) {
                    group.set_bounds(a11y::bounds(half));
                }
                group.set_children(inside);
                tree.add(id, group);
                children.push(id);
                if side == 0 {
                    let mut node = Node::new(Role::Splitter);
                    node.set_label("Divider between the panes");
                    node.set_author_id(DIVIDER);
                    node.set_numeric_value(f64::from(self.ratio()) / 10.);
                    node.set_min_numeric_value(0.);
                    node.set_max_numeric_value(100.);
                    node.set_numeric_value_step(f64::from(STEP) * 100.);
                    node.add_action(Action::Increment);
                    node.add_action(Action::Decrement);
                    if let Some((_, grip, _)) = self.halves(size, self.content_left(size)) {
                        node.set_bounds(a11y::bounds(grip));
                    }
                    tree.add(a11y::id(DIVIDER), node);
                    children.push(a11y::id(DIVIDER));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strip_drops_the_folders_furthest_up_first() {
        let widths = [30., 40., 50., 60.];
        assert_eq!(fitting(&widths, 10., 20., 1000.), 0);
        assert_eq!(fitting(&widths, 10., 20., 210.), 0);
        // The root goes, and the dots need room of their own.
        assert_eq!(fitting(&widths, 10., 20., 209.), 1);
        assert_eq!(fitting(&widths, 10., 20., 200.), 1);
        assert_eq!(fitting(&widths, 10., 20., 199.), 2);
        assert_eq!(fitting(&widths, 10., 20., 10.), 3);
        assert_eq!(fitting(&[30.], 10., 20., 10.), 0);
    }

    #[test]
    fn a_saved_ratio_comes_back_and_reset_is_even() {
        for ratio in [0, 250, 500, 731, 1000] {
            let mut cut = cut(ratio);
            assert!((cut.position(2000.) - 2. * f32::from(ratio)).abs() <= LEAST);
            if (250..=750).contains(&ratio) {
                assert_eq!(cut.position(2000.), 2. * f32::from(ratio));
            }
            cut.reset();
            assert_eq!(cut.position(2000.), 1000.);
        }
    }
}
