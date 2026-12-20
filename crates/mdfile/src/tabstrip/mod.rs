//! Window-local, borrowed title-row adapter. The host owns capture, menus and all mutations.

use crate::skin::Skin;
use mdfile_core::state::TabId;
use mdshared_ui::{
    chrome::{self, Metrics, TabState, TabStyle},
    gfx::{Face, Painter, Rect},
    glyph,
    theme::Palette,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub struct Tab<'a> {
    pub id: TabId,
    pub label: &'a str,
    pub icon: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Body(TabId),
    Close(TabId),
    Plus,
    Overflow,
}

impl Target {
    fn id(self) -> Option<TabId> {
        match self {
            Self::Body(id) | Self::Close(id) => Some(id),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    New,
    Activate(TabId),
    Close(TabId),
    Duplicate(TabId),
    CloseOthers(TabId),
    CloseRight(TabId),
    Reopen,
    /// Place `tab` at the current index of `over` (resolve before removal).
    Reorder {
        tab: TabId,
        over: TabId,
    },
    Context(TabId),
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Duplicate,
    MoveToWindow,
    Close,
    CloseOthers,
    CloseRight,
    Reopen,
}

pub const MENU: [Action; 6] = [
    Action::Duplicate,
    Action::MoveToWindow,
    Action::Close,
    Action::CloseOthers,
    Action::CloseRight,
    Action::Reopen,
];

pub struct Strip<'a> {
    tabs: &'a [Tab<'a>],
    active: TabId,
    skin: Skin,
    metrics: Metrics,
    width: f32,
    first: usize,
    visible: usize,
    cell: f32,
    plus: Option<Rect>,
    overflow: Option<Rect>,
}

