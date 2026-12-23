use super::*;
use crate::gridview::{Anchor, Layout, Size, Style, Thumbnail, Thumbnails, thumbnail::Controller};
use mdfile_core::listing::CompactEntry;
use mdfile_core::session::View;
use mdfile_core::state::ScrollState;
use mdshared_ui::{gfx::Painter, grid::Nav, theme::Palette};

#[derive(Default)]
pub(super) struct Preview {
    // Tree shares the Details table and paints it with open folders inline.
    view: View,
    size: Size,
    // Accumulate keyboard and wheel input here. Only a complete pane paint
    // publishes this geometry to pointer and accessibility clients.
    pub(super) layout: Option<Layout>,
    pub(super) valid: bool,
    pub(super) shown: Option<Layout>,
    area: Option<Rect>,
}

struct Icons;
impl Thumbnails for Icons {
    fn request(&mut self, _: usize, _: &CompactEntry<'_>, _: u32) -> Thumbnail<'_> {
        Thumbnail::Icon
    }
}

impl Details {
    pub fn grid_view(&self) -> bool {
        self.grid.view == View::Grid
    }

    fn sync_grid(&mut self) -> &mut Layout {
        let area = self.grid_area();
        let count = self.rows.count;
        let size = self.grid.size;
        let layout = self
            .grid
            .layout
            .get_or_insert_with(|| Layout::new(area, size, count, 0.));
        layout.set_count(count);
        layout.resize(area, size);
        layout
    }

    // ScrollState belongs to the descriptor's view. Grid stores a fractional
    // cell offset (or negative gap pixels), so copies can use another zoom.
    pub(super) fn grid_position(&self, pane: &RealPaneListing) -> Option<ScrollState> {
        if !self.grid_view() {
            return None;
        }
        let layout = self.grid.layout?;
        let anchor = layout.anchor();
        Some(ScrollState {
            top: pane.row(anchor.index).map(|entry| entry.name.to_owned()),
            offset: anchor.offset as f32,
            vertical: layout.offset() as f32,
            horizontal: 0.,
        })
    }

    pub(super) fn restore_grid(&mut self, position: &ScrollState, index: Option<usize>) {
        self.grid.valid = false;
        let layout = self.sync_grid();
        if let Some(index) = index {
            layout.restore_anchor(Anchor {
                index,
                offset: position.offset.into(),
            });
        } else {
            layout.scroll_to(position.vertical.into());
        }
    }

    // A selection made in the provisional table supersedes any incoming
    // bookmark. The final sort remapped that table, but no Grid existed yet.
    pub fn seed_stream_grid(&mut self) {
        if self.grid_view() && self.grid.layout.is_none() {
            self.restore_grid(&ScrollState::default(), Some(self.rows.visible().start));
        }
    }

    pub(super) fn remap_grid(&mut self, count: usize, map: impl FnOnce(usize) -> Option<usize>) {
        if let Some(layout) = &mut self.grid.layout {
            let anchor = layout.anchor();
            let next = map(anchor.index);
            layout.set_count(count);
            if let Some(index) = next {
                layout.restore_anchor(Anchor { index, ..anchor });
            } else {
                layout.scroll_to(layout.offset());
            }
        }
    }

    pub fn grid_transition(&self, pane: &RealPaneListing) -> bool {
        let ready = self.grid_ready(pane);
        if ready {
            !self.grid.valid
                || self.grid.area != Some(self.grid_area())
                || self.grid.shown.is_none()
        } else {
            self.grid.shown.is_some()
        }
    }

    pub fn grid_blocks_selection(&self, pane: &RealPaneListing, event: &Event) -> bool {
        match *event {
            Event::Press { button, x, y, .. } => {
                self.grid_transition(pane)
                    || self.unpainted_tree_press(event)
                    || (self.grid_ready(pane)
                        && (button != Button::Left || !self.grid_area().contains(x, y)))
            }
            Event::Key(_) | Event::Text(_) => self.grid_transition(pane),
            _ => false,
        }
    }

    pub fn view(&self) -> View {
        self.grid.view
    }

    pub fn set_view(&mut self, view: View) {
        let enabled = view == View::Grid;
        if self.grid.view == view {
            return;
        }
        self.blur();
        self.focus_rows();
        if self.tree_view() {
            // The other views know only the pane's own rows.
            self.drop_frame();
            self.tree = Default::default();
        }
        // Retire both extracted activations and served accessibility IDs,
        // even on a round trip to the same view in the same listing.
        self.owner = self.owner.checked_add(1).expect("pane epochs exhausted");
        self.grid.view = view;
        self.grid.valid = false;
        if let Some(i) = self.selection().cursor() {
            if enabled {
                self.reveal_grid(i);
            } else {
                self.rows.scroll = self.rows.reveal(i);
            }
        }
    }

