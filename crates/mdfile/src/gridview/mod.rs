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

#[cfg(test)]
mod tests;

const GAP: f32 = 8.;
const FONT: f32 = 12.5;
const LINE: f32 = FONT * 1.25;

#[derive(Clone, Copy)]
pub enum Size {
    Small,
    Medium,
    Large,
    Huge,
}

impl Size {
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

pub struct Layout {
    pane: Rect,
    area: Rect,
    grid: Grid,
    size: Size,
}

impl Layout {
    pub fn new(pane: Rect, size: Size, count: usize, scroll: f32) -> Self {
        let area = Rect::new(
            pane.x + 14.,
            pane.y + 12.,
            (pane.w - 28.).max(0.),
            (pane.h - 24.).max(0.),
        );
        // CSS flex gap exists only *between* cells. Give the final virtual
        // pitch its extra gap for column fit, paging and bottom reveal.
        let edge = size.edge();
        let mut grid = Grid::new(
            edge + 16. + GAP,
            size.height() + GAP,
            area.w + GAP,
            area.h + GAP,
            count,
        );
        grid.scroll = grid.clamp_scroll(scroll);
        Self {
            pane,
            area,
            grid,
            size,
        }
    }

    fn cell(&self, i: usize) -> Rect {
        let pitch = self.grid.rect(self.area, i);
        Rect::new(pitch.x, pitch.y, pitch.w - GAP, pitch.h - GAP)
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.grid
            .cell_at(self.area, x, y)
            .filter(|&i| self.cell(i).contains(x, y))
    }

    pub fn reveal(&mut self, i: usize) {
        if i < self.grid.count {
            self.grid.scroll = self.grid.reveal(i);
        }
    }

    pub fn navigate(&mut self, cursor: Option<usize>, key: Nav) -> Option<usize> {
        let next = self.grid.nav(cursor, key)?;
        self.reveal(next);
        Some(next)
    }

    /// Preserve the first visible item and its fractional row offset on reflow.
    pub fn resize(&mut self, pane: Rect, size: Size) {
        let pitch = self.grid.cell_h;
        let mut row = (self.grid.scroll / pitch).floor();
        let mut offset = self.grid.scroll - row * pitch;
        // In a gap the previous row has already disappeared. Anchor the next
        // row with a negative offset so rewrapping cannot skip it.
        if offset >= pitch - GAP {
            row += 1.;
            offset -= pitch;
        } else {
            offset *= size.height() / (pitch - GAP);
        }
        let first = row as usize * self.grid.columns();
        *self = Self::new(pane, size, self.grid.count, 0.);
        let top = self.grid.place(first).0 as f32 * self.grid.cell_h;
        self.grid.scroll = self.grid.clamp_scroll(top + offset);
    }

    pub fn draw<'a>(
        &self,
        p: &mut Painter,
        style: &Style,
        mut row: impl FnMut(usize) -> Option<CompactEntry<'a>>,
        thumbnails: &mut impl Thumbnails,
    ) {
        p.fill(self.pane, style.pal.page);
        if self.area.w == 0. || self.area.h == 0. {
            return;
        }
        let clip = p.clip(self.area);
        for i in self.grid.visible() {
            let cell = self.cell(i);
            if cell.bottom() <= self.area.y || cell.y >= self.area.bottom() {
                continue;
            }
            let Some(mut entry) = row(i) else { continue };
            let pal = style.pal;
            if style.selected.contains(i) {
                p.rbox(cell, style.skin.radius, pal.on);
            } else if style.hover == Some(i) {
                p.rbox(
                    cell,
                    style.skin.radius,
                    style.skin.row_hover[usize::from(pal.dark)],
                );
            }
            let edge = self.size.edge();
            let slot = Rect::new(cell.x + 8., cell.y + 8., edge, edge);
            let attrs = entry.attributes;
            let thumb = if entry.kind == Kind::File
                && !attrs.offline
                && !attrs.placeholder
                && attrs.reparse == ReparseKind::None
            {
                thumbnails.request(i, &entry, (edge * p.scale).ceil() as u32)
            } else {
                Thumbnail::Icon
            };
            match thumb {
                Thumbnail::Ready(pic) => {
                    let dst = fit(slot, pic.size());
                    let alpha = if attrs.hidden { 0.45 } else { 1. };
                    p.rbox_a(dst.inset(-1.), 4., [0; 3], alpha * 34. / 255.);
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
        }
        p.restore(clip);
    }
}

pub struct Style<'a> {
    pub skin: &'a Skin,
    pub pal: &'a Palette,
    pub selected: &'a Selection,
    pub hover: Option<usize>,
}

pub enum Thumbnail<'a> {
    Ready(&'a mut Picture),
    Pending,
    /// Unsupported, ineligible or failed: full-strength type icon.
    Icon,
}

pub trait Thumbnails {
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
