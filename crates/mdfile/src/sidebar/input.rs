use super::*;
#[cfg(feature = "a11y")]
use mdshared_ui::a11y::{self, accesskit};
use mdshared_ui::{
    host::{Button, Event},
    press,
    rows::Nav,
};

#[derive(Default)]
pub(super) struct Input {
    pub(super) focus: Option<Entry>,
    held: Option<Entry>,
    pointer: (f32, f32),
    drag: Option<f32>,
}

impl Input {
    pub(super) fn cancel_pointer(&mut self) {
        self.drag = None;
        self.held = None;
    }

    pub(super) fn clear_drives(&mut self) {
        self.drag = None;
        // A hotplug can put a different drive under a stationary pointer.
        if matches!(self.held, Some(Entry::Row { group: 1, .. })) {
            self.held = None;
        }
    }
}

impl Sidebar {
    pub fn cancel_pointer(&mut self) {
        self.input.cancel_pointer();
    }

    pub fn has_focus(&self) -> bool {
        self.input.focus.is_some()
    }

    pub fn captures_pointer(&self) -> bool {
        self.input.drag.is_some() || self.input.held.is_some()
    }

    /// F6 traverses regions even while the address field is editing. Tab belongs
    /// to the active editor first (completion), then the window's traversal order.
    pub fn owns_event(&self, event: &Event) -> bool {
        if self.area.w == 0. {
            return false;
        }
        match event {
            Event::Key(k) if !k.mods.alt && !k.mods.control && !k.mods.ctrl => {
                self.has_focus() || matches!(k.name, Some(KeyName::F(6)))
            }
            Event::PointerMove { .. }
            | Event::PointerLeave
            | Event::Release {
                button: Button::Left,
                ..
            } => self.captures_pointer(),
            #[cfg(feature = "a11y")]
            Event::Action(_) => true, // target lookup rejects requests for other regions
            _ => false,
        }
    }

    pub fn pointer(&self) -> (f32, f32) {
        self.input.pointer
    }

    pub fn blur(&mut self) {
        self.input.focus = None;
        self.input.cancel_pointer();
    }

    fn reveal(&mut self, i: usize) {
        self.sections.scroll = self.sections.reveal(i);
    }

    fn focusable(&self, entry: Entry) -> bool {
        !matches!(entry, Entry::Row { group: 1, row } if self.drives[row].unresolved)
    }

    fn navigate_focus(&mut self, nav: Nav) {
        let current = self.input.focus.and_then(|e| self.sections.index(e));
        let Some(target) = self.sections.nav(current, nav) else {
            return;
        };
        let enabled = |&i: &usize| {
            self.sections.is_shown(i) && self.sections.entry(i).is_some_and(|e| self.focusable(e))
        };
        // PageDown may land in a disabled tail. Fall back to the last
        // enabled stop rather than skipping the whole page.
        let i = match nav {
            Nav::Down | Nav::PageDown | Nav::Home => (target..self.sections.len())
                .find(enabled)
                .or_else(|| (0..target).rev().find(enabled)),
            Nav::Up | Nav::PageUp | Nav::End => (0..=target).rev().find(enabled),
        };
        if let Some(i) = i {
            self.input.focus = self.sections.entry(i);
            self.reveal(i);
        }
    }

    fn focus_visible(&mut self) {
        // Avoid scrolling back to a heading above the viewport. In a very
        // short window even the best candidate may be partially clipped.
        let mut clipped = None;
        for i in self.sections.visible() {
            let Some(entry) = self.sections.entry(i).filter(|&e| self.focusable(e)) else {
                continue;
            };
            let r = self.rect(i);
            if r.y >= self.view.y && r.bottom() <= self.view.bottom() {
                self.input.focus = Some(entry);
                return;
            }
            if clipped.is_none() && r.bottom() > self.view.y && r.y < self.view.bottom() {
                clipped = Some(entry);
            }
        }
        // A page of cached rows still belongs to the sidebar. Don't undo
        // the user's scroll by revealing the off-screen heading here.
        self.input.focus = clipped.or(Some(Entry::Heading(1)));
    }

