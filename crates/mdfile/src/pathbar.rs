//! Window-local controller for the address field. One draft, menu or submitted address owns
//! the worker at a time. The pane supplies the base, and takes back a validated destination.
//! Drive classification is shared with the listing (mapped drives need task 10's volume feed).

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdfile_core::address::parse_address;
use mdfile_core::completion::{Destination, Lookup, Query, Reply};
use mdfile_core::location::{FolderPath, Location, PathRoot};
use mdfile_core::net::{NetServices, OpKind, OpSlot, SlotPoll};
use mdfile_win::shell_address::Alias;
use mdshared_ui::breadcrumb::{
    self, Completion, Event, ExtraRow, Layout, Outcome, PathBar, RequestId, Segment,
};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::host::{self, Button, Cx};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::{menu, theme::Palette, tokens::Sizes};

use crate::app::Msg;
use crate::skin::Skin;

#[cfg(test)]
mod tests;

pub enum Action {
    Navigate(Destination),
    Search(String),
    Explorer,
}

#[derive(Clone, Copy)]
enum Request {
    Complete(RequestId),
    Menu(RequestId),
    Submit,
}

type Bar = PathBar<usize, String>;
type Response = Outcome<usize, String>;
type Wake = Arc<dyn Fn() + Send + Sync>;

enum ShellReply {
    Submitted(io::Result<Option<String>>),
    Matches(RequestId, Vec<Completion>),
}

pub struct AddressBar {
    bar: Bar,
    layout: Layout,
    base: Location,
    pointer: (f32, f32),
    net: NetServices,
    wake: Option<Wake>,
    request: Option<Request>,
    debounce: Option<Instant>,
    lookup: Lookup,
    shell: OpSlot<ShellReply>,
}

fn env(name: &str) -> Option<String> {
    if name.contains(['\0', '=']) {
        return None;
    }
    std::env::var(name).ok()
}

// Repeated variables in a pasted draft must not amplify into unbounded path allocations.
fn bounded_env() -> impl Fn(&str) -> Option<String> {
    let remaining = std::cell::Cell::new(131_072usize);
    move |name| {
        let value = env(name)?;
        remaining.set(remaining.get().checked_sub(value.len())?);
        Some(value)
    }
}

fn shortcut(key: KeyName, m: Mods) -> bool {
    !m.shift
        && !m.control
        && matches!(
            (key, m.ctrl, m.alt),
            (KeyName::Char('l'), true, false)
                | (KeyName::Char('d'), false, true)
                | (KeyName::F(4), false, false)
        )
}

fn initial_folder() -> FolderPath {
    // No current_dir(), canonicalization or shell before the first present.
    let root = if cfg!(windows) {
        PathRoot::Drive('C')
    } else {
        PathRoot::Posix
    };
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env(var)
        .and_then(|s| parse_address(&s.replace('%', "%%"), None, &env).ok())
        .and_then(|l| l.as_folder().cloned())
        .unwrap_or_else(|| FolderPath::new(root, vec![]))
}

impl AddressBar {
    pub fn new(skin: Skin, net: NetServices) -> Self {
        let mut sizes = Sizes::DEFAULT;
        sizes.text = skin.font_size;
        sizes.radius = skin.radius;
        let bar = Bar::new()
            .with_sizes(sizes)
            .with_menu_look(skin.address_menu())
            .with_trailing_chevron(true);
        let layout = bar.layout_with(skin.address_rect(skin.window_default_w), |_, _, _| 0.0);
        let base = initial_folder();
        let mut address = Self {
            bar,
            layout,
            base: base.clone().into(),
            pointer: (-1.0, -1.0),
            net,
            wake: None,
            request: None,
            debounce: None,
            lookup: Lookup::default(),
            shell: OpSlot::new(),
        };
        address.show(base);
        address
    }

    pub fn start(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.wake = Some(Arc::new(wake));
    }

    pub fn base(&self) -> &Location {
        &self.base
    }

