use super::*;
use mdshared_ui::gfx::mix;

impl MdfileApp {
    pub(in crate::app) fn draw_page(
        &mut self,
        p: &mut Painter,
        size: (f32, f32),
        focus: bool,
        now: Instant,
    ) -> Option<Instant> {
        let mut expires = None;
        let quiet_header = self.pages.quiet_header(self.pane.as_ref());
        let page = self.pane.as_ref().and_then(|pane| {
            let kind = kind(pane)?;
            let stamp = if kind == Kind::Lost {
                self.pages
                    .scan
                    .and_then(|(_, at)| clock(at))
                    .unwrap_or_else(|| "the last successful read".into())
            } else {
                String::new()
            };
            let mut page = Page::new(
                pane.phase(),
                kind,
                pane.row_count(),
                &stamp,
                self.enabled(Control::Back),
                pane.listing().is_some_and(|list| list.total() > 0),
            );
            if matches!(kind, Kind::Connecting | Kind::Failed)
                && pane
                    .target_location()
                    .is_some_and(|l| !pane.reachability().is_remote_location(l))
            {
                match pane.phase() {
                    PanePhase::Loading { .. } => {
                        page.message = "Still waiting for the folder.".into()
                    }
                    PanePhase::Failed(e) if e.kind == ListingErrorKind::TimedOut => {
                        page.message = e.summary.clone();
                        page.status = "Timed out".into();
                    }
                    _ => {}
                }
            }
            if page.status.is_empty() {
                page.status = self.details.status_text(Some(pane));
            }
            if self.pages.worker.is_pending() {
                page.status = "Opening…".into();
            } else if kind == Kind::Lost && pane.active_read_id().is_some() {
                page.status.push_str(" · Reconnecting…");
            } else if matches!(kind, Kind::Failed | Kind::Lost)
                && let Some(entry) = pane
                    .target_location()
                    .and_then(|l| pane.reachability().check_location(l, now))
            {
                page.status.push_str(" · Retry temporarily unavailable");
                expires = Some(entry.until);
            }
            Some((pane.generation(), page))
        });
        let same_page = self
            .pane
            .as_ref()
            .is_some_and(|pane| self.pages.matches(pane));
        if !same_page {
            self.pages.blur();
            if page.is_some() && !quiet_header {
                self.details.reset_page_input();
            }
        }
        // A clipped draw still computes button bounds. Publish a new or
        // invalidated page only when the damage covers the pane, banner included.
        let pane_rect = self.details.pane_rect(size);
        self.pages.barrier =
            page.is_some() && (!same_page || self.pages.barrier) && !covers_pane(p, pane_rect);
        self.pages.painted = page;
        let count = self.pane.as_ref().map_or(0, RealPaneListing::row_count);
        let status = self
            .pages
            .painted
            .as_ref()
            .and_then(|(_, page)| (!page.status.is_empty()).then_some(page.status.as_str()));
        let current = self.pages.painted.as_ref().map(|(_, p)| p.kind);
        if current != Some(Kind::Quiet) {
            self.pages.previous = None;
        }
        let lost = current == Some(Kind::Lost)
            || self
                .pages
                .previous
                .as_ref()
                .is_some_and(|p| p.kind == Kind::Lost);
        self.details
            .layout_below(size, count, if lost { self.skin.page_banner } else { 0. });
        self.details.set_cut(self.clip.clip.cut());
        self.details.draw_with(
            p,
            &self.pal,
            self.pane.as_ref(),
            focus
                && (self.pages.painted.is_none()
                    || quiet_header
                    || (current == Some(Kind::Lost) && self.pages.focused.is_none())),
            self.toast.as_deref().or(status),
            self.thumbs.controller(),
        );
        self.pages.paint(p, &self.pal, self.skin, pane_rect, focus);
        if self.pages.barrier {
            self.pages.painted = None;
        } else {
            self.pages.rows_visible = self
                .pane
                .as_ref()
                .filter(|_| count > 0)
                .map(RealPaneListing::generation);
        }
        expires
    }
}