    /// Returns (handled, action). Only the host decides when to change directories.
    pub fn input(&mut self, event: &Event) -> (bool, Option<Action>) {
        let old = self.input.pointer;
        if press::is_lost(event) {
            self.input.cancel_pointer();
            self.input.pointer = (-1., -1.);
            if matches!(event, Event::Focus(false)) {
                self.blur()
            }
            return (false, None);
        }
        if self.area.w == 0.0 {
            return (false, None);
        }
        match *event {
            Event::PointerMove { x, y } => {
                self.input.pointer = (x, y);
                if let Some(grab) = self.input.drag
                    && let Some((track, thumb)) = self.sections.thumb(self.view)
                {
                    self.sections.scroll = f64::from(scroll::offset_for_thumb(
                        track,
                        thumb.h,
                        y - grab,
                        self.sections.content() as f32,
                        self.view.h,
                    ));
                    self.focus_visible();
                } else if !self.captures_pointer()
                    && !self.area.contains(old.0, old.1)
                    && !self.area.contains(x, y)
                {
                    return (false, None);
                }
            }
            Event::PointerLeave => {
                self.input.pointer = (-1., -1.);
                return (
                    self.captures_pointer() || self.area.contains(old.0, old.1),
                    None,
                );
            }
            Event::Wheel { dy, .. } if self.area.contains(old.0, old.1) => self.scroll_by(-dy),
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => {
                self.blur();
                if !self.area.contains(x, y) {
                    return (false, None);
                }
                self.input.pointer = (x, y);
                if let Some((track, thumb)) = self.sections.thumb(self.view)
                    && track.contains(x, y)
                {
                    if thumb.contains(x, y) {
                        self.input.drag = Some(y - thumb.y);
                    } else {
                        self.scroll_by(if y < thumb.y {
                            -self.view.h
                        } else {
                            self.view.h
                        });
                    }
                    self.focus_visible();
                } else {
                    let hit = self.hit(x, y);
                    if hit.is_some_and(|entry| !self.focusable(entry)) {
                        // Confirmation may arrive before either Enter or release.
                        // Neither should inherit a cached drive's identity.
                        self.input.focus = Some(Entry::Heading(1));
                        self.reveal_focus();
                        return (true, None);
                    }
                    self.input.held = hit;
                    // A command can cancel capture before release. It still
                    // belongs to this destination, not the file behind it.
                    self.input.focus = self.input.held;
                }
            }
            Event::Press { x, y, .. } if self.area.contains(x, y) => {
                self.input.cancel_pointer();
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                if self.input.drag.take().is_some() {
                    return (true, None);
                }
                let Some(held) = self.input.held.take() else {
                    return (false, None);
                };
                if self.hit(x, y) == Some(held) {
                    if matches!(held, Entry::Row { .. }) {
                        self.input.focus = None;
                    }
                    return (true, self.invoke(held));
                }
            }
            Event::Key(ref k) if !k.mods.alt && !k.mods.control && !k.mods.ctrl => {
                self.input.cancel_pointer();
                if matches!(k.name, Some(KeyName::Tab | KeyName::F(6))) {
                    if k.repeat {
                        return (true, None);
                    }
                    if self.input.focus.is_none() {
                        self.navigate_focus(if k.mods.shift { Nav::End } else { Nav::Home });
                    } else {
                        self.blur();
                    }
                    return (true, None);
                }
                if k.mods.shift {
                    return (false, None);
                }
                let Some(entry) = self.input.focus else {
                    return (false, None);
                };
                let nav = match k.name {
                    Some(KeyName::Up) => Nav::Up,
                    Some(KeyName::Down) => Nav::Down,
                    Some(KeyName::Home) => Nav::Home,
                    Some(KeyName::End) => Nav::End,
                    Some(KeyName::PageDown) => Nav::PageDown,
                    Some(KeyName::PageUp) => Nav::PageUp,
                    Some(KeyName::Enter | KeyName::Space) if !k.repeat => {
                        return (true, self.invoke(entry));
                    }
                    Some(KeyName::Escape) => {
                        self.blur();
                        return (true, None);
                    }
                    _ => return (false, None),
                };
                self.navigate_focus(nav);
            }
            #[cfg(feature = "a11y")]
            Event::Action(ref req) => return self.access(req),
            _ => return (false, None),
        }
        (true, None)
    }
}