    pub fn show(&mut self, folder: FolderPath) {
        self.cancel_work();
        // Depth keys keep a long trail linear rather than cloning every ancestor path.
        let root = Segment::new(folder.root().display_string(), 0).with_icon(if folder.is_unc() {
            glyph::GLOBE
        } else {
            glyph::DRIVE
        });
        let segments = folder
            .segments()
            .iter()
            .enumerate()
            .map(|(i, s)| Segment::new(s, i + 1));
        self.bar
            .set_path(std::iter::once(root).chain(segments), folder.edit_text());
        self.bar.set_focused_item(None);
        self.base = folder.into();
    }

    fn segment(&self, depth: usize) -> Option<FolderPath> {
        let base = self.base.as_folder()?;
        Some(FolderPath::new(
            base.root().clone(),
            base.segments().get(..depth)?.to_vec(),
        ))
    }

    fn cancel_work(&mut self) {
        self.debounce = None;
        self.request = None;
        self.lookup.cancel();
        self.shell.cancel();
    }

    fn error(&mut self, message: &str) {
        self.bar.replace_completions(vec![]);
        self.bar.set_error(message);
        let text = self.bar.text().to_owned();
        self.bar.set_extra_row(Some(
            ExtraRow::new(format!("Search for ‘{text}’"))
                .with_icon(glyph::SEARCH)
                .with_value(text),
        ));
    }

    fn fail(&mut self, request: Request, message: &str) {
        match request {
            Request::Complete(id) => {
                self.bar.set_completions(id, vec![]);
            }
            Request::Menu(id) => {
                self.bar.set_menu_failed(&self.layout, id, message);
            }
            Request::Submit => self.error(message),
        }
    }

    fn launch(&mut self, request: Request, query: Query, now: Instant) {
        let Some(wake) = self.wake.clone() else {
            return;
        };
        match self.lookup.start(&self.net, query, now, move || wake()) {
            Ok(()) => self.request = Some(request),
            Err(e) => self.fail(request, &e.to_string()),
        }
    }