fn covers_pane(p: &mut Painter, pane: Rect) -> bool {
    let clip = p.clip(pane);
    p.restore(clip);
    let (left, top, right, bottom) = p.dev_rect(pane);
    left < right
        && top < bottom
        && clip.0 <= left
        && clip.1 <= top
        && clip.2 >= right
        && clip.3 >= bottom
}

#[cfg(windows)]
fn clock(at: SystemTime) -> Option<String> {
    let date = mdfile_win::local_time(at)?;
    let (day, hour) = date.split_once(' ')?;
    let today = mdfile_win::local_time(SystemTime::now())?;
    Some(if today.starts_with(day) {
        hour.to_owned()
    } else {
        date
    })
}
#[cfg(not(windows))]
fn clock(at: SystemTime) -> Option<String> {
    let secs = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(format!(
        "{} UTC",
        mdshared_app::fmt::date_time(secs as i64, 0)
    ))
}

impl Pages {
    pub(super) fn paint(&mut self, p: &mut Painter, pal: &Palette, s: Skin, r: Rect, focus: bool) {
        let Some((_, page)) = &mut self.painted else {
            return;
        };
        let page = if page.kind == Kind::Quiet {
            let Some(old) = self.previous.as_mut() else {
                return;
            };
            old
        } else {
            page
        };
        let clip = p.clip(r);
        if page.kind != Kind::Lost {
            p.fill(r, pal.page);
        }
        if matches!(page.kind, Kind::Connecting | Kind::Progress) {
            let half = r.w * 0.4;
            for i in 0..(2. * half / p.px()).ceil() as usize {
                let dx = i as f32 * p.px();
                p.fill(
                    Rect::new(r.x + dx, r.y, p.px(), s.page_progress),
                    mix(pal.accent, pal.page, ((dx - half) / half).abs().min(1.)),
                );
            }
        }
        match page.kind {
            Kind::Lost => page.banner(p, pal, s, r),
            Kind::Connecting | Kind::Failed | Kind::Empty => page.center(p, pal, s, r),
            _ => {}
        }
        for &(cmd, rect) in &page.buttons {
            let primary = cmd == Retry && page.kind == Kind::Failed;
            let hot = self.hover == Some(cmd);
            let pressed = self.pressed == Some(cmd) && hot;
            if primary {
                p.rbox(
                    rect,
                    s.radius,
                    mix(
                        pal.accent,
                        pal.page,
                        if pressed {
                            0.25
                        } else if hot {
                            0.12
                        } else {
                            0.
                        },
                    ),
                );
            } else {
                p.frame(
                    rect,
                    s.radius,
                    if pressed {
                        pal.press
                    } else if hot {
                        pal.hover
                    } else {
                        pal.field
                    },
                    pal.popup_line,
                );
            }
            p.text_center(
                if primary { Face::Semibold } else { Face::Ui },
                s.font_size,
                rect,
                cmd.label(),
                if primary {
                    pal.on_accent
                } else if page.kind == Kind::Connecting || page.kind == Kind::Failed {
                    pal.muted
                } else {
                    pal.text
                },
            );
            if focus && self.focused == Some(cmd) {
                p.outline(rect.inset(-s.page_progress), s.radius, pal.accent);
            }
        }
        p.restore(clip);
    }
}

impl Page {
    fn banner(&mut self, p: &mut Painter, pal: &Palette, s: Skin, r: Rect) {
        let bar = Rect {
            h: s.page_banner,
            ..r
        };
        p.fill(bar, pal.warn_bg);
        p.fill(
            Rect::new(bar.x, bar.bottom() - p.px(), bar.w, p.px()),
            pal.line,
        );
        let y = bar.cy() - 0.5;
        let w = p.measure(Face::Ui, s.font_size, Retry.label()) + 2. * s.font_size;
        let button = Rect::new(
            bar.right() - s.page_gap - w,
            y - s.page_button / 2.,
            w,
            s.page_button,
        );
        self.buttons[0].1 = button;
        let x = bar.x + s.page_gap + s.row_inset;
        p.icon(glyph::WARN, s.icon_size, x + s.icon_size / 2., y, pal.warn);
        let x = x + s.icon_size + s.page_gap;
        let room = (button.x - x - s.page_gap).max(0.);
        let width = p.text(
            Face::Semibold,
            s.font_size,
            x,
            y,
            &self.heading,
            pal.text,
            room,
        ) + s.row_inset;
        if width < room {
            p.text(
                Face::Ui,
                s.font_size,
                x + width,
                y,
                &self.message,
                pal.text,
                room - width,
            );
        }
    }

