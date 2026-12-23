//! The title owns gestures and popup snapshots; only tab_command mutates the window.
use super::*;
use crate::tabstrip::{self as strip, Action as Row, Command};
use mdfile_core::state::{TabDescriptor, TabId};
use mdshared_ui::menu::{Item, Menu};
#[cfg(feature = "a11y")]
use strip::Target as Hit;
use tabs::TabCommand;

#[derive(Clone, Copy)]
enum Choice {
    Heading,
    Select(TabId),
    Context(TabId, Row),
}

#[derive(Default)]
pub(super) struct Title {
    input: strip::Input,
    painted: Option<Painted>,
    // A cancelled gesture or dismissed popup still owns its matching up.
    held: Vec<Button>,
    pointer: Option<(f32, f32)>,
    popup: Option<Menu<Choice>>,
    popup_painted: bool,
    discard_ime: bool,
    #[cfg(feature = "a11y")]
    serial: u64,
    #[cfg(feature = "a11y")]
    targets: Vec<Accessible>,
}

// Layout and AccessKit may already describe the next frame. Pointer intent
// belongs to the last frame that actually covered the whole strip.
struct Painted {
    width: f32,
    active: TabId,
    order: Vec<TabId>,
}

impl Title {
    pub(super) fn modal(&self) -> bool {
        self.popup.is_some()
    }

    pub(super) fn busy(&self) -> bool {
        self.modal() || self.input.captured()
    }

    pub(super) fn draw_popup(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        size: (f32, f32),
        top: f32,
    ) {
        if let Some(menu) = &mut self.popup {
            let area = Rect::new(0., top, size.0, (size.1 - top).max(0.));
            let clip = p.clip(area);
            menu.draw_in(p, pal, area);
            // Placement applies deferred keyboard reveals even if this draw
            // only covered a sliver of the popup. Wait for all rows to paint.
            let (x0, y0, x1, y1) = p.dev_rect(menu.rect());
            if clip.0 <= x0 && clip.1 <= y0 && clip.2 >= x1 && clip.3 >= y1 {
                self.popup_painted = true;
            }
            p.restore(clip);
        }
    }
}

fn button(b: Button) -> Option<strip::Button> {
    Some(match b {
        Button::Left => strip::Button::Left,
        Button::Right => strip::Button::Right,
        Button::Middle => strip::Button::Middle,
        _ => return None,
    })
}

#[cfg(feature = "a11y")]
struct Accessible {
    hit: Hit,
    rect: Rect,
    author: String,
    label: String,
    selected: bool,
}

#[cfg(feature = "a11y")]
impl Title {
    // Row IDs must not alias those in a previously served popup.
    fn author(serial: u64) -> String {
        format!("TabMenu-{serial}")
    }

    pub(super) fn popup_nodes(
        &self,
        tree: &mut a11y::Tree,
        name: &str,
        scale: f32,
    ) -> Option<accesskit::NodeId> {
        let menu = self.popup.as_ref()?;
        let nodes = a11y::menu(tree, menu, "Tabs", &Self::author(self.serial));
        let popup = tree.get_mut(nodes.popup)?;
        popup.set_expanded(true);
        popup.add_action(accesskit::Action::Collapse);
        tree.add(tree.root(), a11y::window(name, scale, vec![nodes.popup]));
        tree.hide_behind(nodes.popup);
        Some(nodes.active.unwrap_or(nodes.popup))
    }