    fn complete(&mut self, now: Instant) {
        let Some(id) = self.bar.completion_request() else {
            return;
        };
        let text = self.bar.text().trim();
        if text.len() > 131_072 {
            return;
        }
        let lower = text.to_ascii_lowercase();
        if lower.starts_with("shell:") {
            self.start_shell(Request::Complete(id), now, move |cancel| {
                let mut items = Vec::new();
                for alias in Alias::ALL {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let label = alias.address();
                    if !label.to_ascii_lowercase().starts_with(&lower) {
                        continue;
                    }
                    let detail = if alias.virtual_folder() {
                        "opens in Explorer".to_owned()
                    } else {
                        alias
                            .resolve()
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| "Known folder".into())
                    };
                    items.push(
                        Completion::new(label)
                            .with_icon(glyph::FOLDER)
                            .with_detail(detail),
                    );
                }
                ShellReply::Matches(id, items)
            });
        } else if text.starts_with('%') && !text[1..].contains('%') {
            let items = [
                "%USERPROFILE%",
                "%APPDATA%",
                "%LOCALAPPDATA%",
                "%TEMP%",
                "%WINDIR%",
                "%PROGRAMFILES%",
            ]
            .into_iter()
            .filter(|name| name.to_ascii_lowercase().starts_with(&lower))
            .map(|name| {
                Completion::new(name)
                    .with_icon(glyph::FOLDER)
                    .with_detail("expands")
            })
            .collect();
            self.bar.set_completions(id, items);
        } else if let Some(query) = Query::complete(text, &self.base, &bounded_env()) {
            self.launch(Request::Complete(id), query, now);
        }
    }

    fn start_shell(
        &mut self,
        request: Request,
        now: Instant,
        work: impl FnOnce(&mdfile_core::net::CancelSignal) -> ShellReply + Send + 'static,
    ) {
        let Some(wake) = self.wake.clone() else {
            return;
        };
        // Known-folder lookup doesn't verify paths. Admit the resolved filesystem path
        // separately so redirected documents use the correct server and deadline.
        let local = FolderPath::new(PathRoot::Drive('C'), vec![]);
        let kind = if matches!(request, Request::Complete(_)) {
            OpKind::Completion
        } else {
            OpKind::Stat
        };
        match self.shell.start(
            &self.net,
            local.into(),
            kind,
            None,
            now,
            move || wake(),
            work,
        ) {
            Ok(_) => self.request = Some(request),
            Err(e) => self.fail(request, &e.to_string()),
        }
    }

    fn submit(&mut self, text: &str, now: Instant) {
        self.bar.set_extra_row(None);
        self.bar.replace_completions(vec![]);
        self.bar.clear_message();
        if text.len() > 131_072 {
            self.bar.set_error("Address too long");
        } else if let Some(alias) = Alias::parse(text) {
            self.start_shell(Request::Submit, now, move |_| {
                ShellReply::Submitted(alias.resolve())
            });
        } else if let Ok(location) = parse_address(text, Some(&self.base), &bounded_env())
            && let Some(path) = location.as_folder()
        {
            self.launch(Request::Submit, Query::Submit(path.clone()), now);
        } else {
            self.error("No such folder");
        }
    }

    fn handle(&mut self, response: Response, now: Instant) -> Option<Action> {
        if let Some(Request::Menu(id)) = self.request
            && self.bar.pending_menu_request() != Some(id)
        {
            self.cancel_work();
        }
        let event = response.event()?;
        self.cancel_work();
        match event {
            Event::TextChanged(_) => self.debounce = Some(now + Duration::from_millis(75)),
            Event::Submitted(text) => self.submit(&text, now),
            Event::ChevronOpened(depth, id) => {
                self.launch(
                    Request::Menu(id),
                    Query::siblings(self.segment(depth)?),
                    now,
                );
            }
            Event::SegmentActivated(depth) => {
                return Some(Action::Navigate(Destination {
                    folder: self.segment(depth)?,
                    select: None,
                }));
            }
            Event::MenuItemChosen(depth, name) => {
                let path = self.segment(depth)?;
                let folder = path.parent().unwrap_or(path).join_segment(name);
                return Some(Action::Navigate(Destination {
                    folder,
                    select: None,
                }));
            }
            Event::ExtraRowActivated(text) => {
                self.bar.end_edit();
                return Some(Action::Search(text));
            }
            _ => {}
        }
        None
    }

    fn receive(&mut self, request: Request, reply: io::Result<Reply>) -> Option<Action> {
        match (request, reply) {
            (Request::Submit, Ok(Reply::Navigate(dest))) => return Some(Action::Navigate(dest)),
            (Request::Menu(id), Ok(Reply::Children { names, .. })) => {
                let items = names
                    .into_iter()
                    .map(|s| menu::Item::new(s.clone(), s).icon(glyph::FOLDER))
                    .collect();
                self.bar.set_menu_items(&self.layout, id, items);
            }
            (Request::Complete(id), Ok(Reply::Children { folder, names })) => {
                let parent = folder.to_path_string();
                let items = names
                    .into_iter()
                    .take(12)
                    .map(|name| {
                        let path = folder.join_segment(&name);
                        Completion::new(name)
                            .with_icon(glyph::FOLDER)
                            .with_detail(&parent)
                            .with_value(format!(
                                "{}{}",
                                path.edit_text(),
                                folder.root().separator()
                            ))
                    })
                    .collect();
                self.bar.set_completions(id, items);
            }
            (_, Err(e)) => self.fail(
                request,
                match e.kind() {
                    io::ErrorKind::NotFound
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::NotADirectory => "No such folder",
                    io::ErrorKind::PermissionDenied => "Access denied",
                    io::ErrorKind::TimedOut => "Location timed out",
                    _ => "Location unavailable",
                },
            ),
            _ => {}
        }
        None
    }

    pub fn poll(&mut self, now: Instant) -> Option<Action> {
        if self.debounce.is_some_and(|at| now >= at) {
            self.debounce = None;
            self.complete(now);
        }
        if self.shell.is_pending() {
            let result = self.shell.poll(now);
            if matches!(result, SlotPoll::Pending) {
                return None;
            }
            let request = self.request.take()?;
            match result {
                SlotPoll::Ready(_, ShellReply::Matches(id, items)) => {
                    self.bar.set_completions(id, items);
                }
                SlotPoll::Ready(_, ShellReply::Submitted(Ok(Some(path)))) => {
                    self.submit(&path.replace('%', "%%"), now)
                }
                SlotPoll::Ready(_, ShellReply::Submitted(Ok(None))) => {
                    self.bar.end_edit();
                    return Some(Action::Explorer);
                }
                _ => self.fail(request, "Known folder unavailable"),
            }
        }
        let result = self.lookup.poll(now)?;
        let request = self.request.take()?;
        self.receive(request, result)
    }

    pub fn schedule(&self, cx: &mut Cx<'_, Msg>) {
        let next = [
            self.debounce,
            self.lookup.deadline(),
            self.shell.next_deadline(),
            self.bar.deadline(),
        ]
        .into_iter()
        .flatten()
        .min();
        if let Some(at) = next {
            cx.timer_at("address", at)
        } else {
            cx.cancel_timer("address");
        }
    }

    pub fn tick(&mut self, cx: &mut Cx<'_, Msg>) {
        let scale = cx.scale();
        let now = cx.now();
        if let Some(gfx) = cx.gfx() {
            let response = self.bar.tick(&self.layout, gfx, scale, now);
            self.handle(response, now);
        }
    }

    pub fn input(&mut self, cx: &mut Cx<'_, Msg>, event: &host::Event) -> (bool, Option<Action>) {
        use host::Event as E;
        let now = cx.now();
        let scale = cx.scale();
        let mods = cx.mods();
        let Some(gfx) = cx.gfx() else {
            return (false, None);
        };
        let bar = &mut self.bar;
        let layout = &self.layout;
        let active = bar.is_editing() || bar.is_popup_open() || bar.focused_item().is_some();
        let response = match event {
            E::Key(k) if k.name.clone().is_some_and(|name| shortcut(name, k.mods)) => {
                bar.begin_edit()
            }
            E::Key(k) if active => match &k.name {
                Some(name) => {
                    bar.edit_key(layout, gfx, scale, name, k.mods, k.text.as_deref(), true)
                }
                None if bar.is_editing() && !bar.field_input().menu_open() => {
                    bar.commit_text(k.text.as_deref().unwrap_or(""))
                }
                _ => Outcome::Unused,
            },
            E::MenuKey { mods, repeat } if active => {
                bar.edit_menu_key(layout, gfx, scale, *mods, *repeat)
            }
            E::Text(s) if bar.is_editing() && !bar.field_input().menu_open() => bar.commit_text(s),
            E::Preedit(p) if bar.is_editing() => bar.preedit(p.clone()),
            E::ImeDisabled if bar.is_editing() => bar.preedit(None),
            E::PointerMove { x, y } => {
                self.pointer = (*x, *y);
                let out = bar.edit_move(layout, gfx, scale, self.pointer, now);
                cx.set_cursor(bar.cursor_at(layout, *x, *y));
                out
            }
            E::PointerLeave => {
                self.pointer = (-1.0, -1.0);
                if bar.pointer_leave() {
                    cx.request_redraw_all();
                }
                return (false, None);
            }
            E::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => bar.edit_press(layout, gfx, scale, (*x, *y), mods, now),
            E::Press {
                x,
                y,
                button: Button::Right,
                ..
            } => bar.edit_secondary_press(layout, gfx, scale, (*x, *y), now),
            E::Release {
                x,
                y,
                button: Button::Left,
            } => bar.edit_release(layout, gfx, scale, (*x, *y), now),
            E::Wheel { dx, dy, .. } => bar.wheel(layout, self.pointer.0, self.pointer.1, *dx, *dy),
            #[cfg(feature = "a11y")]
            E::Action(req) => {
                use mdshared_ui::a11y::accesskit::{Action as A, ActionData};
                let Some(target) = bar.a11y_target(layout, "Address", req.target_node) else {
                    return (false, None);
                };
                match (&req.action, &req.data) {
                    (A::Click, _) => bar.activate_a11y(layout, target),
                    (A::SetValue, Some(ActionData::Value(s)))
                        if bar.is_editing() && target == breadcrumb::A11yTarget::Field =>
                    {
                        bar.set_field_text(s)
                    }
                    _ => Outcome::Unused,
                }
            }
            _ if mdshared_ui::press::is_lost(event) => {
                bar.cancel();
                if matches!(event, E::Focus(false)) {
                    bar.end_edit();
                    bar.set_focused_item(None);
                    self.cancel_work();
                }
                cx.request_redraw_all();
                return (false, None);
            }
            _ => return (false, None),
        };
        let cancelled = matches!(response.as_event(), Some(Event::Cancelled));
        if cancelled || (matches!(event, E::Press { .. }) && !response.taken()) {
            bar.set_focused_item(None);
        }
        let taken = response.taken() && !(cancelled && matches!(event, E::Press { .. }));
        if response.redraw() {
            cx.request_redraw_all();
        }
        let action = self.handle(response, now);
        self.schedule(cx);
        (taken, action)
    }

    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        skin: Skin,
        area: Rect,
        focused: bool,
    ) -> Option<Rect> {
        self.layout = self.bar.layout_mut(p, skin.address_rect(area.w));
        let layout = &self.layout;
        if let Some(r) = layout.message_rect() {
            p.fill(r, pal.popup);
        }
        let look = breadcrumb::DrawLook {
            focused,
            ..Default::default()
        };
        breadcrumb::draw_pathbar(p, pal, layout, &mut self.bar, look, true);
        if !self.bar.is_editing() {
            p.outline(layout.box_rect(), skin.radius, pal.line);
        } else if focused && self.bar.message().is_none() {
            p.outline(layout.box_rect().inset(1.0), skin.radius - 1.0, pal.accent);
        }
        let mut popup = *pal;
        if self.bar.is_completion_open() && self.bar.extra_row().is_none() {
            popup.muted = if pal.dark {
                skin.folder_dark
            } else {
                skin.folder_light
            };
        }
        breadcrumb::draw_pathbar_popup(p, &popup, layout, &mut self.bar, area);
        if self.bar.is_completion_open() && self.bar.extra_row().is_none() {
            self.draw_completion_details(p, &popup, skin, area);
        }
        (focused && self.bar.is_editing()).then(|| layout.text_rect())
    }

    /// L6 owns hit-testing and scrolling. Use the same Menu placement for the noninteractive
    /// footer and folder fills, only when the entire list fits below the field (mockup 09).
    fn draw_completion_details(&self, p: &mut Painter, pal: &Palette, skin: Skin, area: Rect) {
        let items = self.bar.completions();
        let look = skin.address_menu();
        let mut anchor = self.layout.field_rect();
        anchor.h += breadcrumb::MENU_GAP;
        let bottom =
            anchor.bottom() + look.pad * 2.0 + items.len() as f32 * look.row + skin.address_footer;
        if bottom + look.pad > area.bottom() {
            return;
        }
        let rows = items
            .iter()
            .map(|c| menu::Item::new((), &c.label).icon(c.icon).hint(&c.detail))
            .collect();
        let mut menu = menu::Menu::new(rows, 0.0, 0.0, false)
            .with_look(look)
            .min_width(anchor.w)
            .around(anchor);
        menu.place_in(p, area);
        let card = menu.rect();
        for (i, item) in items.iter().enumerate() {
            if item.icon == glyph::FOLDER {
                let row = menu.row_rect(i);
                let x = row.x + 18.0;
                let y = row.cy();
                p.rbox(Rect::new(x - 6.5, y - 3.5, 13.0, 8.5), 1.0, pal.muted);
                p.rbox(Rect::new(x - 6.5, y - 5.0, 5.0, 4.0), 1.0, pal.muted);
            }
        }
        let mut full = card;
        full.h += skin.address_footer;
        let y = card.bottom() - look.pad;
        let clip = p.clip(Rect::new(area.x, y, area.w, area.bottom() - y));
        p.shadow(full, look.radius, pal.dark);
        p.frame(full, look.radius, pal.popup, pal.popup_line);
        p.fill(
            Rect::new(
                card.x + look.inset * 2.0,
                y + 4.0,
                card.w - look.inset * 4.0,
                1.0,
            ),
            pal.popup_line,
        );
        let pad = look.inset + 10.0;
        p.text(
            Face::Ui,
            skin.font_size - 1.5,
            card.x + pad,
            y + 21.0,
            "Tab accepts · Enter goes there · Esc restores the breadcrumbs",
            pal.faint,
            card.w - 2.0 * pad,
        );
        p.restore(clip);
    }

    #[cfg(feature = "a11y")]
    pub fn nodes(&self, tree: &mut mdshared_ui::a11y::Tree) -> breadcrumb::PathBarNodes {
        self.bar.a11y(tree, &self.layout, "Address", "Address")
    }
}