    fn center(&mut self, p: &mut Painter, pal: &Palette, s: Skin, r: Rect) {
        let gap = s.page_gap;
        let content = r.inset(gap);
        let connecting = self.kind == Kind::Connecting;
        let mut width = 0.;
        for (cmd, rect) in &mut self.buttons {
            let font = if *cmd == Retry {
                Face::Semibold
            } else {
                Face::Ui
            };
            rect.w = p.measure(font, s.font_size, cmd.label()) + 2. * s.font_size;
            width += rect.w + s.name_pad;
        }
        width -= s.name_pad;
        let stack = width > content.w;
        let buttons_h = if self.buttons.is_empty() {
            0.
        } else if stack {
            (s.page_button + s.name_pad) * self.buttons.len() as f32 - s.name_pad
        } else {
            s.page_button
        };
        let heading = s.page_heading * 1.25;
        let message = if self.message.is_empty() {
            0.
        } else {
            s.font_size * 1.25 + gap
        };
        let system = if self.system.is_empty() {
            0.
        } else {
            s.secondary_size * 1.25 + gap
        };
        let margin = if connecting { s.radius } else { s.name_pad };
        let mut note = Vec::new();
        if self.buttons.iter().any(|b| b.0 == Explorer) {
            let mut text = String::new();
            for word in EXPLORER_LIMITS.split_whitespace() {
                let next = format!("{text} {word}");
                if !text.is_empty() && p.measure(Face::Ui, s.secondary_size, &next) > content.w {
                    note.push(text);
                    text = word.to_owned();
                } else {
                    text = next.trim_start().into();
                }
            }
            note.push(text);
        }
        let line_h = s.secondary_size * 1.25;
        let note_h = if note.is_empty() {
            0.
        } else {
            gap + note.len() as f32 * line_h
        };
        let body = heading + message + system + gap + margin + buttons_h + note_h;
        let icon = s.page_icon.min(content.h - body - gap);
        let h = body + if icon >= s.icon_size { icon + gap } else { 0. };
        let mut y = r.cy() - h / 2. + if connecting { s.page_progress / 2. } else { 0. };
        let network = connecting || self.buttons.iter().any(|b| b.0 == Settings);
        if icon >= s.icon_size {
            p.icon(
                if network { glyph::GLOBE } else { glyph::FOLDER },
                icon,
                r.cx(),
                y + icon / 2.,
                if network { pal.muted } else { pal.folder },
            );
            y += icon + gap;
        }
        let baseline = 0.5 * p.px();
        let line = |y: f32, h| Rect::new(content.x, y - baseline, content.w, h);
        p.text_center(
            Face::Semibold,
            s.page_heading,
            line(y, heading),
            &self.heading,
            pal.text,
        );
        y += heading + gap;
        if message > 0. {
            p.text_center(
                Face::Ui,
                s.font_size,
                line(y, message - gap),
                &self.message,
                pal.muted,
            );
            y += message;
        }
        if system > 0. {
            p.text_center(
                Face::Mono,
                s.secondary_size,
                line(y, system - gap),
                &self.system,
                pal.faint,
            );
            y += system;
        }
        y += margin;
        for (i, text) in note.iter().enumerate() {
            p.text_center(
                Face::Ui,
                s.secondary_size,
                line(y + buttons_h + gap + i as f32 * line_h, line_h),
                text,
                pal.muted,
            );
        }
        let mut x = r.cx() - width / 2.;
        for (_, rect) in &mut self.buttons {
            rect.w = rect.w.min(content.w.max(0.));
            rect.x = if stack { r.cx() - rect.w / 2. } else { x };
            rect.y = y;
            rect.h = s.page_button;
            if stack {
                y += s.page_button + s.name_pad;
            } else {
                x += rect.w + s.name_pad;
            }
        }
    }
}
