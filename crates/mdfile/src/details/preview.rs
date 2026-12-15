use super::*;
use crate::gridview::{Layout, Size, Style, Thumbnail, Thumbnails};
use mdfile_core::listing::CompactEntry;
use mdfile_core::session::View;
use mdshared_ui::{gfx::Painter, grid::Nav, theme::Palette};

#[derive(Default)]
pub(super) struct Preview {
    enabled: bool,
    size: Size,
    pub(super) scroll: f64,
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
    pub(super) fn grid_transition(&self, pane: &RealPaneListing) -> bool {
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
                    || (self.grid_ready(pane)
                        && (button != Button::Left || !self.grid_area().contains(x, y)))
            }
            Event::Key(_) | Event::Text(_) => self.grid_transition(pane),
            _ => false,
        }
    }

    pub fn view(&self) -> View {
        if self.grid.enabled {
            View::Grid
        } else {
            View::Details
        }
    }

    pub fn set_view(&mut self, view: View) {
        let enabled = view == View::Grid;
        if self.grid.enabled == enabled {
            return;
        }
        self.blur();
        self.focus_rows();
        // Retire both extracted activations and served accessibility IDs,
        // even on a round trip to the same view in the same listing.
        self.owner = self.owner.checked_add(1).expect("pane epochs exhausted");
        self.grid.enabled = enabled;
        self.grid.valid = false;
        if let Some(i) = self.selection().cursor() {
            if enabled {
                self.reveal_grid(i);
            } else {
                self.rows.scroll = self.rows.reveal(i);
            }
        }
    }

    #[cfg(test)]
    pub fn grid_size(&self) -> Size {
        self.grid.size
    }

    pub(super) fn reveal_grid(&mut self, row: usize) {
        if self.grid.enabled {
            let mut layout = Layout::new(
                self.grid_area(),
                self.grid.size,
                self.rows.count,
                self.grid.scroll,
            );
            layout.reveal(row);
            if self.grid.scroll != layout.offset() {
                self.grid.valid = false;
                self.grid.scroll = layout.offset();
            }
        }
    }

    fn grid_area(&self) -> Rect {
        self.pane_rect((self.status.w, self.status.bottom()))
    }

    fn grid_ready(&self, pane: &RealPaneListing) -> bool {
        self.grid.enabled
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
        let layout = Layout::new(rect, self.grid.size, pane.row_count(), self.grid.scroll);
        let hover = layout.hit(self.pointer.0, self.pointer.1);
        layout.draw(
            p,
            &Style {
                skin: &self.skin,
                pal,
                selected: self.selection(),
                hover,
            },
            |i| pane.row(i),
            &mut Icons,
        );
        if full {
            self.grid.valid = true;
            self.grid.scroll = layout.offset();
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
            let enabled = match k.name {
                Some(KeyName::F(n @ (1 | 2))) if k.mods.none() => Some(n == 2),
                // The host supplies logical characters, including shifted
                // punctuation on US, UK and Turkish layouts.
                Some(KeyName::Char(c @ ('1' | '2' | '!' | '@' | '"' | '\'')))
                    if k.mods.ctrl && k.mods.shift && !k.mods.alt && !k.mods.control =>
                {
                    Some(!matches!(c, '1' | '!'))
                }
                _ => None,
            };
            if let Some(on) = enabled {
                self.set_view(if on { View::Grid } else { View::Details });
                return true;
            }
        }
        if self.grid_transition(pane) {
            self.first = None;
            return matches!(
                event,
                Event::Press { .. }
                    | Event::Release { .. }
                    | Event::Wheel { .. }
                    | Event::Key(_)
                    | Event::Text(_)
            );
        }
        let area = self.grid_area();
        let cursor = self.selection().cursor();
        let Some(layout) = self.grid.shown.as_mut() else {
            return false;
        };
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
                if area.contains(self.pointer.0, self.pointer.1) {
                    if mods.ctrl && dy != 0. {
                        self.grid.size = self.grid.size.step(dy > 0.);
                        layout.resize(area, self.grid.size);
                    } else {
                        layout.scroll_to(layout.offset() - f64::from(dy));
                    }
                    self.grid.scroll = layout.offset();
                    self.grid.valid = false;
                }
                self.first = None;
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
                } else {
                    self.selected.edit().clear();
                }
                self.input_revision = self.input_revision.wrapping_add(1);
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
                    self.grid.scroll = layout.offset();
                    self.grid.valid = false;
                    self.input_revision = self.input_revision.wrapping_add(1);
                }
            }
            Event::Text(_) => self.first = None,
            _ => return false,
        }
        true
    }
}