    pub(super) fn nodes(
        &self,
        tree: &mut a11y::Tree,
        children: &mut Vec<accesskit::NodeId>,
        window: &mdfile_core::state::WindowState,
    ) {
        use accesskit::Action;
        let mut tabs = Vec::new();
        let mut positions = window.tabs().iter().enumerate();
        let mut bounds: Option<Rect> = None;
        for a in &self.targets {
            let id = a11y::id(&a.author);
            let mut node = match a.hit {
                Hit::Body(tab) => {
                    let Some((index, _)) = positions.find(|(_, t)| t.id() == tab) else {
                        continue;
                    };
                    let mut node = a11y::tab(&a.label, &a.author, a.rect, a.selected, index);
                    node.add_action(Action::ShowContextMenu);
                    if a.selected {
                        // Windows UIA supports Expand here but doesn't send
                        // ShowContextMenu. Expose a virtual sibling for it.
                        let author = format!("Title-Menu({tab:?})");
                        let menu = a11y::id(&author);
                        let mut button = a11y::menu_button(
                            &format!("Tab menu: {}", a.label),
                            &author,
                            a.rect,
                            false,
                            false,
                        );
                        button.remove_action(Action::Collapse);
                        button.remove_action(Action::Focus);
                        button.clear_bounds();
                        tree.add(menu, button);
                        children.push(menu);
                    }
                    let r = bounds.get_or_insert(a.rect);
                    r.w = a.rect.right() - r.x;
                    tabs.push(id);
                    node
                }
                Hit::Overflow => {
                    children.push(id);
                    let mut n = a11y::menu_button(&a.label, &a.author, a.rect, false, false);
                    n.remove_action(Action::Collapse);
                    n
                }
                _ => {
                    children.push(id);
                    a11y::button(&a.label, &a.author, a.rect, false)
                }
            };
            node.remove_action(Action::Focus);
            tree.add(id, node);
        }
        if let Some(bounds) = bounds {
            let id = a11y::id("TitleTabs");
            let mut list = a11y::tab_list("Tabs", "TitleTabs", bounds, tabs);
            list.set_size_of_set(window.tabs().len());
            tree.add(id, list);
            children.insert(0, id);
        }
    }
}

#[cfg(feature = "a11y")]
impl MdfileApp {
    pub(super) fn layout_title_nodes(&mut self, w: f32) {
        if !self.post_first_frame_started || self.opts.measuring() || self.title.modal() {
            return;
        }
        let skin = self.skin;
        let active = self.window().active_tab().id();
        let pointer = self.title.pointer;
        self.title.targets = self.with_strip(w, |s, _| {
            // Strip only exposes hit(). Measure the first equal-width cell
            // above the close, then ask chrome for the exact hover geometry.
            let metrics = chrome::Metrics::new()
                .with_title_h(skin.title_h)
                .with_tab_top_inset(skin.title_h - skin.tab_h);
            let y = skin.title_h - skin.tab_h / 2.;
            let mut targets = Vec::new();
            let mut add = |hit, rect, label, selected| {
                targets.push(Accessible {hit, rect, label, selected, author: format!("Title-{hit:?}")});
            };
            let hovered = pointer.and_then(|p| s.hit(p));
            let mut x = skin.tabs_left;
            let top = skin.title_h - skin.tab_h + 1.;
            if let Some(Hit::Body(first)) = s.hit((x,top)) {
                let mut width = skin.tab_floor_w;
                while width < skin.tab_max_w && s.hit((x+width,top)) == Some(Hit::Body(first)) {
                    width += 1.;
                }
                for t in s.all().iter().skip_while(|t| t.id != first) {
                    if s.hit((x,top)) != Some(Hit::Body(t.id)) { break; }
                    let state = chrome::TabState {
                        active: t.id == active,
                        hovered: matches!(hovered, Some(Hit::Body(id) | Hit::Close(id)) if id == t.id),
                        ..Default::default()
                    };
                    let rects = chrome::tab_rects_with(&metrics, x, width, &state, &chrome::TabStyle::new());
                    add(Hit::Body(t.id), rects.tab, t.label.to_owned(), state.active);
                    if let Some(close) = rects.close {
                        add(Hit::Close(t.id), close, format!("Close {}",t.label), false);
                    }
                    x += width;
                }
            }
            let edge = metrics.new_tab_btn();
            let margin = metrics.new_tab_w() - edge;
            for (hit,label) in [(Hit::Plus,"New tab"), (Hit::Overflow,"All tabs")] {
                let r = Rect::new(x+margin, y-edge/2., edge, edge);
                if s.hit((r.cx(),y)) == Some(hit) {
                    add(hit, r, label.into(), false);
                    x += edge + 2.*margin;
                }
            }
            targets
        });
    }