    pub fn grid_size(&self) -> Size {
        self.grid.size
    }

    pub fn set_grid_size(&mut self, pane: &RealPaneListing, size: Size) {
        if self.grid.size != size {
            self.grid.size = size;
            if self.grid_view() {
                self.sync_grid();
                self.grid_scrolled(pane);
            }
        }
    }

    // A hidden-child reveal can still reset the viewport. Replace an
    // outstanding wheel bookmark without taking ownership of selection.
    pub(super) fn grid_scrolled(&mut self, pane: &RealPaneListing) {
        self.grid.valid = false;
        if self.stream_scroll.is_some() {
            self.stream_scroll = Some(self.save_scroll(pane));
        }
    }

    pub(super) fn reveal_grid(&mut self, row: usize) -> bool {
        if self.grid_view() && !self.provisional {
            let layout = self.sync_grid();
            let before = layout.offset();
            layout.reveal(row);
            if before != layout.offset() {
                self.grid.valid = false;
                return true;
            }
        }
        false
    }

    fn grid_area(&self) -> Rect {
        self.pane_rect((self.status.w, self.status.bottom()))
    }

    fn grid_ready(&self, pane: &RealPaneListing) -> bool {
        self.grid.view == View::Grid
            && matches!(pane.phase(), PanePhase::Ready { .. })
            && !pane.is_showing_previous()
            && !self.blocks_listing()
            && !self.captured()
            && !self.dimmed
    }

    pub(super) fn paint_grid(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        pane: Option<&RealPaneListing>,
        thumbs: Option<&mut Controller>,
    ) -> bool {
        let rect = self.grid_area();
        let clip = p.clip(rect);
        p.restore(clip);
        let (x, y, r, b) = p.dev_rect(rect);
        let full = clip.0 <= x && clip.1 <= y && clip.2 >= r && clip.3 >= b;
        let Some(pane) = pane.filter(|pane| self.grid_ready(pane)) else {
            if full {
                self.grid.shown = None;
                self.grid.valid = false;
            }
            return false;
        };
        let layout = *self.sync_grid();
        let hover = layout.hit(self.pointer.0, self.pointer.1);
        let mut icons = Icons;
        let mut frame = thumbs.map(|c| c.frame(p.scale));
        let thumbnails: &mut dyn Thumbnails = match &mut frame {
            Some(frame) => frame,
            None => &mut icons,
        };
        layout.draw(
            p,
            &Style {
                skin: &self.skin,
                pal,
                selected: self.selection(),
                hover,
                cut: self.cut.as_deref().and_then(|marks| cut_here(marks, pane)),
            },
            |i| pane.row(i),
            thumbnails,
        );
        if full {
            self.grid.valid = true;
            self.grid.area = Some(rect);
            self.grid.shown = Some(layout);
        }
        true
    }

