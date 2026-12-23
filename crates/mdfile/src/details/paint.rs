use super::*;
use mdfile_core::{
    listing::{CompactEntry, Sort},
    treelist,
};
use mdshared_app::{dirlist::Kind, fmt};
use mdshared_ui::{
    gfx::{Face, Painter, Rgb, mix},
    glyph,
    richtext::block::{BlockStyle, BlockText, RichLayouts, RunStyle, Span, draw_text},
    select,
    theme::Palette,
};
#[cfg(test)]
use std::cell::Cell;
use std::{cell::RefCell, path::Path};

thread_local! {
    static ITALIC: RefCell<RichLayouts> = RefCell::default();
}

#[cfg(test)]
thread_local! {
    static TREE_NAME_SHAPES: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_tree_name_shapes() -> usize {
    TREE_NAME_SHAPES.with(|count| count.replace(0))
}

#[cfg(test)]
fn note_tree_name_shape() {
    TREE_NAME_SHAPES.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
fn note_tree_name_shape() {}

fn intersect_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn italic_key(text: &str) -> u64 {
    text.as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

fn draw_italic_text(
    p: &mut Painter,
    size: f32,
    pos: (f32, f32),
    text: &str,
    color: Rgb,
    max: f32,
) -> f32 {
    if text.is_empty() || max <= 0. {
        return 0.;
    }
    let style = BlockStyle::new(size, color, color).line_height(1.25);
    let shape = |p: &mut Painter, s: &str| {
        let spans = [Span::new(0..s.len(), RunStyle::default().italic())];
        let block = BlockText::new(s, style).spans(&spans);
        ITALIC.with_borrow_mut(|layouts| {
            layouts.layout(
                p.gfx,
                italic_key(s),
                s.len() as u64,
                f32::INFINITY,
                p.scale,
                &block,
            )
        })
    };
    let mut block = shape(p, text);
    if max.is_finite() && block.width() > max {
        let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
        let (mut lo, mut hi) = (0, ends.len().saturating_sub(1));
        let mut best = None;
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let candidate = format!("{}…", &text[..ends[mid]]);
            let measured = shape(p, &candidate);
            if measured.width() <= max {
                best = Some(measured);
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        block = best.unwrap_or_else(|| shape(p, "…"));
    }
    let (line_h, upright_baseline) = p.text_metrics(Face::Ui, size);
    let italic_baseline = block
        .lines()
        .first()
        .map_or(block.height() * 0.8, |line| line.baseline);
    let y = pos.1 - line_h / 2. + upright_baseline - italic_baseline;
    draw_text(p, &block, pos.0, y);
    block.width()
}

#[derive(Clone, Copy)]
struct Lead {
    tree: Option<TreeLead>,
    cut: bool,
}

#[derive(Clone, Copy)]
struct TreeLead {
    depth: usize,
    expanded: bool,
}

/// Shared by painting, disclosure hits and the Tree render fixture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TreeRowGeometry {
    /// Unclipped Name column cell (padding box) in horizontally scrolled grid coordinates.
    pub cell0: Rect,
    /// Visible portion of `cell0` inside `self.body` for painting, or `None`
    /// when the Name cell is completely outside the body viewport.
    pub paint_clip: Option<Rect>,
    /// Visible interactive portion of `cell0` inside `band_area()` (the body
    /// viewport excluding any overlay vertical scrollbar), or `None` when no
    /// interactive portion of the Name cell is visible.
    pub hit_clip: Option<Rect>,
    /// Unclipped disclosure chevron glyph box in scrolled grid coordinates.
    pub chevron: Rect,
    /// Disclosure hit box intersected with `hit_clip`, or `None` when clipped
    /// out horizontally, vertically, or behind the overlay vertical scrollbar.
    pub chevron_hit: Option<Rect>,
    /// Unclipped entry or warning icon box in scrolled grid coordinates.
    pub icon: Rect,
    /// Unclipped start x of entry name or failed status text.
    pub name_x: f32,
    /// Unclipped start x of inline `Loading…` status text.
    pub status_x: f32,
}

fn kb(bytes: u64) -> String {
    format!("{} KB", fmt::count(bytes.div_ceil(1024)))
}

fn kind(entry: &CompactEntry<'_>) -> String {
    match entry.kind {
        Kind::Folder => "File folder".into(),
        Kind::Other => "Other".into(),
        Kind::File => match Path::new(entry.name)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "" if entry.name == ".gitignore" => "Git Ignore Source File".into(),
            "" => "File".into(),
            "md" => "Markdown Source File".into(),
            "rs" => "Rust Source File".into(),
            "toml" => "Toml Source File".into(),
            "ico" => "Icon".into(),
            "lnk" => "Shortcut".into(),
            "zip" => "Compressed (zipped) Folder".into(),
            "csv" => "Microsoft Excel Comma Separated Values File".into(),
            "exe" => "Application".into(),
            ext => format!("{} File", ext.to_ascii_uppercase()),
        },
    }
}

#[cfg(not(windows))]
fn local_time(time: std::time::SystemTime) -> Option<String> {
    let seconds = time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{} UTC", fmt::date_time(seconds as i64, 0)))
}
#[cfg(windows)]
use mdfile_win::local_time;

impl Details {
    fn paint_header(&self, p: &mut Painter, pal: &Palette, sort: Option<Sort>, focus: bool) {
        let s = self.skin;
        let h = self.header;
        let px = p.px();
        let hot = self.hit();
        p.fill(
            Rect::new(
                h.x - s.row_inset,
                h.bottom() - px,
                h.w + 2. * s.row_inset,
                px,
            ),
            pal.line,
        );
        let clip = p.clip(h);
        let h = self.grid(h);
        for (k, c) in self.table.columns().iter().enumerate() {
            let cell = self.table.cell(h, k);
            if c.sortable && hot == Some(HeaderHit::Title(k)) {
                p.fill(
                    Rect {
                        h: cell.h - px,
                        ..cell
                    },
                    pal.hover,
                );
            }
            if k > 0 {
                p.fill(
                    Rect::new(cell.x, h.y + s.name_pad, px, h.h - 2. * s.name_pad - px),
                    pal.line,
                );
            }
            let mark = sort.filter(|v| c.sortable && v.column == SORT[k]);
            let reserve = if mark.is_some() {
                s.sort_size + s.row_inset
            } else {
                0.
            };
            let room = (cell.w - 2. * s.cell_pad - reserve).max(0.);
            let x = if k == 3 {
                cell.right()
                    - s.cell_pad
                    - reserve
                    - p.measure(Face::Ui, s.secondary_size, &c.title).min(room)
            } else {
                cell.x + s.cell_pad
            };
            let w = p.text(
                Face::Ui,
                s.secondary_size,
                x,
                h.cy() - px,
                &c.title,
                if c.sortable { pal.muted } else { pal.faint },
                room,
            );
            if let Some(mark) = mark {
                p.icon(
                    if mark.descending {
                        glyph::DOWN
                    } else {
                        glyph::UP
                    },
                    s.sort_size,
                    x + w + s.row_inset + s.sort_size / 2.,
                    h.cy(),
                    pal.muted,
                );
            }
            if focus && self.keyboard && self.header_focus == Some(k) {
                p.outline(cell, s.small_radius, pal.accent);
            }
        }
        if let Some(HeaderHit::Edge(k)) = hot {
            p.fill(
                Rect::new(self.table.cell(h, k).right() - px, h.y, 2. * px, h.h),
                pal.accent,
            );
        }
        p.restore(clip);
    }

    fn tree_hit_area(&self) -> Rect {
        let area = self.band_area();
        Rect::new(area.x, area.y, area.w.max(0.), area.h.max(0.))
    }

    /// Compute Tree Name-column geometry for row index `i` at `depth`.
    ///
    /// Takes the row index directly and derives the scrolled grid rectangle
    /// from the unscrolled `self.rows.rect(self.body, i)` once so callers
    /// cannot double-apply or omit horizontal scroll. Both `paint_clip` and
    /// `hit_clip` use the Name cell's padding box (`cell0.x..cell0.right()`),
    /// matching CSS `overflow: hidden` with `padding: 0 10px` on `.row>div`,
    /// while text elision subtracts `s.cell_pad` for the inner content box.
    pub(crate) fn tree_row_geometry(&self, i: usize, depth: usize) -> TreeRowGeometry {
        let s = self.skin;
        let row = self.rows.rect(self.body, i);
        let grid_row = self.grid(row);
        let cell0 = self.table.cell(grid_row, 0);
        let chevron_x = grid_row.x + s.name_pad + depth as f32 * s.tree_indent;
        let chevron = Rect::new(
            chevron_x,
            grid_row.cy() - s.tree_chevron / 2.,
            s.tree_chevron,
            s.tree_chevron,
        );
        let icon = Rect::new(
            chevron.right() + s.tree_chevron_gap,
            grid_row.cy() - s.icon_size / 2.,
            s.icon_size,
            s.icon_size,
        );
        let paint_clip = intersect_rect(cell0, self.body);
        let hit_clip = intersect_rect(cell0, self.tree_hit_area());
        let chevron_hit = hit_clip.and_then(|clip| intersect_rect(chevron, clip));
        TreeRowGeometry {
            cell0,
            paint_clip,
            hit_clip,
            chevron,
            chevron_hit,
            icon,
            name_x: icon.right() + s.name_pad,
            status_x: chevron_x + s.tree_status_offset,
        }
    }

    fn paint_entry_row(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        i: usize,
        entry: CompactEntry<'_>,
        focus: bool,
        Lead { tree, cut }: Lead,
    ) {
        let s = self.skin;
        let row = self.rows.rect(self.body, i);
        let selected = self.selection();
        let mut fill = pal.page;
        if selected.contains(i) {
            fill = pal.on;
        } else if self.hovered_row() == Some(i) {
            fill = s.row_hover[usize::from(pal.dark)];
        }
        if fill != pal.page {
            p.rbox(row, s.small_radius, fill);
        }
        // Mockup 08 draws a cut icon and name at half strength. Laying half of the row's own
        // colour over them is the same, and leaves the focus outline alone.
        let fade = |p: &mut Painter, x: f32, right: f32| {
            if cut && right > x {
                let edge = 2. * p.px();
                p.fill_a(
                    Rect::new(x, row.y + edge, right - x, row.h - 2. * edge),
                    fill,
                    0.5,
                );
            }
        };
        if focus && self.keyboard && self.header_focus.is_none() && selected.cursor() == Some(i) {
            p.outline(row, s.small_radius, pal.accent);
        }
        let row = self.grid(row);
        let ink = |color| {
            if entry.attributes.hidden {
                mix(color, pal.page, 0.55)
            } else {
                color
            }
        };
        let folder = entry.kind == Kind::Folder;
        // Align the UI baseline with Look A's 1.25 line-height.
        let text_y = row.cy() - 0.5 * p.px();
        match tree {
            None => {
                // Preserve exact Details Name-column painting and hit boxes.
                let icon = Rect::new(
                    row.x + s.name_pad,
                    row.cy() - s.icon_size / 2.,
                    s.icon_size,
                    s.icon_size,
                );
                crate::icons::icon_for(&entry).draw(p, icon, pal, &s);
                let x = icon.right() + s.name_pad;
                let w = p.text(
                    Face::Ui,
                    s.font_size,
                    x,
                    text_y,
                    &entry.name.to_string_lossy(),
                    ink(pal.text),
                    self.table.cell(row, 0).right() - s.cell_pad - x,
                );
                fade(p, icon.x, x + w);
                self.hits.push((i, icon, Rect::new(x, icon.y, w, icon.h)));
            }
            Some(lead) => {
                let geo = self.tree_row_geometry(i, lead.depth);
                if let Some(paint_clip) = geo.paint_clip {
                    // Clip to the Name cell's visible padding box (matching CSS
                    // overflow: hidden with padding: 0 10px on .row>div), while
                    // eliding text against the inner content box.
                    let name_clip = p.clip(paint_clip);
                    if super::tree::expandable(&entry)
                        && intersect_rect(geo.chevron, paint_clip).is_some()
                    {
                        p.icon(
                            if lead.expanded {
                                glyph::DOWN
                            } else {
                                glyph::RIGHT
                            },
                            s.tree_chevron,
                            geo.chevron.cx(),
                            row.cy(),
                            ink(pal.faint),
                        );
                    }
                    if intersect_rect(geo.icon, paint_clip).is_some() {
                        crate::icons::icon_for(&entry).draw(p, geo.icon, pal, &s);
                    }
                    let room = (geo.cell0.right() - s.cell_pad - geo.name_x).max(0.);
                    let w = if room > 0.
                        && geo.name_x < paint_clip.right()
                        && geo.name_x + room > paint_clip.x
                    {
                        note_tree_name_shape();
                        p.text(
                            Face::Ui,
                            s.font_size,
                            geo.name_x,
                            text_y,
                            &entry.name.to_string_lossy(),
                            ink(pal.text),
                            room,
                        )
                    } else {
                        0.
                    };
                    fade(p, geo.icon.x, geo.name_x + w);
                    p.restore(name_clip);
                    if let Some(hit_clip) = geo.hit_clip {
                        let icon_hit = intersect_rect(geo.icon, hit_clip);
                        let label_hit = (w > 0.)
                            .then(|| {
                                intersect_rect(
                                    Rect::new(geo.name_x, geo.icon.y, w, geo.icon.h),
                                    hit_clip,
                                )
                            })
                            .flatten();
                        if icon_hit.is_some() || label_hit.is_some() {
                            let empty = Rect::new(hit_clip.x, hit_clip.y, 0., 0.);
                            self.hits.push((
                                i,
                                icon_hit.unwrap_or(empty),
                                label_hit.unwrap_or(empty),
                            ));
                        }
                    }
                }
            }
        }
        let cells = [
            entry.modified.and_then(local_time).unwrap_or_default(),
            kind(&entry),
            if folder {
                String::new()
            } else {
                kb(entry.size)
            },
        ];
        for (k, text) in (1..).zip(cells) {
            let cell = self.table.cell(row, k);
            let room = (cell.w - 2. * s.cell_pad).max(0.);
            let x = if k == 3 {
                cell.right() - s.cell_pad - p.measure(Face::Ui, s.font_size, &text).min(room)
            } else {
                cell.x + s.cell_pad
            };
            p.text(
                Face::Ui,
                s.font_size,
                x,
                text_y,
                &text,
                ink(pal.muted),
                room,
            );
        }
    }

    fn paint_status_row(
        &self,
        p: &mut Painter,
        pal: &Palette,
        i: usize,
        depth: usize,
        status: treelist::Status<'_>,
    ) {
        let s = self.skin;
        let geo = self.tree_row_geometry(i, depth);
        let Some(paint_clip) = geo.paint_clip else {
            return;
        };
        let row_cy = geo.cell0.cy();
        let text_y = row_cy - 0.5 * p.px();
        // Clip to the Name cell's visible padding box (matching CSS
        // overflow: hidden with padding: 0 10px on .row>div), while eliding
        // status text against the inner content box.
        let name_clip = p.clip(paint_clip);
        match status {
            treelist::Status::Loading => {
                let x = geo.status_x;
                let room = (geo.cell0.right() - s.cell_pad - x).max(0.);
                if room > 0. && x < paint_clip.right() && x + room > paint_clip.x {
                    note_tree_name_shape();
                    draw_italic_text(p, s.font_size, (x, text_y), "Loading…", pal.faint, room);
                }
            }
            treelist::Status::Failed(message) => {
                if intersect_rect(geo.icon, paint_clip).is_some() {
                    p.icon(glyph::WARN, s.icon_size, geo.icon.cx(), row_cy, pal.warn);
                }
                let x = geo.name_x;
                let room = (geo.cell0.right() - s.cell_pad - x).max(0.);
                if room > 0. && x < paint_clip.right() && x + room > paint_clip.x {
                    let label = if message.trim().is_empty() {
                        "Could not read folder"
                    } else {
                        message
                    };
                    note_tree_name_shape();
                    p.text(Face::Ui, s.font_size, x, text_y, label, pal.warn, room);
                }
            }
        }
        p.restore(name_clip);
    }

    fn paint_scrollbars(&self, p: &mut Painter, pal: &Palette) {
        if let Some((track, thumb)) = self.track() {
            scroll::draw_scrollbar(
                p,
                pal,
                track,
                thumb,
                self.thumb.is_some() || track.contains(self.pointer.0, self.pointer.1),
            );
        }
        if let Some((track, thumb)) = self.horizontal() {
            scroll::draw_hscrollbar(
                p,
                pal,
                track,
                thumb,
                self.hthumb.is_some() || track.contains(self.pointer.0, self.pointer.1),
            );
        }
    }

    pub fn record_body_paint(&mut self, p: &mut Painter) -> bool {
        let body = self.body;
        if body.w <= 0. || body.h < self.rows.row_h {
            return false;
        }
        let clip = p.clip(body);
        p.restore(clip);
        let (x0, y0, x1, y1) = p.dev_rect(body);
        let covered = clip.0 <= x0 && clip.1 <= y0 && clip.2 >= x1 && clip.3 >= y1;
        if covered && self.provisional {
            self.painted_stream = Some(self.rows);
        }
        self.tree.painted |= covered;
        covered
    }

    fn paint_table(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        pane: Option<&RealPaneListing>,
        focus: bool,
    ) {
        let sort = pane.and_then(|p| p.displayed_view()).map(|v| v.sort);
        self.paint_header(p, pal, sort, focus);
        // Refresh a stationary band before painting selected backgrounds,
        // including the last autoscroll frame when no further tick is due.
        if self.provisional && self.marquee.preview().is_some() && self.record_body_paint(p) {
            self.preview_band();
        }
        let clip = p.clip(self.body);
        // Rows still arriving in Tree view already sit where they will stay.
        let tree = self.tree_view().then_some(TreeLead {
            depth: 0,
            expanded: false,
        });
        if let Some(pane) = pane {
            let marks = self.cut.clone();
            let cut = marks.as_deref().and_then(|marks| cut_here(marks, pane));
            for i in self.rows.visible() {
                if let Some(entry) = pane.row(i) {
                    #[cfg(feature = "measure-m1")]
                    if entry.kind == Kind::File {
                        self.painted_files += 1;
                    }
                    let cut = cut.is_some_and(|names| names.contains(entry.name));
                    self.paint_entry_row(p, pal, i, entry, focus, Lead { tree, cut });
                }
            }
        }
        select::draw_marquee(p, pal, &self.rows, self.band_area(), &self.marquee);
        if self.dimmed {
            p.fill_a(self.body, pal.page, 0.55);
        }
        p.restore(clip);
        self.paint_scrollbars(p, pal);
    }

    /// Paint a projected Tree view using Details' header, column layout, row
    /// fills, icons and scrollbars. Status rows stay unselectable and inert.
    pub(crate) fn paint_tree(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        projection: &treelist::Projection<'_>,
        sort: Option<Sort>,
        focus: bool,
    ) {
        self.hits.clear();
        #[cfg(feature = "measure-m1")]
        {
            self.painted_files = 0;
        }
        self.paint_header(p, pal, sort, focus);
        let marks = self.cut.clone();
        let clip = p.clip(self.body);
        for i in self.rows.visible() {
            match projection.row(i) {
                Some(treelist::Row::Entry {
                    entry,
                    depth,
                    expanded,
                    directory,
                    ..
                }) => {
                    let cut = marks
                        .as_deref()
                        .is_some_and(|marks| marks.contains(directory, entry.name));
                    #[cfg(feature = "measure-m1")]
                    if entry.kind == Kind::File {
                        self.painted_files += 1;
                    }
                    self.paint_entry_row(
                        p,
                        pal,
                        i,
                        entry,
                        focus,
                        Lead {
                            tree: Some(TreeLead { depth, expanded }),
                            cut,
                        },
                    );
                }
                Some(treelist::Row::Status { depth, status, .. }) => {
                    self.paint_status_row(p, pal, i, depth, status);
                }
                None => {}
            }
        }
        select::draw_marquee(p, pal, &self.rows, self.band_area(), &self.marquee);
        if self.dimmed {
            p.fill_a(self.body, pal.page, 0.55);
        }
        p.restore(clip);
        self.paint_scrollbars(p, pal);
    }

    #[cfg(test)]
    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        pane: Option<&RealPaneListing>,
        focus: bool,
        notice: Option<&str>,
    ) {
        self.draw_with(p, pal, pane, focus, notice, None);
    }

    /// Without a controller, the Grid draws type icons only.
    pub fn draw_with(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        pane: Option<&RealPaneListing>,
        focus: bool,
        notice: Option<&str>,
        thumbs: Option<&mut crate::gridview::thumbnail::Controller>,
    ) {
        let s = self.skin;
        self.hits.clear();
        #[cfg(feature = "measure-m1")]
        {
            self.painted_files = 0;
        }
        let grid = self.paint_grid(p, pal, pane, thumbs);
        if let Some(frame) = self.tree.frame.clone().filter(|_| !grid) {
            let sort = pane.and_then(|p| p.displayed_view()).map(|v| v.sort);
            self.paint_tree(p, pal, &frame.projection(), sort, focus);
        } else if !grid {
            self.paint_table(p, pal, pane, focus);
        }
        if self.quiet {
            return;
        }
        let r = self.status;
        p.fill(r, pal.bar);
        p.fill(Rect::new(r.x, r.y, r.w, p.px()), pal.line);
        let status = notice
            .map(str::to_owned)
            .unwrap_or_else(|| self.status_text(pane));
        let right = s.status_views((r.w, r.bottom())).x - s.status_view_gap;
        p.text(
            Face::Ui,
            s.secondary_size,
            s.secondary_size,
            r.cy(),
            &status,
            pal.muted,
            (right - s.secondary_size).max(0.),
        );
    }

    pub(crate) fn status_text(&self, pane: Option<&RealPaneListing>) -> String {
        if let Some(error) = self.selected.error {
            return error.into();
        }
        let Some(pane) = pane else {
            return String::new();
        };
        match pane.phase() {
            PanePhase::Failed(e) => return e.summary.clone(),
            PanePhase::Disconnected { .. } => return "Connection lost · F5 to retry".into(),
            PanePhase::Loading { .. } if !pane.is_showing_previous() => {
                return pane
                    .phase()
                    .connecting_label()
                    .unwrap_or_else(|| "Loading…".into());
            }
            PanePhase::Idle => return String::new(),
            _ => {}
        }
        if let Some(e) = pane.refresh_error() {
            return format!("{} · Showing previous items · F5 to retry", e.summary);
        }
        if let Some(error) = self.tree_error() {
            return error;
        }
        if let Some(e) = pane.view_error() {
            return format!("Could not update view: {e}");
        }
        let n = self.rows.count;
        let mut label = self.tree_status().unwrap_or_else(|| {
            format!(
                "{} {}",
                fmt::count(n as u64),
                if n == 1 { "item" } else { "items" }
            )
        });
        let sel = self.selection();
        if self.pending() {
            label.push_str(" · Updating selection…");
        } else if !sel.is_empty() {
            let count = self
                .preview_count
                .unwrap_or_else(|| self.selected.count())
                .saturating_sub(self.selected_status_rows());
            label.push_str(&format!(" · {} selected", fmt::count(count as u64)));
            // Never walk a large selection during paint.
            let frame = self.tree.frame.as_ref();
            let projection = frame.map(|frame| frame.projection());
            let entry = |i| match &projection {
                Some(projection) => match projection.row(i)? {
                    treelist::Row::Entry { entry, .. } => Some(entry),
                    treelist::Row::Status { .. } => None,
                },
                None => pane.row(i),
            };
            if count <= 64
                && let Some(bytes) = sel.iter().try_fold(0u64, |sum, i| {
                    let entry = entry(i)?;
                    (entry.kind == Kind::File).then(|| sum.saturating_add(entry.size))
                })
            {
                label.push_str(&format!(" · {}", kb(bytes)));
            }
        }
        if pane.view_pending() {
            label.push_str(" · Updating view…");
        }
        if pane.is_provisional() {
            label.push_str(" · Loading…");
        }
        label
    }
}