    fn title_action(&mut self, cx: &mut impl InputHost, req: &accesskit::ActionRequest) -> bool {
        use accesskit::Action;
        let active = self.window().active_tab().id();
        let menu = req.target_node == a11y::id(&format!("Title-Menu({active:?})"));
        let Some(a) = self.title.targets.iter().find(|a| {
            if menu {
                a.selected && a.hit == Hit::Body(active)
            } else {
                a11y::id(&a.author) == req.target_node
            }
        }) else {
            return false;
        };
        let (hit, x, y) = (a.hit, a.rect.x, a.rect.cy());
        let cmd = match (req.action, hit) {
            (Action::Click | Action::Expand, Hit::Body(id)) if menu => Command::Context(id),
            (Action::Click, Hit::Body(id)) => Command::Activate(id),
            (Action::ShowContextMenu, Hit::Body(id)) => Command::Context(id),
            (Action::Click, Hit::Close(id)) => Command::Close(id),
            (Action::Click, Hit::Plus) => Command::New,
            (Action::Click | Action::Expand, Hit::Overflow) => Command::Overflow,
            _ => return true,
        };
        let pointer = self.title.pointer;
        let live = self.with_strip(cx.size().0, |s, _| {
            if let Hit::Close(id) = hit
                && id != active
                && !matches!(pointer.and_then(|p| s.hit(p)), Some(Hit::Body(t) | Hit::Close(t)) if t == id)
            {
                return false;
            }
            s.hit((x, y)) == Some(hit)
        });
        if live {
            self.run_title(cx, cmd, x);
        }
        true
    }
}

impl MdfileApp {
    pub(super) fn strip_hit(&mut self, w: f32, x: f32, y: f32) -> bool {
        self.post_first_frame_started
            && !self.opts.measuring()
            && self.with_strip(w, |s, _| s.hit((x, y)).is_some())
    }

