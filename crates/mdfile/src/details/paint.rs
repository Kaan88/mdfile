use super::*;
use mdfile_core::listing::{CompactEntry, Sort};
use mdshared_app::{dirlist::Kind, fmt};
use mdshared_ui::{
    gfx::{Face, Painter, mix},
    glyph, select,
    theme::Palette,
};
use std::path::Path;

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

    fn paint_row(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        i: usize,
        entry: CompactEntry<'_>,
        focus: bool,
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
        let icon = Rect::new(
            row.x + s.name_pad,
            row.cy() - s.icon_size / 2.,
            s.icon_size,
            s.icon_size,
        );
        crate::icons::icon_for(&entry).draw(p, icon, pal, &s);
        let folder = entry.kind == Kind::Folder;
        // Align the UI baseline with Look A's 1.25 line-height.
        let text_y = row.cy() - 0.5 * p.px();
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
        self.hits.push((i, icon, Rect::new(x, icon.y, w, icon.h)));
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
                    self.paint_row(p, pal, i, entry, focus);
                }
            }
        }
        select::draw_marquee(p, pal, &self.rows, self.band_area(), &self.marquee);
        if self.dimmed {
            p.fill_a(self.body, pal.page, 0.55);
        }
        p.restore(clip);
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
