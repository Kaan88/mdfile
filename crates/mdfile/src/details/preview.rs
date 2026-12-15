use super::*;
use crate::gridview::{Layout, Size, Style, Thumbnail, Thumbnails};
use mdfile_core::listing::CompactEntry;
use mdshared_ui::{gfx::Painter, grid::Nav, theme::Palette};

#[derive(Default)]
pub(super) struct Preview {
    enabled: bool,
    size: usize,
    pub(super) scroll: f64,
    pub(super) valid: bool,
    shown: Option<Layout>,
    area: Option<Rect>,
}

struct Icons;
impl Thumbnails for Icons {
    fn request(&mut self, _: usize, _: &CompactEntry<'_>, _: u32) -> Thumbnail<'_> {
        Thumbnail::Icon
    }
}

impl Details {
    pub fn grid_blocks_selection(&self, pane: &RealPaneListing, event: &Event) -> bool {
        (self.grid_ready(pane) || self.grid.shown.is_some())
            && (!self.grid_ready(pane)
                || !self.grid.valid
                || self.grid.area != Some(self.grid_area())
                || self.grid.shown.is_none())
            && matches!(event, Event::Press { .. } | Event::Key(_) | Event::Text(_))
    }

    pub fn enable_preview(&mut self) {
        self.grid.enabled = true;
        self.grid.size = 1;
    }

    fn grid_area(&self) -> Rect {
        self.pane_rect((self.status.w, self.status.bottom()))
    }

    fn grid_ready(&self, pane: &RealPaneListing) -> bool {
        self.grid.enabled
            && matches!(pane.phase(), PanePhase::Ready { .. })
            && !pane.is_showing_previous()
            && !self.pending()
            && !self.dimmed
    }

    pub(super) fn paint_grid(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        pane: Option<&RealPaneListing>,
    ) -> bool {
        let Some(pane) = pane.filter(|pane| self.grid_ready(pane)) else {
            self.grid.shown = None;
            return false;
        };
        let rect = self.grid_area();
        let size = [Size::Small, Size::Medium, Size::Large, Size::Huge][self.grid.size];
        let layout = Layout::new(rect, size, pane.row_count(), self.grid.scroll);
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
        let clip = p.clip(rect);
        p.restore(clip);
        let (x, y, r, b) = p.dev_rect(rect);
        if clip.0 <= x && clip.1 <= y && clip.2 >= r && clip.3 >= b {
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
            && !self.composing
            && !k.repeat
        {
            let enabled = match k.name {
                Some(KeyName::F(n @ (1 | 2))) if k.mods.none() => Some(n == 2),
                Some(KeyName::Char(c @ ('1' | '2'))) if k.mods.ctrl && k.mods.shift => {
                    Some(c == '2')
                }
                _ => None,
            };
            if let Some(on) = enabled {
                self.blur();
                self.focus_rows();
                self.grid.enabled = on;
                self.grid.valid = false;
                if !on && let Some(i) = self.selection().cursor() {
                    self.rows.scroll = self.rows.reveal(i);
                }
                return true;
            }
        }
        let ready = self.grid_ready(pane);
        if !ready && self.grid.shown.is_none() {
            return false;
        }
        let area = self.grid_area();
        if !ready || !self.grid.valid || self.grid.area != Some(area) || self.grid.shown.is_none() {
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
        let cursor = self.selection().cursor();
        let layout = self.grid.shown.as_mut().unwrap();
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
                        self.grid.size = (self.grid.size as isize + if dy > 0. { 1 } else { -1 })
                            .clamp(0, 3) as usize;
                        layout.resize(
                            area,
                            [Size::Small, Size::Medium, Size::Large, Size::Huge][self.grid.size],
                        );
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
                    first.released = first.item.matches(pane, layout.hit(x, y));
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