#[cfg(feature = "a11y")]
impl Sidebar {
    fn author(&self, entry: Entry) -> String {
        match entry {
            Entry::Heading(group) => format!("Sidebar.Section.{group}"),
            Entry::Row { group: 0, row } => format!("Sidebar.Pin.{}", PINS[row].1),
            Entry::Row { row, .. } => format!("Sidebar.Drive.{}", self.drives[row].letter),
        }
    }

    pub fn nodes(
        &self,
        tree: &mut a11y::Tree,
        children: &mut Vec<accesskit::NodeId>,
        selected: Option<Target>,
    ) -> Option<accesskit::NodeId> {
        if self.area.w == 0.0 {
            return None;
        }
        let mut items = Vec::new();
        for i in 0..self.sections.len() {
            if !self.sections.is_shown(i) {
                continue;
            }
            let entry = self.sections.entry(i).unwrap();
            let author = self.author(entry);
            let id = a11y::id(&author);
            let bounds = a11y::clip(self.rect(i), self.view);
            let r = bounds.unwrap_or(Rect::new(0., 0., 0., 0.));
            let mut node = match entry {
                Entry::Heading(group) => a11y::expander(
                    ["Pinned", "Drives"][group],
                    &author,
                    r,
                    !self.sections.is_collapsed(group),
                ),
                Entry::Row { group: 0, row } => {
                    let mut n = a11y::button(PINS[row].1, &author, r, false);
                    n.set_selected(selected == Some(Target::Known(PINS[row].0)));
                    n
                }
                Entry::Row { row, .. } => {
                    let d = &self.drives[row];
                    let mut n = a11y::button(
                        &format!("{}{} {}", d.label, d.suffix, d.detail),
                        &author,
                        r,
                        d.unresolved,
                    );
                    n.set_selected(selected == Some(Target::Drive(d.letter)));
                    n
                }
            };
            if bounds.is_none() {
                node.clear_bounds();
            }
            node.add_action(accesskit::Action::ScrollIntoView);
            tree.add(id, node);
            items.push(id);
        }
        let id = a11y::id("Sidebar");
        tree.add(id, a11y::group("Sidebar", "Sidebar", self.area, items));
        children.push(id);
        self.input.focus.map(|e| a11y::id(&self.author(e)))
    }

    fn access(&mut self, req: &accesskit::ActionRequest) -> (bool, Option<Action>) {
        use accesskit::Action as A;
        for i in 0..self.sections.len() {
            if !self.sections.is_shown(i) {
                continue;
            }
            let entry = self.sections.entry(i).unwrap();
            if a11y::id(&self.author(entry)) != req.target_node {
                continue;
            }
            // Tree membership alone does not imply action support.
            let invoke = match (req.action, entry) {
                (A::ScrollIntoView, _) => {
                    self.reveal(i);
                    return (true, None);
                }
                (A::Focus | A::Click, _) if self.focusable(entry) => req.action == A::Click,
                (A::Expand | A::Collapse, Entry::Heading(group)) => {
                    self.sections.is_collapsed(group) == (req.action == A::Expand)
                }
                _ => return (false, None),
            };
            self.input.cancel_pointer();
            self.reveal(i);
            self.input.focus = Some(entry);
            return (true, if invoke { self.invoke(entry) } else { None });
        }
        (false, None)
    }
}
