//! Look A grid. Indices belong to the pane's current listing and selection.
//! Keep only layout here; resolve entries and pictures during a visible paint.

use crate::{icons, skin::Skin};
use mdfile_core::listing::CompactEntry;
use mdshared_app::dirlist::{Kind, ReparseKind};
use mdshared_ui::{
    gfx::{Face, Painter, Rect, Rgb, Wrap, mix},
    grid::{Grid, Nav},
    picture::Picture,
    select::Selection,
    theme::Palette,
};
use std::{collections::HashSet, ffi::OsString};

#[cfg(test)]
mod tests;
pub(crate) mod thumbnail;

const GAP: f32 = 8.;
const FONT: f32 = 12.5;
const LINE: f32 = FONT * 1.25;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Size {
    Small,
    #[default]
    Medium,
    Large,
    Huge,
}

impl Size {
    pub fn step(self, larger: bool) -> Self {
        use Size::*;
        match (self, larger) {
            (Small | Medium, false) => Small,
            (Small, true) | (Large, false) => Medium,
            (Medium, true) | (Huge, false) => Large,
            (Large | Huge, true) => Huge,
        }
    }

    fn height(self) -> f32 {
        self.edge() + 54.
    }

    fn edge(self) -> f32 {
        match self {
            Self::Small => 64.,
            Self::Medium => 96.,
            Self::Large => 144.,
            Self::Huge => 192.,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Layout {
    pane: Rect,
    area: Rect,
    grid: Grid,
    size: Size,
    scroll: f64,
    anchor: Option<Anchor>,
}

#[derive(Clone, Copy)]
pub struct Anchor {
    pub index: usize,
    // Fraction of the cell above the viewport, or negative pixels in a gap.
    pub offset: f64,
}

impl Layout {
    pub fn visible_item(&self, i: usize) -> bool {
        i < self.grid.count
            && self.cell(i).y < self.area.bottom()
            && self.cell(i).bottom() > self.area.y
    }

    pub fn offset(&self) -> f64 {
        self.scroll
    }

    pub fn new(pane: Rect, size: Size, count: usize, scroll: f64) -> Self {
        let area = Rect::new(
            pane.x + 14.,
            pane.y + 12.,
            (pane.w - 28.).max(0.),
            (pane.h - 24.).max(0.),
        );
        // CSS flex gap exists only *between* cells. Give the final virtual
        // pitch its extra gap for column fit, paging and bottom reveal.
        let edge = size.edge();
        let grid = Grid::new(
            edge + 16. + GAP,
            size.height() + GAP,
            area.w + GAP,
            area.h + GAP,
            count,
        );
        let mut layout = Self {
            pane,
            area,
            grid,
            size,
            scroll: 0.,
            anchor: None,
        };
        layout.scroll_to(scroll);
        layout
    }

    pub fn scroll_to(&mut self, scroll: f64) {
        let content = self.grid.row_count() as f64 * f64::from(self.grid.cell_h);
        self.scroll = scroll.clamp(0., (content - f64::from(self.grid.view_h)).max(0.));
        self.anchor = None;
    }

    fn row_top(&self, i: usize) -> f64 {
        self.grid.place(i).0 as f64 * f64::from(self.grid.cell_h)
    }

    // Beyond 2^24 px, f32 cannot distinguish adjacent pixels. Let the
    // toolkit see a grid starting at the first intersected pitch instead.
    fn viewport(&self) -> (usize, Grid) {
        let pitch = f64::from(self.grid.cell_h);
        let row = (self.scroll / pitch).floor();
        let first = row as usize * self.grid.columns();
        let mut local = self.grid;
        local.count -= first;
        local.scroll = (self.scroll - row * pitch) as f32;
        (first, local)
    }

    #[cfg(feature = "a11y")]
    pub fn visible_range(&self) -> std::ops::Range<usize> {
        let (first, local) = self.viewport();
        let range = local.visible();
        first + range.start..first + range.end
    }

    #[cfg(feature = "a11y")]
    pub fn area(&self) -> Rect {
        self.area
    }

    pub fn cell(&self, i: usize) -> Rect {
        let mut pitch = self.grid.rect(self.area, self.grid.place(i).1);
        pitch.y += (self.row_top(i) - self.scroll) as f32;
        Rect::new(pitch.x, pitch.y, pitch.w - GAP, pitch.h - GAP)
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let (first, local) = self.viewport();
        local
            .cell_at(self.area, x, y)
            .map(|i| first + i)
            .filter(|&i| self.cell(i).contains(x, y))
    }

    pub fn reveal(&mut self, i: usize) {
        if i < self.grid.count {
            let top = self.row_top(i);
            // When a cell cannot fit, always show its top, even on repeat.
            let travel = f64::from((self.area.h - self.size.height()).max(0.));
            self.scroll_to(self.scroll.clamp(top - travel, top));
        }
    }

    pub fn navigate(&mut self, cursor: Option<usize>, key: Nav) -> Option<usize> {
        let next = self.grid.nav(cursor, key)?;
        self.reveal(next);
        Some(next)
    }

    fn first_visible(&self) -> Anchor {
        let (index, local) = self.viewport();
        if local.scroll >= self.size.height() {
            Anchor {
                index: index + local.columns(),
                offset: f64::from(local.scroll - local.cell_h),
            }
        } else {
            Anchor {
                index,
                offset: f64::from(local.scroll) / f64::from(self.size.height()),
            }
        }
    }

    pub fn anchor(&self) -> Anchor {
        self.anchor.unwrap_or_else(|| self.first_visible())
    }

    pub fn restore_anchor(&mut self, anchor: Anchor) {
        if anchor.index >= self.grid.count {
            return;
        }
        let offset = if anchor.offset < 0. {
            anchor.offset
        } else {
            anchor.offset * f64::from(self.size.height())
        };
        self.scroll_to(self.row_top(anchor.index) + offset);
        self.anchor = Some(anchor);
    }

    /// Keep the original item through successive reflows, even if a wider
    /// row puts other items before it or the new viewport clamps to the end.
    pub fn resize(&mut self, pane: Rect, size: Size) {
        if pane != self.pane || size != self.size {
            let anchor = self.anchor();
            *self = Self::new(pane, size, self.grid.count, 0.);
            self.restore_anchor(anchor);
        }
    }

    pub fn set_count(&mut self, count: usize) {
        if self.grid.count != count {
            self.grid.count = count;
            self.scroll_to(self.scroll);
        }
    }

    pub fn draw<'a>(
        &self,
        p: &mut Painter,
        style: &Style,
        mut row: impl FnMut(usize) -> Option<CompactEntry<'a>>,
        thumbnails: &mut dyn Thumbnails,
    ) {
        p.fill(self.pane, style.pal.page);
        if self.area.w == 0. || self.area.h == 0. {
            thumbnails.finish_visibility();
            return;
        }
        let clip = p.clip(self.area);
        let (first, local) = self.viewport();
        let edge = self.size.edge();
        let pixels = (edge * p.scale).ceil() as u32;
        // Protect the entire viewport before a leading miss can evict a later
        // hit. Keep just the borrowed visible rows, reading each exactly once.
        let mut visible = Vec::new();
        for i in local.visible().map(|i| first + i) {
            let cell = self.cell(i);
            if cell.bottom() <= self.area.y || cell.y >= self.area.bottom() {
                continue;
            }
            let Some(entry) = row(i) else { continue };
            let attrs = entry.attributes;
            let eligible = entry.kind == Kind::File
                && !attrs.offline
                && !attrs.placeholder
                && attrs.reparse == ReparseKind::None;
            if eligible {
                thumbnails.mark_visible(&entry, pixels);
            }
            visible.push((i, cell, entry, eligible));
        }
        thumbnails.finish_visibility();
        for (i, cell, mut entry, eligible) in visible {
            let pal = style.pal;
            let fill = if style.hover == Some(i) {
                style.skin.row_hover[usize::from(pal.dark)]
            } else if style.selected.contains(i) {
                pal.on
            } else {
                pal.page
            };
            if fill != pal.page {
                p.rbox(cell, style.skin.radius, fill);
            }
            let slot = Rect::new(cell.x + 8., cell.y + 8., edge, edge);
            let attrs = entry.attributes;
            let thumb = if eligible {
                thumbnails.request(i, &entry, pixels)
            } else {
                Thumbnail::Icon
            };
            match thumb {
                Thumbnail::Ready(pic) => {
                    let dst = fit(slot, pic.size());
                    let alpha = if attrs.hidden { 0.45 } else { 1. };
                    // CSS #00000022 over the current cell, truncating channels
                    // like Chrome. The outline leaves transparent pixels clear.
                    let border = fill.map(|c| (f32::from(c) * (1. - alpha * 34. / 255.)) as u8);
                    p.outline(dst.inset(-p.px()), 3. + p.px(), border);
                    pic.draw(p, dst, 3., alpha);
                }
                Thumbnail::Pending | Thumbnail::Icon => {
                    // Reuse the drawn icon's 45% opacity on this local copy only.
                    let mut icon = slot.inset(edge / 6.);
                    if matches!(thumb, Thumbnail::Pending) {
                        entry.attributes.hidden = true;
                        // Mockup 04's inline opacity wrapper adds baseline space.
                        icon.y -= 2. * p.px();
                    }
                    icons::icon_for(&entry).draw(p, icon, pal, style.skin);
                }
            }
            let ink = if attrs.hidden {
                mix(pal.text, pal.page, 0.55)
            } else {
                pal.text
            };
            let label = Rect::new(cell.x + 6., slot.bottom() + 6., cell.w - 12., LINE);
            draw_label(p, label, &entry.name.to_string_lossy(), ink);
            if style.cut.is_some_and(|names| names.contains(entry.name)) {
                // Half of what is under it shows: opacity 0.5 without a second layer.
                p.fill_a(cell.inset(4.), fill, 0.5);
            }
        }
        p.restore(clip);
    }
}

pub struct Style<'a> {
    pub skin: &'a Skin,
    pub pal: &'a Palette,
    pub selected: &'a Selection,
    pub hover: Option<usize>,
    /// Names in this folder that are cut to the clipboard.
    pub cut: Option<&'a HashSet<OsString>>,
}

pub enum Thumbnail<'a> {
    Ready(&'a mut Picture),
    Pending,
    /// Unsupported, ineligible or failed: full-strength type icon.
    Icon,
}

pub trait Thumbnails {
    fn mark_visible(&mut self, _entry: &CompactEntry<'_>, _pixels: u32) {}

    /// Once per draw, even for an empty viewport, before the first request.
    fn finish_visibility(&mut self) {}

    fn request(&mut self, index: usize, entry: &CompactEntry<'_>, pixels: u32) -> Thumbnail<'_>;
}

fn fit(slot: Rect, (w, h): (u32, u32)) -> Rect {
    let scale = (slot.w / w as f32).min(slot.h / h as f32);
    let (w, h) = (w as f32 * scale, h as f32 * scale);
    Rect::new(slot.cx() - w / 2., slot.cy() - h / 2., w, h)
}

fn draw_label(p: &mut Painter, mut line: Rect, name: &str, ink: Rgb) {
    line.y -= 0.5 * p.px();
    let lines = p.paragraph_lines_wrapped(Face::Ui, FONT, line.w, name, ink, Wrap::Anywhere);
    for (n, part) in lines.iter().take(2).enumerate() {
        let text = if n == 1 && lines.len() > 2 {
            &p.elide(Face::Ui, FONT, &name[part.range.start..], line.w)
        } else {
            name[part.range.clone()].trim_end()
        };
        p.text_center(Face::Ui, FONT, line, text, ink);
        line.y += LINE;
    }
}