    fn with_strip<R>(
        &mut self,
        w: f32,
        f: impl FnOnce(&strip::Strip, &mut strip::Input) -> R,
    ) -> R {
        let window = self.state.window(self.window_key).unwrap();
        let labels: Vec<_> = window
            .tabs()
            .iter()
            .map(|tab| {
                let name = |descriptor: &'_ TabDescriptor| match descriptor {
                    TabDescriptor::Folder(t) => match t.folder.leaf_name() {
                        Some(name) => name.to_owned(),
                        None => t.folder.root().display_string(),
                    },
                    TabDescriptor::Home => "Home".into(),
                };
                match &tab.panes[..] {
                    // Both folders, left one first (mockup 08).
                    [left, right] => (
                        format!("{} ∣ {}", name(&left.descriptor), name(&right.descriptor)),
                        glyph::SPLIT,
                    ),
                    [pane, ..] if pane.descriptor != TabDescriptor::Home => {
                        (name(&pane.descriptor), glyph::FOLDER)
                    }
                    _ => ("Home".into(), glyph::HOME),
                }
            })
            .collect();
        let tabs: Vec<_> = window
            .tabs()
            .iter()
            .zip(&labels)
            .map(|(t, (label, icon))| strip::Tab {
                id: t.id(),
                label,
                icon,
            })
            .collect();
        let input = &mut self.title.input;
        let layout = input.layout(self.skin, w, &tabs, window.active_tab().id());
        f(&layout, input)
    }

    pub(super) fn draw_title(&mut self, p: &mut Painter, w: f32, name: &str, focused: bool) {
        let skin = self.skin;
        let pal = self.pal;
        let title = skin.title_rect(w);
        p.fill(title, pal.title);
        if !chrome::NATIVE_FRAME {
            let logo = skin.logo_rect();
            p.rbox(logo, skin.logo_radius, skin.logo_bg);
            p.icon(
                glyph::FOLDER,
                skin.logo_icon_size,
                logo.cx(),
                logo.cy(),
                [255; 3],
            );
        }
        if !self.post_first_frame_started || self.opts.measuring() {
            p.text(
                Face::Semibold,
                skin.title_font_size,
                skin.tabs_left,
                title.cy(),
                name,
                if focused { pal.text } else { pal.muted },
                skin.title_max_w(w, chrome::NATIVE_FRAME),
            );
            return;
        }
        let pointer = self.title.pointer.unwrap_or((-1., -1.));
        self.with_strip(w, |s, input| s.draw(p, &pal, pointer, input));
        if self.title_current(w) {
            return;
        }
        let clip = p.clip(title);
        p.restore(clip);
        let (x0, y0, x1, y1) = p.dev_rect(title);
        if clip.0 <= x0 && clip.1 <= y0 && clip.2 >= x1 && clip.3 >= y1 {
            self.title.painted = Some(Painted {
                width: w,
                active: self.window().active_tab().id(),
                order: self.window().tabs().iter().map(|t| t.id()).collect(),
            });
        } else {
            self.title.painted = None;
        }
    }

    fn title_current(&self, w: f32) -> bool {
        self.title.painted.as_ref().is_some_and(|paint| {
            paint.width == w
                && paint.active == self.window().active_tab().id()
                && self
                    .window()
                    .tabs()
                    .iter()
                    .map(|t| t.id())
                    .eq(paint.order.iter().copied())
        })
    }

    // Latch even if another shortcut returns to the same active ID before
    // paint: the overflow viewport can have shifted in between.
    pub(super) fn reconcile_title(&mut self, w: f32) {
        if !self.title_current(w) {
            self.title.input.cancel();
            self.title.painted = None;
        }
    }

    fn run_title(&mut self, cx: &mut impl InputHost, command: Command, x: f32) {
        let cmd = match command {
            Command::Activate(id) => TabCommand::Activate(id),
            Command::Close(id) => TabCommand::Close(id),
            Command::Reopen => TabCommand::Reopen,
            Command::New => TabCommand::New,
            Command::Duplicate(id) => TabCommand::Duplicate(id),
            Command::CloseRight(id) => TabCommand::CloseRight(id),
            Command::CloseOthers(id) => TabCommand::CloseOthers(id),
            Command::Reorder { tab, over } => {
                let Some(i) = self.window().tabs().iter().position(|t| t.id() == over) else {
                    return;
                };
                TabCommand::Reorder(tab, i)
            }
            Command::Overflow | Command::Context(_) => {
                self.open_title_menu(cx, command, x);
                return;
            }
        };
        self.tab_command(cx, cmd);
        self.reconcile_title(cx.size().0);
    }

    fn open_title_menu(&mut self, cx: &mut impl InputHost, command: Command, x: f32) {
        let reopen = self.window().can_reopen();
        let active = self.window().active_index();
        let (items, width, selected) = self.with_strip(cx.size().0, |s, _| {
            if let Command::Context(id) = command {
                let items = strip::MENU
                    .into_iter()
                    .map(|row| {
                        let (text, hint) = match row {
                            Row::Duplicate => ("Duplicate tab", ""),
                            Row::MoveToWindow => ("Move to new window", ""),
                            Row::Close => ("Close tab", "Ctrl+W"),
                            Row::CloseOthers => ("Close other tabs", ""),
                            Row::CloseRight => ("Close tabs to the right", ""),
                            Row::Reopen => ("Reopen closed tab", "Ctrl+Shift+T"),
                        };
                        let item = Item::new(Choice::Context(id, row), text)
                            .hint(hint)
                            .enabled(s.action(id, row, reopen).is_some());
                        if matches!(row, Row::Close | Row::Reopen) {
                            item.sep()
                        } else {
                            item
                        }
                    })
                    .map(Into::into)
                    .collect::<Vec<_>>();
                (items, 240., 0)
            } else {
                let mut items =
                    vec![Item::new(Choice::Heading, format!("{} tabs", s.all().len())).heading()];
                items.extend(
                    s.all()
                        .iter()
                        .map(|t| {
                            Item::new(Choice::Select(t.id), t.label).icon(
                                if t.icon == glyph::HOME {
                                    glyph::HOME
                                } else {
                                    glyph::FOLDER
                                },
                            )
                        })
                        .map(mdshared_ui::menu::MarkedItem::from),
                );
                (items, 260., active + 1)
            }
        });
        let mut menu = Menu::new_marked(items, x, self.skin.title_h, false)
            .with_look(self.skin.address_menu())
            .min_width(width)
            .max_width(width);
        menu.highlight(selected);
        self.title.discard_ime |= self.details.composing() || self.address.composing();
        cx.cancel_ime_composition();
        cx.clear_ime_focus();
        self.address.blur();
        cx.schedule_address(&self.address);
        self.pages.blur();
        self.sidebar.blur();
        self.details.blur();
        self.queued_visit = None;
        self.title.pointer = None;
        self.title.popup_painted = false;
        self.title.popup = Some(menu);
        #[cfg(feature = "a11y")]
        {
            self.title.serial += 1;
        }
        self.schedule_listing(cx);
        cx.request_redraw_all();
    }

    fn popup_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        let Some(menu) = &mut self.title.popup else {
            return false;
        };
        let mut close = false;
        let mut choice = None;
        match event {
            Event::PointerMove { x, y } => {
                if self.title.popup_painted {
                    menu.pointer(*x, *y);
                }
            }
            Event::Press { x, y, button, .. } => {
                self.title.held.push(*button);
                if *button == Button::Left && menu.contains(*x, *y) {
                    if !self.title.popup_painted {
                        cx.request_redraw_all();
                        return true;
                    }
                    menu.pointer(*x, *y);
                    choice = menu.chosen();
                }
                close = true;
            }
            Event::Wheel { dy, .. } => {
                if menu.scroll_by(-dy) {
                    self.title.popup_painted = false;
                    menu.pointer(-1., -1.);
                }
            }
            Event::Key(k) => match k.name {
                Some(KeyName::Up | KeyName::Down) => {
                    menu.step(k.name == Some(KeyName::Down));
                    if menu.scrolls() {
                        self.title.popup_painted = false;
                    }
                }
                Some(KeyName::Enter) if !k.repeat => choice = menu.chosen(),
                Some(KeyName::Escape) => close = true,
                _ => {}
            },
            #[cfg(feature = "a11y")]
            Event::Action(req) => {
                use accesskit::Action;
                let author = Title::author(self.title.serial);
                if req.action == Action::Collapse && req.target_node == a11y::id(&author) {
                    close = true;
                } else if matches!(
                    req.action,
                    Action::Focus | Action::Click | Action::ScrollIntoView
                ) && let Some(i) =
                    a11y::key_of(&author, menu.items.len(), req.target_node)
                    && menu.highlight(i)
                {
                    if req.action == Action::Click {
                        choice = menu.chosen();
                    } else if menu.scrolls() {
                        self.title.popup_painted = false;
                    }
                }
            }
            Event::PointerLeave
            | Event::Release { .. }
            | Event::MenuKey { .. }
            | Event::Text(_)
            | Event::Preedit(_)
            | Event::ImeEnabled
            | Event::ImeDisabled => {}
            _ => return false,
        }
        if close || choice.is_some() {
            self.title.popup = None;
        }
        if let Some(choice) = choice {
            let reopen = self.window().can_reopen();
            if let Some(cmd) = self.with_strip(cx.size().0, |s, _| match choice {
                Choice::Heading => None,
                Choice::Select(id) => s.select(id),
                Choice::Context(id, action) => s.action(id, action, reopen),
            }) {
                self.run_title(cx, cmd, 0.);
            }
        }
        cx.request_redraw_all();
        true
    }

    // Runs before keyboard shortcuts and any other pointer owner.
    pub(super) fn title_barrier(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        match *event {
            Event::Press { button, x, y, .. } => {
                self.title.held.retain(|b| *b != button);
                let w = cx.size().0;
                if self.post_first_frame_started
                    && !self.title.modal()
                    && self.history_menu.is_none()
                    && !self.address.modal_popup()
                    && self.skin.title_rect(w).contains(x, y)
                    && x >= self.skin.tabs_left
                    && x < self.skin.tabs_left + self.skin.title_max_w(w, chrome::NATIVE_FRAME)
                        - chrome::DRAG_MIN
                    && y >= self.skin.title_h - self.skin.tab_h
                    && !self.title_current(w)
                {
                    self.title.input.cancel();
                    self.title.held.push(button);
                    cx.request_redraw(self.skin.title_rect(w));
                    return true;
                }
            }
            Event::Release { button, .. } => {
                if let Some(i) = self.title.held.iter().position(|b| *b == button) {
                    self.title.held.swap_remove(i);
                    if !self.title.input.captured() {
                        return true;
                    }
                }
            }
            _ => {}
        }
        if matches!(event, Event::Resize { .. } | Event::Scale(_)) {
            self.title.painted = None;
            cx.request_redraw(self.skin.title_rect(cx.size().0));
        }
        if press::is_lost(event) || matches!(event, Event::Resize { .. } | Event::CloseRequested) {
            self.title.input.cancel();
            self.title.pointer = None;
            if self.title.popup.take().is_some() {
                self.details_disarmed = true;
                cx.request_redraw_all();
            }
        }
        if self.title.discard_ime {
            match event {
                Event::Preedit(_) => return true,
                Event::Text(_) | Event::ImeDisabled => {
                    self.title.discard_ime = false;
                    return true;
                }
                Event::ImeEnabled => self.title.discard_ime = false,
                _ => {}
            }
        }
        if self.title.input.captured() {
            let cancel = matches!(event, Event::Key(_) | Event::MenuKey { .. });
            #[cfg(feature = "a11y")]
            let cancel = cancel || matches!(event, Event::Action(_));
            if cancel {
                self.title.input.cancel();
                cx.request_redraw(self.skin.title_rect(cx.size().0));
                if matches!(event, Event::Key(k) if matches!(k.name, Some(KeyName::Escape | KeyName::Enter)))
                {
                    return true;
                }
            }
        }
        self.popup_input(cx, event)
    }

    pub(super) fn title_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        let w = cx.size().0;
        let row = self.skin.title_rect(w);
        let captured = self.title.input.captured();
        if !captured
            && (self.pressed.held().is_some()
                || self.sidebar.captures_pointer()
                || self.pages.captured()
                || self.details.captured()
                || self.address.dragging())
        {
            return matches!(*event, Event::Press { x,y,.. } if row.contains(x,y) && self.strip_hit(w,x,y));
        }
        if self.address.modal_popup() {
            return false;
        }
        match *event {
            Event::PointerMove { x, y } => {
                let at = row.contains(x, y).then_some((x, y));
                if captured || at != self.title.pointer {
                    self.title.pointer = at;
                    self.title.input.motion((x, y));
                    cx.request_redraw(row);
                }
                // Without capture other regions still need to clear hover.
                captured
            }
            Event::PointerLeave => {
                if self.title.pointer.take().is_some() {
                    cx.request_redraw(row);
                }
                captured
            }
            Event::Press {
                x, y, button: b, ..
            } if row.contains(x, y) && !captured => {
                let hit = self.with_strip(w, |s, input| {
                    if s.hit((x, y)).is_none() {
                        return false;
                    }
                    if let Some(b) = button(b) {
                        input.down(s, b, (x, y));
                    }
                    true
                });
                if hit {
                    self.title.held.push(b);
                    self.details.disarm_file_click();
                    self.title.pointer = Some((x, y));
                    cx.request_redraw(row);
                }
                hit
            }
            Event::Release { x, y, button: b } if captured => {
                self.title.pointer = row.contains(x, y).then_some((x, y));
                let command =
                    button(b).and_then(|b| self.with_strip(w, |s, input| input.up(s, b, (x, y))));
                if let Some(cmd) = command {
                    self.run_title(cx, cmd, x);
                }
                cx.request_redraw(row);
                true
            }
            Event::Press { button, .. } if captured => {
                self.title.held.push(button);
                true
            }
            Event::Wheel { .. } => captured || self.title.pointer.is_some(),
            #[cfg(feature = "a11y")]
            Event::Action(ref req) => self.title_action(cx, req),
            _ => false,
        }
    }
}