    pub(super) fn grid_input(
        &mut self,
        pane: &RealPaneListing,
        event: &Event,
        mods: Mods,
        disarmed: bool,
    ) -> bool {
        if let Event::Key(k) = event
            && !self.captured()
            && !self.blocks_listing()
            && matches!(pane.phase(), PanePhase::Ready { .. })
            && !self.composing
            && !k.repeat
        {
            let view = match k.name {
                Some(KeyName::F(2)) if k.mods.none() => Some(View::Grid),
                // The host supplies logical characters, including shifted
                // punctuation on US, UK and Turkish layouts.
                // It does not say which key was pressed. So `^`, Shift+3 on a
                // Turkish layout, also makes Ctrl+Shift+6 on a US one choose
                // Tree. No other command uses that shortcut.
                Some(KeyName::Char(c))
                    if k.mods.ctrl && k.mods.shift && !k.mods.alt && !k.mods.control =>
                {
                    match c {
                        '1' | '!' => Some(View::Details),
                        '2' | '@' | '"' | '\'' => Some(View::Grid),
                        '3' | '#' | '£' | '^' => Some(View::Tree),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(view) = view {
                self.set_view(view);
                return true;
            }
        }
        if self.grid_transition(pane) {
            self.first = None;
            let can_accumulate = self.grid_ready(pane)
                && (matches!(
                    event,
                    Event::Wheel { .. } | Event::PointerMove { .. } | Event::PointerLeave
                ) || matches!(event, Event::Key(k) if k.name != Some(KeyName::Enter)));
            if !can_accumulate {
                return matches!(
                    event,
                    Event::Press { .. }
                        | Event::Release { .. }
                        | Event::Wheel { .. }
                        | Event::Key(_)
                        | Event::Text(_)
                );
            }
        } else if self.grid.shown.is_none() {
            return false;
        }
        let area = self.grid_area();
        let cursor = self.selection().cursor();
        self.sync_grid();
        let layout = self.grid.layout.as_mut().unwrap();
        match *event {
            Event::PointerMove { x, y } => {
                self.pointer = (x, y);
                if self
                    .first
                    .as_ref()
                    .is_some_and(|f| (x - f.point.0).abs() >= 4. || (y - f.point.1).abs() >= 4.)
                {
                    self.first = None;
                }
            }
            Event::PointerLeave => {
                self.first = None;
                self.pointer = (-1., -1.);
            }
            Event::Wheel { dy, .. } => {
                self.first = None;
                if dy != 0. && area.contains(self.pointer.0, self.pointer.1) {
                    let before = *layout;
                    let size = self.grid.size;
                    if mods.ctrl {
                        self.grid.size = self.grid.size.step(dy > 0.);
                        layout.resize(area, self.grid.size);
                    } else {
                        layout.scroll_to(layout.offset() - f64::from(dy));
                    }
                    if self.grid.size != size || layout.offset() != before.offset() {
                        self.grid_scrolled(pane);
                    } else {
                        // A clamped wheel must not drop the reflow anchor.
                        *layout = before;
                    }
                }
            }
            Event::Press {
                button,
                clicks,
                x,
                y,
            } => {
                let previous = self.first.take();
                if button != Button::Left || !area.contains(x, y) {
                    return true;
                }
                self.pointer = (x, y);
                self.header_focus = None;
                self.typeahead.reset();
                if let Some(i) = layout.hit(x, y) {
                    self.selected.edit().click(i, mods);
                    if mods.none()
                        && !self.composing
                        && let Some(mut item) = Activation::at(pane, Some(i))
                    {
                        item.pointer_epoch = Some(self.pointer_epoch);
                        item.owner = self.owner;
                        if clicks == 2 && previous.is_some_and(|f| f.released && f.item == item) {
                            self.open = Some(item);
                        } else if clicks == 1 {
                            self.first = Some(FirstPress {
                                item,
                                point: (x, y),
                                released: false,
                            });
                        }
                    }
                } else if !self.selection().is_empty() {
                    self.selected.edit().clear();
                } else {
                    return true;
                }
                self.claim_rows();
            }
            Event::Release {
                button: Button::Left,
                x,
                y,
            } => {
                if let Some(first) = &mut self.first {
                    first.released = (x - first.point.0).abs() < 4.
                        && (y - first.point.1).abs() < 4.
                        && first.item.matches(pane, layout.hit(x, y));
                }
            }
            Event::Key(ref k) => {
                self.first = None;
                if self.header_focus.is_some() {
                    self.header_focus = None;
                    return true;
                }
                if disarmed || k.mods.alt || k.mods.control {
                    return true;
                }
                let nav = match k.name {
                    Some(KeyName::Char('a')) if k.mods.ctrl && !k.mods.shift => {
                        self.select_all();
                        return true;
                    }
                    Some(KeyName::Left) => Nav::Left,
                    Some(KeyName::Right) => Nav::Right,
                    Some(KeyName::Up) => Nav::Up,
                    Some(KeyName::Down) => Nav::Down,
                    Some(KeyName::Home) => Nav::Home,
                    Some(KeyName::End) => Nav::End,
                    Some(KeyName::PageUp) => Nav::PageUp,
                    Some(KeyName::PageDown) => Nav::PageDown,
                    Some(KeyName::Enter) if k.mods.none() && !k.repeat => {
                        if cursor.is_some_and(|i| layout.visible_item(i)) {
                            self.open = Activation::at(pane, self.activation_row());
                            if let Some(item) = &mut self.open {
                                item.owner = self.owner;
                            }
                        }
                        return true;
                    }
                    _ => return true,
                };
                if let Some(i) = layout.navigate(cursor, nav) {
                    self.selected.edit().click(i, k.mods);
                    self.grid.valid = false;
                    self.claim_rows();
                }
            }
            Event::Text(_) => self.first = None,
            _ => return false,
        }
        true
    }
}