impl<'a> Strip<'a> {
    fn new(skin: Skin, width: f32, tabs: &'a [Tab<'a>], active: TabId, previous: usize) -> Self {
        let metrics = Metrics::new()
            .with_title_h(skin.title_h)
            .with_tab_top_inset(skin.title_h - skin.tab_h)
            .with_tab_radius(skin.tab_radius)
            .with_tab_hover_radius(skin.radius)
            .with_close_radius(skin.small_radius);
        // Mockup 07: each 30px button has its own 4px margin on both sides.
        let edge = metrics.new_tab_btn();
        let margin = metrics.new_tab_w() - edge;
        let slot = edge + 2. * margin;
        let room = (skin.title_max_w(width, chrome::NATIVE_FRAME) - metrics.drag_min()).max(0.);
        let floor = skin.tab_floor_w;
        let crowded = !tabs.is_empty() && room - slot < tabs.len() as f32 * floor;
        let buttons = if crowded { 2. } else { 1. };
        let space = (room - buttons * slot).max(0.);
        let visible = tabs.len().min((space / floor) as usize);
        let mut first = previous.min(tabs.len() - visible);
        if let Some(i) = tabs.iter().position(|t| t.id == active) {
            first = first.clamp((i + 1).saturating_sub(visible.max(1)), i);
        }
        let preferred = 180_f32.clamp(skin.tab_min_w, skin.tab_max_w);
        let cell = if crowded {
            floor
        } else {
            preferred.min((space / visible.max(1) as f32).floor())
        };
        let end = skin.tabs_left + visible as f32 * cell;
        let button = |x| {
            Rect::new(
                x + margin,
                skin.title_h - (skin.tab_h + edge) / 2.,
                edge,
                edge,
            )
        };
        let plus = (room >= buttons * slot).then(|| button(end));
        let overflow =
            (crowded && room >= slot).then(|| button(end + if plus.is_some() { slot } else { 0. }));
        Self {
            tabs,
            active,
            skin,
            metrics,
            width,
            first,
            visible,
            cell,
            plus,
            overflow,
        }
    }

    /// Includes hidden tabs. Bind popup rows by ID, never by display index.
    pub fn all(&self) -> &'a [Tab<'a>] {
        self.tabs
    }

    pub fn select(&self, id: TabId) -> Option<Command> {
        self.tabs
            .iter()
            .any(|t| t.id == id)
            .then_some(Command::Activate(id))
    }

    /// None means disabled, including when the target disappeared while the menu was open.
    pub fn action(&self, id: TabId, action: Action, can_reopen: bool) -> Option<Command> {
        let i = self.tabs.iter().position(|t| t.id == id)?;
        Some(match action {
            Action::Duplicate => Command::Duplicate(id),
            Action::Close => Command::Close(id),
            Action::CloseOthers if self.tabs.len() > 1 => Command::CloseOthers(id),
            Action::CloseRight if i + 1 < self.tabs.len() => Command::CloseRight(id),
            Action::Reopen if can_reopen => Command::Reopen,
            _ => return None,
        })
    }

    fn cells(&self) -> impl Iterator<Item = (Tab<'a>, chrome::TabDrawn)> + '_ {
        // Ask for the potential hover close, even before the first motion event.
        let hover = TabState {
            hovered: true,
            ..Default::default()
        };
        self.tabs[self.first..self.first + self.visible]
            .iter()
            .enumerate()
            .map(move |(i, tab)| {
                let x = self.skin.tabs_left + i as f32 * self.cell;
                (
                    *tab,
                    chrome::tab_rects_with(&self.metrics, x, self.cell, &hover, &TabStyle::new()),
                )
            })
    }

    /// A miss passes through to the host (resize band, caption, logo or drag space).
    pub fn hit(&self, (x, y): (f32, f32)) -> Option<Target> {
        for (tab, rects) in self.cells() {
            if rects.tab.contains(x, y) {
                return Some(if rects.close.is_some_and(|b| b.contains(x, y)) {
                    Target::Close(tab.id)
                } else {
                    Target::Body(tab.id)
                });
            }
        }
        if self.plus.is_some_and(|b| b.contains(x, y)) {
            Some(Target::Plus)
        } else if self.overflow.is_some_and(|b| b.contains(x, y)) {
            Some(Target::Overflow)
        } else {
            None
        }
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, pointer: (f32, f32), input: &Input) {
        let hot = self.hit(pointer);
        let hovered = hot.and_then(Target::id);
        let held = input.press.as_ref().filter(|s| s.button == Button::Left);
        let pressed = held.map(|s| s.target);
        let dragging = held.filter(|s| s.drag).and_then(|s| s.target.id());
        let mut cells = self.cells().peekable();
        while let Some((tab, rects)) = cells.next() {
            let b = rects.tab;
            let close = Some(Target::Close(tab.id));
            let state = TabState {
                active: tab.id == self.active,
                hovered: hovered == Some(tab.id),
                dragging: dragging == Some(tab.id),
                close_hovered: hot == close && dragging.is_none(),
                close_pressed: pressed == close,
                ..Default::default()
            };
            // CSS makes the close inherit the tab's foreground, including
            // when the pointer is directly over the close button.
            let close_ink = if state.active { pal.text } else { pal.muted };
            let chrome_pal = Palette {
                muted: close_ink,
                text: close_ink,
                ..*pal
            };
            chrome::draw_tab_with(
                &self.metrics,
                p,
                &chrome_pal,
                b.x,
                b.w,
                self.width,
                "",
                &state,
                &TabStyle::new().with_icon(""),
            );
            if !state.active
                && !state.hovered
                && !state.dragging
                && cells.peek().is_some_and(|(next, _)| {
                    next.id != self.active && Some(next.id) != hovered && Some(next.id) != dragging
                })
            {
                // A CSS pixel, not a one-device-pixel hairline.
                p.fill(Rect::new(b.right() - 1., b.cy() - 8., 1., 16.), pal.line);
            }
            let icon = self.metrics.tab_icon_size();
            let center = if rects.close.is_some() {
                b.x + 12. + icon / 2.
            } else {
                b.cx()
            };
            p.icon(
                tab.icon,
                icon,
                center,
                b.cy(),
                if state.active { pal.accent } else { pal.muted },
            );
            if let Some(x) = rects.close {
                let left = center + icon / 2. + self.skin.radius;
                let room = x.x - self.skin.radius - left;
                if room > 0. {
                    let (face, color) = if state.active {
                        (Face::Semibold, pal.text)
                    } else {
                        (Face::Ui, pal.muted)
                    };
                    // At 1x the toolkit rounds the 12.5px line down the screen
                    // one device pixel farther than Segoe in mockup 07.
                    let cy = if p.px() == 1. { b.cy() - 1. } else { b.cy() };
                    p.text(
                        face,
                        self.metrics.tab_text_size(),
                        left,
                        cy,
                        tab.label,
                        color,
                        room,
                    );
                }
            }
        }
        for (button, target, icon) in [
            (self.plus, Target::Plus, glyph::PLUS),
            (self.overflow, Target::Overflow, glyph::DOWN),
        ] {
            if let Some(b) = button {
                if hot == Some(target) {
                    p.rbox(
                        b,
                        self.skin.radius,
                        if pressed == hot { pal.press } else { pal.hover },
                    );
                }
                p.icon(icon, 12., b.cx(), b.cy(), pal.text);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

struct Press {
    target: Target,
    button: Button,
    origin: (f32, f32),
    drag: bool,
    order: Vec<TabId>,
    active: TabId,
    first: usize,
    width: f32,
}

impl Press {
    fn matches(&self, strip: &Strip) -> bool {
        self.active == strip.active
            && self.first == strip.first
            && self.width == strip.width
            && strip
                .all()
                .iter()
                .map(|t| t.id)
                .eq(self.order.iter().copied())
    }
}

#[derive(Default)]
pub struct Input {
    press: Option<Press>,
    first: usize,
}

impl Input {
    /// Reconcile on every host layout, including keyboard activation. If
    /// `captured()` becomes false, release native capture before routing input.
    pub fn layout<'a>(
        &mut self,
        skin: Skin,
        width: f32,
        tabs: &'a [Tab<'a>],
        active: TabId,
    ) -> Strip<'a> {
        let strip = Strip::new(skin, width, tabs, active, self.first);
        self.first = strip.first;
        if self.press.as_ref().is_some_and(|s| !s.matches(&strip)) {
            self.cancel();
        }
        strip
    }

    pub fn captured(&self) -> bool {
        self.press.is_some()
    }

    pub fn cancel(&mut self) {
        self.press = None;
    }

    /// True requests host capture. A second press cannot steal an existing gesture.
    pub fn down(&mut self, strip: &Strip, button: Button, origin: (f32, f32)) -> bool {
        let Some(target) = strip.hit(origin) else {
            return false;
        };
        if self.captured() || (button != Button::Left && target.id().is_none()) {
            return false;
        }
        self.press = Some(Press {
            target,
            button,
            origin,
            drag: false,
            order: strip.all().iter().map(|t| t.id).collect(),
            active: strip.active,
            first: strip.first,
            width: strip.width,
        });
        true
    }

    pub fn motion(&mut self, (x, y): (f32, f32)) {
        if let Some(s) = &mut self.press
            && s.button == Button::Left
            && matches!(s.target, Target::Body(_))
        {
            s.drag |= (x - s.origin.0).abs().max((y - s.origin.1).abs()) >= 4.;
        }
    }

    pub fn up(&mut self, strip: &Strip, button: Button, at: (f32, f32)) -> Option<Command> {
        if self.press.as_ref()?.button != button {
            return None;
        }
        self.motion(at);
        let s = self.press.take()?;
        if !s.matches(strip) {
            return None;
        }
        let end = strip.hit(at)?;
        if s.drag {
            let tab = s.target.id()?;
            let over = end.id()?;
            return (tab != over).then_some(Command::Reorder { tab, over });
        }
        if button != Button::Left {
            let id = s.target.id()?;
            return (end.id() == Some(id)).then_some(if button == Button::Middle {
                Command::Close(id)
            } else {
                Command::Context(id)
            });
        }
        (end == s.target).then_some(match end {
            Target::Body(id) => Command::Activate(id),
            Target::Close(id) => Command::Close(id),
            Target::Plus => Command::New,
            Target::Overflow => Command::Overflow,
        })
    }
}
