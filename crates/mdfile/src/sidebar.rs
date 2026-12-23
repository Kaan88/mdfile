//! Window-local sidebar. The host supplies the process's drive snapshot and the current
//! destination. Pin paths resolve on a worker, using the address bar's shell aliases.

use crate::skin::Skin;
pub use mdfile_core::sidebar::Preferences;
use mdfile_core::sidebar::{Kind, ProbeStatus, Space, Volume, drive_label};
use mdfile_win::shell_address::Alias;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::KeyPress;
use mdshared_ui::keys::KeyName;
use mdshared_ui::sections::{Entry, Sections};
use mdshared_ui::{glyph, pane, scroll, theme::Palette};

mod input;
mod places;
#[cfg(test)]
pub(crate) mod tests;
pub use places::Places;

// Drawn paths from kit.js (16-unit viewBox).
const DESKTOP: &str = "M2 2.5h12a.5 .5 0 0 1 .5 .5v7.5a.5 .5 0 0 1-.5 .5H2a.5 .5 0 0 1-.5-.5V3a.5 .5 0 0 1 .5-.5zM5.5 14h5M8 11v3";
const VIDEOS: &str = "M2.5 3.5h11a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1zM6.7 5.9l3.6 2.1-3.6 2.1z";
const PINS: [(Alias, &str, &str); 7] = [
    (Alias::Profile, "Home", glyph::HOME),
    (Alias::Desktop, "Desktop", DESKTOP),
    (Alias::Downloads, "Downloads", glyph::DOWNLOAD),
    (Alias::Documents, "Documents", glyph::DOC),
    (Alias::Pictures, "Pictures", glyph::IMAGE),
    (Alias::Music, "Music", glyph::MUSIC),
    (Alias::Videos, "Videos", VIDEOS),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Known(Alias),
    Drive(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Changed(Preferences),
    Open(Target),
}

struct Drive {
    unresolved: bool,
    letter: char,
    icon: &'static str,
    label: String,
    suffix: String,
    detail: String,
    space: Option<Space>,
}

fn free_text(bytes: u64) -> String {
    let mut size = bytes as f64;
    for unit in ["B", "KB", "MB", "GB", "TB", "PB", "EB"] {
        if size < 1024.0 {
            return if size < 10.0 && size.fract() != 0.0 {
                format!("{size:.1} {unit} free")
            } else {
                format!("{size:.0} {unit} free")
            };
        }
        size /= 1024.0;
    }
    unreachable!("a u64 holds less than 16 EiB")
}

impl Drive {
    fn new(v: &Volume) -> Option<Self> {
        let letter = v.letter.filter(char::is_ascii_uppercase)?;
        let (icon, fallback) = match v.kind {
            Kind::Removable => (glyph::USB, "USB Drive"),
            Kind::Network => (glyph::GLOBE, "Network Drive"),
            Kind::Optical => (glyph::DRIVE, "Optical Drive"),
            Kind::Fixed => (glyph::DRIVE, "Local Disk"),
            _ => (glyph::DRIVE, "Drive"),
        };
        let label = v.label.as_deref().and_then(drive_label).unwrap_or(fallback);
        let space = v.space.filter(|s| s.total > 0 && s.available <= s.total);
        let detail = match v.status {
            ProbeStatus::NotResponding => "Not responding".into(),
            ProbeStatus::Unavailable => "Unavailable".into(),
            _ => space.map_or_else(String::new, |s| free_text(s.available)),
        };
        Some(Self {
            unresolved: false,
            letter,
            icon,
            label: label.to_owned(),
            suffix: format!(" ({letter}:)"),
            detail,
            space: if matches!(
                v.status,
                ProbeStatus::NotResponding | ProbeStatus::Unavailable
            ) {
                None
            } else {
                space
            },
        })
    }
}

pub struct Sidebar {
    prefs: Preferences,
    area: Rect,
    view: Rect,
    skin: Skin,
    sections: Sections,
    drives: Vec<Drive>,
    input: input::Input,
    #[cfg(feature = "measure-m1")]
    measured_pins: Option<(Rect, usize)>,
}

impl Sidebar {
    pub fn restore_preferences(&mut self, prefs: Preferences) {
        if self.prefs != prefs {
            // A delayed read is not a focus transfer. A change below a held
            // pin cannot move it, but collapsing its own group can.
            if prefs.hidden || prefs.pinned_closed != self.prefs.pinned_closed {
                self.input.cancel_pointer();
            } else if prefs.drives_closed != self.prefs.drives_closed {
                self.input.clear_drives();
            }
            self.prefs = prefs;
            self.sync_sections();
            self.reveal_focus();
        }
    }

    pub fn new(skin: Skin, prefs: Preferences, volumes: &[Volume]) -> Self {
        let empty = Rect::new(0.0, 0.0, 0.0, 0.0);
        let mut sidebar = Self {
            prefs,
            area: empty,
            view: empty,
            skin,
            sections: Sections::new(0.0, 0.0),
            drives: Vec::new(),
            input: input::Input::default(),
            #[cfg(feature = "measure-m1")]
            measured_pins: None,
        };
        sidebar.set_drives(volumes);
        sidebar
    }

    /// The pins and the drives a click could open, with their titles and icons.
    pub fn destinations(&self) -> impl Iterator<Item = (Target, String, &'static str)> + '_ {
        let pins = PINS.map(|(alias, title, icon)| (Target::Known(alias), title.into(), icon));
        pins.into_iter()
            .chain(self.drives.iter().filter(|d| !d.unresolved).map(|d| {
                let title = format!("{}{}", d.label, d.suffix);
                (Target::Drive(d.letter), title, d.icon)
            }))
    }

    pub fn set_drives(&mut self, volumes: &[Volume]) {
        self.replace_drives(volumes, |_| false, |_| false);
    }

    fn replace_drives(
        &mut self,
        volumes: &[Volume],
        retired: impl Fn(char) -> bool,
        unresolved: impl Fn(char) -> bool,
    ) {
        let focused = match self.input.focus {
            Some(Entry::Row { group: 1, row }) => Some(&self.drives[row]),
            _ => None,
        };
        let drives: Vec<_> = volumes
            .iter()
            .filter_map(Drive::new)
            .map(|mut drive| {
                drive.unresolved = unresolved(drive.letter);
                drive
            })
            .collect();
        let identity = |d: &Drive| (d.letter, d.unresolved);
        let changed = !self
            .drives
            .iter()
            .map(identity)
            .eq(drives.iter().map(identity));
        let retired_focus = focused.is_some_and(|d| retired(d.letter));
        if changed || retired_focus {
            self.input.clear_drives();
        }
        if let Some(old) = focused {
            self.input.focus = Some(
                drives
                    .iter()
                    .position(|d| {
                        !retired_focus && !old.unresolved && !d.unresolved && d.letter == old.letter
                    })
                    .map_or(Entry::Heading(1), |row| Entry::Row { group: 1, row }),
            );
        }
        self.drives = drives;
        let scroll = self.sections.scroll;
        let metrics = self.skin.sidebar_metrics();
        let mut s = Sections::new(self.view.h, metrics.row_pitch());
        s.sticky_headings = false;
        s.headings_take_cursor = true;
        // Adjacent 1px CSS margins collapse. Each entry owns the gap *after* it;
        // an expanded heading additionally owns the gap before its first child.
        let head = metrics.head_h();
        s.add_group(PINS.len(), Some(head + 1.0));
        s.add_group(self.drives.len(), Some(head + 1.0));
        for i in s.rows_of(1) {
            s.set_height(i, self.skin.sidebar_drive_h + 1.0);
        }
        self.sections = s;
        self.sync_sections();
        self.sections.scroll = self.sections.clamp_scroll(scroll);
        if changed || retired_focus {
            self.reveal_focus();
        }
    }

    fn reveal_focus(&mut self) {
        if let Some(i) = self
            .input
            .focus
            .and_then(|entry| self.sections.index(entry))
        {
            self.sections.scroll = self.sections.reveal(i);
        }
    }

    fn sync_sections(&mut self) {
        let h = self.skin.sidebar_metrics().head_h();
        for (group, closed) in [(0, self.prefs.pinned_closed), (1, self.prefs.drives_closed)] {
            let i = self.sections.index(Entry::Heading(group)).unwrap();
            let gap = !closed && !self.sections.rows_of(group).is_empty();
            self.sections.set_height(i, h + if gap { 1.0 } else { 0.0 });
            self.sections.set_collapsed(group, closed);
            if closed && matches!(self.input.focus,Some(Entry::Row{group:g,..}) if g==group) {
                self.input.focus = Some(Entry::Heading(group));
            }
        }
    }

    /// Call before dispatch and paint. Returned width is the space reserved from Details.
    /// Where `layout` puts it, without doing so.
    pub fn area(&self, window: Rect) -> Rect {
        self.skin.sidebar_rect(window, self.prefs.hidden)
    }

    pub fn layout(&mut self, window: Rect) -> Rect {
        let area = self.area(window);
        let resized = area != self.area;
        if resized {
            self.input.cancel_pointer();
        }
        self.area = area;
        if self.area.w == 0.0 {
            self.input = input::Input::default();
        }
        self.view = Rect::new(
            self.area.x,
            self.area.y + 2.0,
            (self.area.w - 1.0).max(0.0),
            (self.area.h - 2.0).max(0.0),
        );
        self.sections.view = self.view.h;
        self.sections.scroll = self.sections.clamp_scroll(self.sections.scroll);
        if resized {
            self.reveal_focus();
        }
        self.area
    }

    pub fn shortcut(&mut self, key: &KeyPress) -> Option<Action> {
        let m = key.mods;
        if !key.repeat
            && m.ctrl
            && !m.control
            && !m.alt
            && !m.shift
            && key.name == Some(KeyName::Char('b'))
        {
            self.prefs.hidden = !self.prefs.hidden;
            Some(Action::Changed(self.prefs))
        } else {
            None
        }
    }

    pub fn scroll_by(&mut self, dy: f32) {
        self.sections.scroll = self
            .sections
            .clamp_scroll(self.sections.scroll + f64::from(dy));
    }

    fn rect(&self, i: usize) -> Rect {
        let r = self.sections.rect(self.view, i);
        if matches!(self.sections.entry(i), Some(Entry::Heading(_))) {
            Rect::new(r.x, r.y, r.w, self.skin.sidebar_metrics().head_h())
        } else {
            let inset = self.skin.sidebar_inset;
            Rect::new(r.x + inset, r.y, r.w - 2.0 * inset, r.h - 1.0)
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Entry> {
        if self.prefs.hidden
            || self
                .sections
                .thumb(self.view)
                .is_some_and(|(track, _)| track.contains(x, y))
        {
            return None;
        }
        let i = self.sections.entry_at(self.view, x, y)?;
        self.sections
            .entry(i)
            .filter(|_| self.rect(i).contains(x, y))
    }

    #[cfg(test)]
    fn activate(&mut self, x: f32, y: f32) -> Option<Action> {
        self.invoke(self.hit(x, y)?)
    }

    fn invoke(&mut self, entry: Entry) -> Option<Action> {
        match entry {
            Entry::Heading(group) => {
                let closed = if group == 0 {
                    &mut self.prefs.pinned_closed
                } else {
                    &mut self.prefs.drives_closed
                };
                *closed = !*closed;
                self.sync_sections();
                Some(Action::Changed(self.prefs))
            }
            Entry::Row { group: 0, row } => Some(Action::Open(Target::Known(PINS[row].0))),
            Entry::Row { row, .. } => (!self.drives[row].unresolved)
                .then_some(Action::Open(Target::Drive(self.drives[row].letter))),
        }
    }

    #[cfg(feature = "measure-m1")]
    pub fn begin_measurement(&mut self, damage: Rect) {
        self.measured_pins = Some((damage, 0));
    }

    #[cfg(feature = "measure-m1")]
    pub fn painted_pins(&self) -> usize {
        self.measured_pins.map_or(0, |(_, count)| count)
    }

    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        pointer: (f32, f32),
        selected: Option<Target>,
    ) {
        if self.area.w == 0.0 || self.prefs.hidden {
            return;
        }
        p.fill(self.area, pal.pane);
        p.fill(
            Rect::new(self.view.right(), self.area.y, 1.0, self.area.h),
            pal.line,
        );
        let clip = p.clip(self.view);
        let metrics = self.skin.sidebar_metrics();
        let hover = self.hit(pointer.0, pointer.1);
        for i in self.sections.visible() {
            let entry = self.sections.entry(i).unwrap();
            let r = self.rect(i);
            let hovered = hover == Some(entry);
            let (target, title, icon, cy) = match entry {
                Entry::Heading(group) => {
                    if hovered {
                        p.fill(r, pal.hover);
                    }
                    let chevron = if self.sections.is_collapsed(group) {
                        glyph::RIGHT
                    } else {
                        glyph::DOWN
                    };
                    p.icon(chevron, 12.0, r.right() - 18.0, r.cy(), pal.faint);
                    p.text(
                        Face::Semibold,
                        metrics.head_text_size(),
                        r.x + metrics.head_pad_x(),
                        r.cy() - p.px(),
                        ["Pinned", "Drives"][group],
                        pal.muted,
                        r.w - 48.0,
                    );
                    continue;
                }
                Entry::Row { group: 0, row } => {
                    let (alias, title, icon) = PINS[row];
                    (Target::Known(alias), title, icon, r.cy())
                }
                Entry::Row { row, .. } => {
                    let d = &self.drives[row];
                    (
                        Target::Drive(d.letter),
                        d.label.as_str(),
                        d.icon,
                        r.y + self.skin.sidebar_title_y,
                    )
                }
            };
            pane::draw_row_fill_with(
                &metrics,
                p,
                pal,
                r,
                hovered,
                false,
                selected == Some(target),
            );
            let icon_x = r.x + self.skin.sidebar_pad;
            let icon_size = self.skin.sidebar_icon;
            p.icon(
                icon,
                icon_size,
                icon_x + icon_size / 2.,
                r.y + self.skin.sidebar_row_h / 2.,
                pal.muted,
            );
            // DirectWrite centres the ink a little below the mockup's CSS line box.
            let cy = cy - 0.5 * p.px();
            let x = icon_x + icon_size + self.skin.sidebar_gap;
            let size = self.skin.font_size;
            let width = r.right() - x - self.skin.sidebar_gap;
            if let Entry::Row { group: 1, row } = entry {
                let drive = &self.drives[row];
                // Shape separately so even an RTL name cannot reorder the real letter.
                let suffix_w = p.measure(Face::Ui, size, &drive.suffix).ceil();
                let room = (width - suffix_w).max(0.0);
                let used = p.text(Face::Ui, size, x, cy, title, pal.text, room);
                p.text(
                    Face::Ui,
                    size,
                    x + used.min(room),
                    cy,
                    &drive.suffix,
                    pal.text,
                    suffix_w,
                );
                let mut detail_x = x;
                if let Some(space) = drive.space {
                    let bar = Rect::new(
                        x,
                        r.y + self.skin.sidebar_meter_y,
                        self.skin.sidebar_meter_w,
                        self.skin.sidebar_meter_h,
                    );
                    let low = u128::from(space.available) * 10 < u128::from(space.total);
                    p.rbox(bar, bar.h / 2., pal.line);
                    p.rbox(
                        Rect {
                            w: bar.w * space.used_fraction(),
                            ..bar
                        },
                        bar.h / 2.,
                        if low { pal.danger } else { pal.accent },
                    );
                    detail_x = bar.right() + self.skin.sidebar_gap;
                }
                p.text(
                    Face::Ui,
                    metrics.head_text_size(),
                    detail_x,
                    r.y + self.skin.sidebar_space_y,
                    &drive.detail,
                    pal.muted,
                    r.right() - detail_x,
                );
            } else {
                p.text(Face::Ui, size, x, cy, title, pal.text, width);
                #[cfg(feature = "measure-m1")]
                if let Some((damage, count)) = &mut self.measured_pins
                    && [self.view, *damage].iter().all(|clip| {
                        r.x >= clip.x
                            && r.y >= clip.y
                            && r.right() <= clip.right()
                            && r.bottom() <= clip.bottom()
                    })
                {
                    *count += 1;
                }
            }
        }
        if let Some((track, thumb)) = self.sections.thumb(self.view) {
            scroll::draw_scrollbar(p, pal, track, thumb, track.contains(pointer.0, pointer.1));
        }
        if let Some(entry) = self.input.focus
            && let Some(i) = self.sections.index(entry)
        {
            let r = self.rect(i);
            p.fill(
                Rect::new(r.x + 12., r.bottom() - 1., r.w - 24., 1.),
                pal.accent,
            );
        }
        p.restore(clip);
    }
}
