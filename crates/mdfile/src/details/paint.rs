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
use std::{cell::RefCell, path::Path};

thread_local! {
    #[allow(dead_code)] // Used by the headless Tree slice until live Tree wiring lands.
    static ITALIC: RefCell<RichLayouts> = RefCell::default();
}

#[allow(dead_code)]
fn italic_key(text: &str) -> u64 {
    text.as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

#[allow(dead_code)]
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
struct TreeLead {
    depth: usize,
    expanded: bool,
}

#[allow(dead_code)] // Headless Tree slice geometry shared with the Tree render fixture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TreeRowGeometry {
    pub chevron: Rect,
    pub icon: Rect,
    pub name_x: f32,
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

    #[allow(dead_code)]
    pub(crate) fn tree_row_geometry(&self, row: Rect, depth: usize) -> TreeRowGeometry {
        let s = self.skin;
        let chevron_x = row.x + s.name_pad + depth as f32 * s.tree_indent;
        let chevron = Rect::new(
            chevron_x,
            row.cy() - s.tree_chevron / 2.,
            s.tree_chevron,
            s.tree_chevron,
        );
        let icon = Rect::new(
            chevron.right() + s.tree_chevron_gap,
            row.cy() - s.icon_size / 2.,
            s.icon_size,
            s.icon_size,
        );
        TreeRowGeometry {
            chevron,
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
        tree: Option<TreeLead>,
    ) {
        let s = self.skin;
        let row = self.rows.rect(self.body, i);
        let selected = self.selection();
        if selected.contains(i) {
            p.rbox(row, s.small_radius, pal.on);
        } else if self.hovered_row() == Some(i) {
            p.rbox(row, s.small_radius, s.row_hover[usize::from(pal.dark)]);
        }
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
        let cell0 = self.table.cell(row, 0);
        let name_clip = p.clip(Rect::new(cell0.x, row.y, cell0.w, row.h));
        let (icon, x) = match tree {
            None => {
                let icon = Rect::new(
                    row.x + s.name_pad,
                    row.cy() - s.icon_size / 2.,
                    s.icon_size,
                    s.icon_size,
                );
                (icon, icon.right() + s.name_pad)
            }
            Some(lead) => {
                let geo = self.tree_row_geometry(row, lead.depth);
                if folder && geo.chevron.x < cell0.right() {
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
                (geo.icon, geo.name_x)
            }
        };
        if icon.x < cell0.right() {
            crate::icons::icon_for(&entry).draw(p, icon, pal, &s);
        }
        // Align the UI baseline with Look A's 1.25 line-height.
        let text_y = row.cy() - 0.5 * p.px();
        let w = p.text(
            Face::Ui,
            s.font_size,
            x,
            text_y,
            &entry.name.to_string_lossy(),
            ink(pal.text),
            (cell0.right() - s.cell_pad - x).max(0.),
        );
        p.restore(name_clip);
        let clamp_x = |r: Rect| {
            let left = r.x.clamp(cell0.x, cell0.right());
            let right = r.right().clamp(left, cell0.right());
            Rect::new(left, r.y, right - left, r.h)
        };
        self.hits
            .push((i, clamp_x(icon), clamp_x(Rect::new(x, icon.y, w, icon.h))));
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

    #[allow(dead_code)]
    fn paint_status_row(
        &self,
        p: &mut Painter,
        pal: &Palette,
        i: usize,
        depth: usize,
        status: treelist::Status<'_>,
    ) {
        let s = self.skin;
        let row = self.grid(self.rows.rect(self.body, i));
        let cell0 = self.table.cell(row, 0);
        let geo = self.tree_row_geometry(row, depth);
        let text_y = row.cy() - 0.5 * p.px();
        let name_clip = p.clip(Rect::new(cell0.x, row.y, cell0.w, row.h));
        match status {
            treelist::Status::Loading => {
                let x = geo.status_x;
                let room = (cell0.right() - s.cell_pad - x).max(0.);
                draw_italic_text(p, s.font_size, (x, text_y), "Loading…", pal.faint, room);
            }
            treelist::Status::Failed(message) => {
                if geo.icon.x < cell0.right() {
                    p.icon(glyph::WARN, s.icon_size, geo.icon.cx(), row.cy(), pal.warn);
                }
                let x = geo.name_x;
                let room = (cell0.right() - s.cell_pad - x).max(0.);
                let label = if message.trim().is_empty() {
                    "Could not read folder"
                } else {
                    message
                };
                p.text(Face::Ui, s.font_size, x, text_y, label, pal.warn, room);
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
        if let Some(pane) = pane {
            for i in self.rows.visible() {
                if let Some(entry) = pane.row(i) {
                    #[cfg(feature = "measure-m1")]
                    if entry.kind == Kind::File {
                        self.painted_files += 1;
                    }
                    self.paint_entry_row(p, pal, i, entry, focus, None);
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
    #[allow(dead_code)]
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
        let clip = p.clip(self.body);
        for i in self.rows.visible() {
            match projection.row(i) {
                Some(treelist::Row::Entry {
                    entry,
                    depth,
                    expanded,
                    ..
                }) => {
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
                        Some(TreeLead { depth, expanded }),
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

    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        pane: Option<&RealPaneListing>,
        focus: bool,
        notice: Option<&str>,
    ) {
        let s = self.skin;
        self.hits.clear();
        #[cfg(feature = "measure-m1")]
        {
            self.painted_files = 0;
        }
        let grid = self.paint_grid(p, pal, pane);
        if !grid {
            self.paint_table(p, pal, pane, focus);
        }
        let r = self.status;
        p.fill(r, pal.bar);
        p.fill(Rect::new(r.x, r.y, r.w, p.px()), pal.line);
        let status = notice
            .map(str::to_owned)
            .unwrap_or_else(|| self.status_text(pane));
        let status = if grid {
            format!("Grid preview   ·   F1 Details   ·   Ctrl+wheel Size     |     {status}")
        } else {
            format!("F2 Grid     |     {status}")
        };
        p.text(
            Face::Ui,
            s.secondary_size,
            s.secondary_size,
            r.cy(),
            &status,
            pal.muted,
            r.w - 2. * s.secondary_size,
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
        if let Some(e) = pane.view_error() {
            return format!("Could not update view: {e}");
        }
        let n = self.rows.count;
        let mut label = format!(
            "{} {}",
            fmt::count(n as u64),
            if n == 1 { "item" } else { "items" }
        );
        let sel = self.selection();
        if self.pending() {
            label.push_str(" · Updating selection…");
        } else if !sel.is_empty() {
            let count = self.preview_count.unwrap_or_else(|| self.selected.count());
            label.push_str(&format!(" · {} selected", fmt::count(count as u64)));
            // Never walk a large selection during paint.
            if count <= 64
                && let Some(bytes) = sel.iter().try_fold(0u64, |sum, i| {
                    let entry = pane.row(i)?;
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
