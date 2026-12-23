//! Window-local controller for the address field. One draft, menu or submitted address owns
//! the worker at a time. The pane supplies the base, and takes back a validated destination.
//! The shared classifier isolates unclassified drive letters until F4 discovery.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdfile_core::address::parse_address;
use mdfile_core::completion::{Destination, Lookup, Query, Reply};
use mdfile_core::listing::{
    CONNECTING_AFTER, LoadStage, PROGRESS_LINE_AFTER, is_timeout_or_unreachable_io,
};
use mdfile_core::location::{FolderPath, Location, PathRoot};
use mdfile_core::net::{NetServices, OpKind, OpSlot, SlotPoll};
use mdfile_win::shell_address::{Alias, resolve_file};
use mdshared_ui::breadcrumb::{
    self, Completion, Event, ExtraRow, Layout, Outcome, PathBar, RequestId, Segment,
};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::host::{self, Button, Cx};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::textfield::{ContextAction, MAX_PASTE_BYTES};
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

// Retained after delivery: a popup or Retry row still belongs to the same mapping.
#[derive(Default)]
enum Origin {
    #[default]
    None,
    Drive(char),
    Shell, // Redirected known folders have no proven root until resolution.
}

impl Origin {
    fn query(query: &Query) -> Self {
        let (Query::Children { folder, .. } | Query::Submit(folder)) = query;
        match folder.root() {
            PathRoot::Drive(c) => Self::Drive(*c),
            _ => Self::None,
        }
    }
}

type Bar = PathBar<usize, String>;
type Response = Outcome<usize, String>;
type Wake = Arc<dyn Fn() + Send + Sync>;
const MAX_ADDRESS: usize = 131_072;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prompt {
    Search,
    Cancel,
    Retry,
}

enum ShellReply {
    Submitted(io::Result<Option<String>>),
    Matches(RequestId, Vec<Completion>),
}

pub struct AddressBar {
    ime_enabled: bool,
    bar: Bar,
    layout: Layout,
    base: Location,
    pointer: (f32, f32),
    completion_card: Option<Rect>,
    net: NetServices,
    wake: Option<Wake>,
    request: Option<Request>,
    origin: Origin,
    pending: Option<(Instant, LoadStage)>,
    prompt: Option<Prompt>,
    debounce: Option<Instant>,
    lookup: Lookup,
    shell: OpSlot<ShellReply>,
    #[cfg(test)]
    pub(crate) virtual_preflight: Option<(
        std::sync::mpsc::Sender<Alias>,
        std::sync::mpsc::Receiver<()>,
    )>,
}

fn env(name: &str) -> Option<String> {
    if name.contains(['\0', '=']) {
        return None;
    }
    std::env::var(name).ok()
}

// Repeated variables in a pasted draft must not amplify into unbounded path allocations.
fn bounded_env() -> impl Fn(&str) -> Option<String> {
    let remaining = std::cell::Cell::new(MAX_ADDRESS);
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

/// The toolkit reads at most MAX_PASTE_BYTES for either paste route. Reserve the entire
/// allowance before dispatch; the application never needs to inspect the system clipboard.
fn insertion_room(bar: &Bar) -> usize {
    MAX_ADDRESS.saturating_sub(bar.text().len() - bar.field().selected_text().len())
}

fn oversized(bar: &Bar, event: &host::Event) -> bool {
    use host::Event as E;
    if !bar.is_editing() {
        return false;
    }
    let room = insertion_room(bar);
    match event {
        E::Key(k) if k.mods.ctrl && !k.mods.alt && k.name == Some(KeyName::Char('v')) => {
            room < MAX_PASTE_BYTES
        }
        E::Key(k) => k.text.as_deref().is_some_and(|s| {
            s.len() > room
                && !(k.name.is_some() && s.len() == 1 && s.as_bytes()[0].is_ascii_control())
        }),
        E::Text(s) => s.len() > room,
        E::Preedit(Some(pre)) => pre.text.len() > MAX_ADDRESS.saturating_sub(bar.text().len()),
        #[cfg(feature = "a11y")]
        E::Action(req) => {
            use mdshared_ui::a11y::accesskit::{Action, ActionData};
            req.action == Action::SetValue
                && matches!(&req.data,Some(ActionData::Value(s)) if s.len()>MAX_ADDRESS)
        }
        _ => false,
    }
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
        .filter(|s| s.len() <= MAX_ADDRESS / 2)
        .and_then(|s| parse_address(&s.replace('%', "%%"), None, &env).ok())
        .and_then(|l| l.as_folder().cloned())
        .unwrap_or_else(|| FolderPath::new(root, vec![]))
}

impl AddressBar {
    /// Called only for topology changes. Cancelling drops the slot's receiver,
    /// including a reply already sent before the host processes its wake.
    pub fn drives_changed(&mut self, changed: impl Fn(char) -> bool) {
        if self.debounce.is_some() {
            self.origin = Query::complete(self.bar.text(), &self.base, &bounded_env())
                .as_ref()
                .map(Origin::query)
                .unwrap_or_default();
        }
        let affected = match self.origin {
            Origin::Drive(c) => changed(c),
            Origin::Shell => true,
            Origin::None => {
                !self.bar.is_editing()
                    && matches!(self.base.as_folder().map(FolderPath::root),Some(PathRoot::Drive(c)) if changed(*c))
            }
        };
        if affected {
            self.cancel_work();
            self.bar.cancel();
            self.bar.replace_completions(vec![]);
            self.bar.set_extra_row(None);
            self.bar.clear_message();
        }
    }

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
            ime_enabled: false,
            bar,
            layout,
            base: base.clone().into(),
            pointer: (-1.0, -1.0),
            completion_card: None,
            net,
            wake: None,
            request: None,
            origin: Origin::None,
            pending: None,
            prompt: None,
            debounce: None,
            lookup: Lookup::default(),
            shell: OpSlot::new(),
            #[cfg(test)]
            virtual_preflight: None,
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

    pub fn show_home(&mut self) {
        self.blur();
        // Resolve relative input against the profile, never the previous tab.
        self.base = initial_folder().into();
        self.bar
            .set_path([Segment::new("Home", usize::MAX)], String::new());
    }

    pub fn composing(&self) -> bool {
        self.ime_enabled || self.bar.field().preedit().is_some()
    }

    pub fn show(&mut self, folder: FolderPath) {
        self.ime_enabled = false;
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
        // A path from another navigation source must also fit before L6 can copy it
        // into a draft. Never truncate a path into a different, actionable address.
        let mut edit = folder.edit_text();
        if edit.len() > MAX_ADDRESS {
            edit = String::new();
        }
        self.bar
            .set_path(std::iter::once(root).chain(segments), edit);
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

    pub fn blur(&mut self) {
        self.ime_enabled = false;
        self.bar.preedit(None);
        self.bar.cancel();
        self.bar.end_edit();
        self.bar.set_focused_item(None);
        self.cancel_work();
    }

    /// The command card temporarily holds focus. Retain the draft and breadcrumb focus,
    /// but retire address work so a reply cannot navigate behind the card.
    pub(crate) fn suspend_for_palette(&mut self) {
        self.ime_enabled = false;
        self.bar.preedit(None);
        self.bar.cancel();
        self.bar.close_popup();
        self.bar.set_extra_row(None);
        self.bar.clear_message();
        self.cancel_work();
    }

    pub(crate) fn begin_edit(&mut self, now: Instant) -> (bool, Option<Action>) {
        let response = self.bar.begin_edit();
        (response.redraw(), self.handle(response, now))
    }

    fn cancel_work(&mut self) {
        self.origin = Origin::None;
        self.pending = None;
        self.prompt = None;
        self.debounce = None;
        self.request = None;
        self.lookup.cancel();
        self.shell.cancel();
    }

    fn error(&mut self, message: &str) {
        self.prompt = Some(Prompt::Search);
        self.bar.replace_completions(vec![]);
        self.bar.set_error(message);
        let text = self.bar.text().to_owned();
        self.bar.set_extra_row(Some(
            ExtraRow::new(format!("Search for ‘{text}’"))
                .with_icon(glyph::SEARCH)
                .with_value(text),
        ));
    }

    pub fn search_unavailable(&mut self) {
        self.bar.set_extra_row(None);
        self.bar
            .set_message("Search is not available yet", breadcrumb::MessageTone::Info);
    }

    fn started(&mut self, request: Request, now: Instant) {
        self.request = Some(request);
        if matches!(request, Request::Submit) {
            self.pending = Some((now, LoadStage::Quiet));
        }
    }

    fn feedback_due(&self) -> Option<Instant> {
        let (start, stage) = self.pending?;
        Some(
            start
                + match stage {
                    LoadStage::Quiet => PROGRESS_LINE_AFTER,
                    LoadStage::ProgressLine => CONNECTING_AFTER,
                    LoadStage::Connecting => return None,
                },
        )
    }

    fn feedback(&mut self, now: Instant) {
        let Some((start, stage)) = self.pending.as_mut() else {
            return;
        };
        let elapsed = now.saturating_duration_since(*start);
        if elapsed >= CONNECTING_AFTER && *stage != LoadStage::Connecting {
            *stage = LoadStage::Connecting;
            self.prompt = Some(Prompt::Cancel);
            self.bar.set_message(
                format!("Connecting to {}… · Esc cancels", self.bar.text()),
                breadcrumb::MessageTone::Info,
            );
            self.bar.set_extra_row(Some(ExtraRow::new("Cancel")));
        } else if elapsed >= PROGRESS_LINE_AFTER && *stage == LoadStage::Quiet {
            *stage = LoadStage::ProgressLine;
        }
    }

    fn fail(&mut self, request: Request, message: &str) {
        match request {
            Request::Complete(id) => {
                self.bar.set_completions(id, vec![]);
            }
            Request::Menu(id) => {
                self.bar.set_menu_failed(&self.layout, id, message);
            }
            Request::Submit => {
                self.pending = None;
                self.prompt = Some(Prompt::Retry);
                self.bar.set_error(message);
                self.bar.set_extra_row(Some(ExtraRow::new("Retry")));
            }
        }
    }

    fn launch(&mut self, request: Request, query: Query, now: Instant) {
        self.origin = Origin::query(&query);
        let Some(wake) = self.wake.clone() else {
            return;
        };
        match self
            .lookup
            .start(&self.net, query, now, resolve_file, move || wake())
        {
            Ok(()) => self.started(request, now),
            Err(e) => self.fail(request, &e.to_string()),
        }
    }

    fn complete(&mut self, now: Instant) {
        let Some(id) = self.bar.completion_request() else {
            return;
        };
        let text = self.bar.text().trim();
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
        self.origin = Origin::Shell;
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
            Ok(_) => self.started(request, now),
            Err(e) => self.fail(request, &e.to_string()),
        }
    }

    /// Fallback for clicks before redirected known-folder paths have arrived.
    pub fn open_pin(&mut self, alias: Alias, now: Instant) {
        self.cancel_work();
        let text = alias.address();
        self.bar.begin_edit();
        self.bar.set_field_text(&text);
        self.submit(&text, now);
    }

    fn submit(&mut self, text: &str, now: Instant) -> Option<Action> {
        self.prompt = None;
        self.pending = None;
        self.bar.set_extra_row(None);
        self.bar.replace_completions(vec![]);
        self.bar.clear_message();
        if text.len() > MAX_ADDRESS {
            self.bar.set_error("Address too long");
        } else if let Some(alias) = Alias::parse(text) {
            let deadline = now + self.net.config().stat_deadline;
            #[cfg(test)]
            let pause = self.virtual_preflight.take();
            self.start_shell(Request::Submit, now, move |cancel| {
                #[cfg(test)]
                if pause.is_some() {
                    assert!(alias.virtual_folder());
                }
                if !alias.virtual_folder() {
                    return ShellReply::Submitted(alias.resolve());
                }
                #[cfg(not(test))]
                let result = alias.open_virtual(cancel, deadline);
                #[cfg(test)]
                let result = mdfile_win::shell_address::recover_with(
                    alias,
                    cancel,
                    deadline,
                    None,
                    |alias| {
                        let (tx, release) = pause.expect("virtual dispatch requires a fake");
                        tx.send(alias).unwrap();
                        release.recv_timeout(Duration::from_secs(5)).unwrap();
                        Ok(move || {
                            tx.send(alias).unwrap();
                            Ok(())
                        })
                    },
                );
                ShellReply::Submitted(result.map(|()| None))
            });
        } else if let Ok(location) = parse_address(text, Some(&self.base), &bounded_env())
            && let Some(path) = location.as_folder()
        {
            if path.edit_text().len() > MAX_ADDRESS {
                self.bar.set_error("Address too long");
            } else if (path.is_root() || text.trim().trim_matches('"').ends_with(['/', '\\']))
                && !matches!(path.root(), PathRoot::Drive(letter)
                    if !self.net.reachability().classifier().drive_known(*letter))
            {
                // During discovery keep the per-letter stat. A known mapped
                // drive enters the shared bounded listing lane directly.
                return Some(Action::Navigate(Destination {
                    folder: path.clone(),
                    select: None,
                }));
            } else {
                self.launch(Request::Submit, Query::Submit(path.clone()), now);
            }
        } else {
            self.error("No such folder");
        }
        None
    }

    fn handle(&mut self, response: Response, now: Instant) -> Option<Action> {
        if let Some(Request::Menu(id)) = self.request
            && self.bar.pending_menu_request() != Some(id)
        {
            self.cancel_work();
        }
        let event = response.event()?;
        if matches!(event, Event::Submitted(_)) && self.pending.is_some() {
            // A repeated Enter must not abandon and restart the same slow file probe.
            if self.prompt == Some(Prompt::Cancel) {
                self.bar.set_extra_row(Some(ExtraRow::new("Cancel")));
            }
            return None;
        }
        let prompt = self.prompt;
        self.cancel_work();
        match event {
            Event::TextChanged(_) => self.debounce = Some(now + Duration::from_millis(75)),
            Event::Submitted(text) => return self.submit(&text, now),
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
            Event::ExtraRowActivated(text) => match prompt {
                Some(Prompt::Cancel) => {
                    self.ime_enabled = false;
                    self.bar.end_edit();
                }
                Some(Prompt::Retry) => return self.submit(&text, now),
                Some(Prompt::Search) => return Some(Action::Search(text)),
                None => {}
            },
            _ => {}
        }
        None
    }

    fn receive(&mut self, request: Request, reply: io::Result<Reply>) -> Option<Action> {
        self.pending = None;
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
                    .filter_map(|name| {
                        let path = folder.join_segment(&name);
                        let value = format!("{}{}", path.edit_text(), folder.root().separator());
                        (value.len() <= MAX_ADDRESS).then(|| {
                            Completion::new(name)
                                .with_icon(glyph::FOLDER)
                                .with_detail(&parent)
                                .with_value(value)
                        })
                    })
                    .collect();
                self.bar.set_completions(id, items);
            }
            (_, Err(e)) if is_timeout_or_unreachable_io(&e) => {
                self.fail(request, &format!("Could not connect: {e}"))
            }
            (Request::Submit, Err(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::InvalidInput
                        | io::ErrorKind::NotADirectory
                ) =>
            {
                self.error("No such folder")
            }
            (_, Err(e)) => self.fail(request, &format!("Location unavailable: {e}")),
            _ => {}
        }
        None
    }

    pub fn poll(&mut self, now: Instant) -> Option<Action> {
        self.feedback(now);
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
                    return self.submit(&path.replace('%', "%%"), now);
                }
                SlotPoll::Ready(_, ShellReply::Submitted(Ok(None))) => {
                    self.ime_enabled = false;
                    self.pending = None;
                    self.prompt = None;
                    self.bar.end_edit();
                    return Some(Action::Explorer);
                }
                _ => self.fail(request, "Known folder unavailable"),
            }
        }
        let result = self.lookup.poll(now)?;
        self.finish_lookup(result)
    }

    fn finish_lookup(&mut self, result: io::Result<Reply>) -> Option<Action> {
        let request = self.request.take()?;
        self.receive(request, result)
    }

    pub fn schedule(&self, cx: &mut Cx<'_, Msg>) {
        let next = [
            self.debounce,
            self.feedback_due(),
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

    pub fn active(&self) -> bool {
        self.bar.is_editing() || self.bar.is_popup_open() || self.bar.focused_item().is_some()
    }

    pub fn permits_shortcut(&self, event: &host::Event) -> bool {
        !self.active()
            || (matches!(
                event,
                host::Event::Press {
                    button: host::Button::Back | host::Button::Forward,
                    ..
                }
            ) && !self.bar.field_input().is_dragging()
                && !self.bar.field_input().menu_open()
                && (!self.bar.is_popup_open() || self.bar.is_completion_open()))
    }

    pub fn focus_trail(&mut self) {
        self.bar
            .set_focused_item(Some(breadcrumb::FocusTarget::Segment(
                self.bar.segments().len().saturating_sub(1),
            )));
    }

    pub fn owns_tab(&self, reverse: bool) -> bool {
        // PathBar's own_edit_key takes only plain Tab. An extra row
        // (Retry, Cancel, Search) is not a completion suggestion.
        self.bar.is_editing()
            && (self.bar.field_input().menu_open()
                || (!reverse
                    && (self.ime_enabled
                        || self.bar.field().preedit().is_some()
                        || (self.bar.is_completion_open() && !self.bar.completions().is_empty()))))
    }

    #[cfg(feature = "a11y")]
    pub fn accepts_target(&self, node: mdshared_ui::a11y::accesskit::NodeId) -> bool {
        !self.modal_popup()
            || self
                .bar
                .a11y_target(&self.layout, "Address", node)
                .is_some()
    }

    pub fn modal_popup(&self) -> bool {
        self.bar.field_input().menu_open()
            || (self.bar.is_popup_open() && !self.bar.is_completion_open())
    }

    /// Whether the suggestions or the message, as last painted, are over this point.
    pub fn covers(&self, x: f32, y: f32) -> bool {
        self.layout.message_rect().is_some_and(|r| r.contains(x, y))
            || self.completion_card.is_some_and(|r| r.contains(x, y))
    }

    pub fn cursor_at(&self, x: f32, y: f32) -> mdshared_ui::cursor::Cursor {
        self.bar.cursor_at(&self.layout, x, y)
    }

    #[cfg(test)]
    pub(crate) fn card(&self) -> Option<Rect> {
        self.completion_card
    }

    pub fn dragging(&self) -> bool {
        self.bar.field_input().is_dragging()
    }

    pub fn input(&mut self, cx: &mut Cx<'_, Msg>, event: &host::Event) -> (bool, Option<Action>) {
        let now = cx.now();
        let scale = cx.scale();
        let mods = cx.mods();
        let Some(gfx) = cx.gfx() else {
            return (false, None);
        };
        let (taken, redraw, action) = self.route(gfx, scale, mods, event, now);
        if let host::Event::PointerMove { x, y } = event {
            cx.set_cursor(self.cursor_at(*x, *y));
        }
        if redraw {
            cx.request_redraw_all();
        }
        self.schedule(cx);
        (taken, action)
    }

    pub(crate) fn route(
        &mut self,
        gfx: &mut mdshared_ui::gfx::Gfx,
        scale: f32,
        mods: Mods,
        event: &host::Event,
        now: Instant,
    ) -> (bool, bool, Option<Action>) {
        use host::Event as E;
        // Windows can send the confirming key before the first preedit.
        match event {
            E::ImeEnabled if cfg!(windows) && self.bar.is_editing() => self.ime_enabled = true,
            E::ImeDisabled | E::Text(_) | E::Preedit(None) | E::Focus(false) => {
                self.ime_enabled = false
            }
            E::Key(k)
                if self.bar.is_editing()
                    && self.ime_enabled
                    && (k.name == Some(KeyName::Enter)
                        || (k.name == Some(KeyName::Tab) && !k.mods.shift)) =>
            {
                return (true, false, None);
            }
            E::Key(k) if k.name == Some(KeyName::Escape) => self.ime_enabled = false,
            _ => {}
        }
        #[cfg(feature = "a11y")]
        if let E::Action(req) = event
            && self
                .bar
                .a11y_target(&self.layout, "Address", req.target_node)
                .is_none()
        {
            return (false, false, None);
        }
        if oversized(&self.bar, event) {
            self.cancel_work();
            self.bar.preedit(None);
            self.bar.set_extra_row(None);
            self.bar.replace_completions(vec![]);
            self.bar.set_error("Address too long");
            return (true, true, None);
        }
        if matches!(event, E::Key(k) if k.name.clone().is_some_and(|name| shortcut(name, k.mods))) {
            let (redraw, action) = self.begin_edit(now);
            return (true, redraw, action);
        }
        let point = match event {
            E::Press { x, y, .. } | E::Release { x, y, .. } | E::PointerMove { x, y } => {
                Some((*x, *y))
            }
            E::Wheel { .. } => Some(self.pointer),
            _ => None,
        };
        // Hit the rectangles actually painted last frame, including padding
        // and the noninteractive footer, before handling dismissal.
        let overlay = point.is_some_and(|(x, y)| self.covers(x, y));
        let bar = &mut self.bar;
        let layout = &self.layout;
        if overlay && matches!(event,E::Press{button,..} if *button!=Button::Left) {
            return (true, false, None);
        }
        let active = bar.is_editing() || bar.is_popup_open() || bar.focused_item().is_some();
        let response = match event {
            E::Key(k) if active => match &k.name {
                Some(name) => {
                    bar.edit_key(layout, gfx, scale, name, k.mods, k.text.as_deref(), true)
                }
                None if bar.is_editing() && !bar.field_input().menu_open() => k
                    .text
                    .as_deref()
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .map_or(Outcome::Unused, |text| bar.commit_text(text)),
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
                bar.edit_move(layout, gfx, scale, self.pointer, now)
            }
            E::PointerLeave => {
                self.pointer = (-1.0, -1.0);
                return (false, bar.pointer_leave(), None);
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
                use breadcrumb::{A11yTarget as T, FocusTarget as F};
                use mdshared_ui::a11y::accesskit::{Action as A, ActionData};
                let Some(target) = bar.a11y_target(layout, "Address", req.target_node) else {
                    return (false, false, None);
                };
                match (&req.action, &req.data) {
                    (A::Focus, _) => {
                        let focus = match target {
                            T::Segment(i) => F::Segment(i),
                            T::Overflow => F::Overflow,
                            T::Field => return (true, true, None),
                            _ => return (false, false, None),
                        };
                        bar.close_popup();
                        bar.set_focused_item(Some(focus));
                        Outcome::Redraw
                    }
                    (A::Expand | A::Collapse, _) => {
                        let open = match target {
                            T::Chevron(i) => bar.open_chevron_index() == Some(i),
                            T::Overflow => bar.is_overflow_open(),
                            T::Field if req.action == A::Collapse => bar.is_completion_open(),
                            _ => return (false, false, None),
                        };
                        if open == (req.action == A::Expand) {
                            Outcome::Redraw
                        } else if open {
                            bar.close_popup();
                            Outcome::Redraw
                        } else {
                            bar.activate_a11y(layout, target)
                        }
                    }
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
                    bar.preedit(None);
                    bar.end_edit();
                    bar.set_focused_item(None);
                    self.cancel_work();
                }
                return (false, true, None);
            }
            _ => return (overlay, false, None),
        };
        // A menu can be invoked by right click, Shift+F10 or the hardware menu key.
        // Gate its actual Paste row before pointer, keyboard or accessibility activation.
        if bar.field_input().menu_open() && insertion_room(bar) < MAX_PASTE_BYTES {
            if let Some(menu) = bar.field_input_mut().menu_mut().and_then(|m| m.menu_mut(0)) {
                for row in &mut menu.items {
                    if row.id == ContextAction::Paste {
                        row.enabled = false;
                    }
                }
            } else {
                // Fail closed if a different toolkit menu (e.g. undo rows) is configured.
                bar.field_input_mut().close_menu();
            }
        }
        let cancelled = matches!(response.as_event(), Some(Event::Cancelled));
        if cancelled || !bar.is_editing() {
            self.ime_enabled = false;
        }
        if cancelled || (matches!(event, E::Press { .. }) && !response.taken()) {
            bar.set_focused_item(None);
        }
        let taken =
            overlay || (response.taken() && !(cancelled && matches!(event, E::Press { .. })));
        let redraw = response.redraw();
        let action = self.handle(response, now);
        (taken, redraw, action)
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
        if matches!(self.pending, Some((_, LoadStage::ProgressLine))) {
            let r = layout.box_rect();
            p.fill(Rect::new(r.x, r.bottom(), r.w, 2.0), pal.accent);
        }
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
        self.completion_card = self
            .bar
            .is_completion_open()
            .then(|| self.draw_completion_details(p, &popup, skin, area));
        (focused && self.bar.is_editing()).then(|| layout.text_rect())
    }

    /// L6 owns hit-testing and scrolling. Use the same Menu placement for the noninteractive
    /// footer and folder fills, only when the entire list fits below the field (mockup 09).
    fn draw_completion_details(
        &self,
        p: &mut Painter,
        pal: &Palette,
        skin: Skin,
        area: Rect,
    ) -> Rect {
        let items = self.bar.completions();
        let look = skin.address_menu();
        let mut anchor = self.layout.field_rect();
        anchor.y -= breadcrumb::MENU_GAP;
        anchor.h += 2. * breadcrumb::MENU_GAP + self.layout.message_rect().map_or(0., |r| r.h);
        let bottom =
            anchor.bottom() + look.pad * 2.0 + items.len() as f32 * look.row + skin.address_footer;
        let mut rows: Vec<_> = items
            .iter()
            .map(|c| menu::Item::new((), &c.label).icon(c.icon).hint(&c.detail))
            .collect();
        if let Some(extra) = self.bar.extra_row() {
            let mut item = menu::Item::new((), &extra.label)
                .icon(extra.icon)
                .hint(&extra.hint);
            if !rows.is_empty() {
                item = item.sep();
            }
            rows.push(item);
        }
        let mut menu = menu::Menu::new(rows, 0.0, 0.0, false)
            .with_look(look)
            .min_width(anchor.w)
            .around(anchor);
        // PathBar uses the toolkit's private Around::Clear. This field is
        // always in the top bar; the roomier side is below it, even at the
        // minimum window height. Give Below just that room so a tall menu
        // scrolls from the same anchor rather than covering the field.
        let top = anchor.bottom() - mdshared_ui::submenu::MARGIN;
        menu.place_in(
            p,
            Rect::new(area.x, top, area.w, (area.bottom() - top).max(0.)),
        );
        let card = menu.rect();
        if bottom + look.pad > area.bottom() || self.bar.extra_row().is_some() {
            return card;
        }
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
        full
    }

    #[cfg(feature = "a11y")]
    pub fn nodes(&self, tree: &mut mdshared_ui::a11y::Tree) -> breadcrumb::PathBarNodes {
        use mdshared_ui::a11y::{accesskit::Action, id};
        let nodes = self.bar.a11y(tree, &self.layout, "Address", "Address");
        // PathBar focuses a chevron's segment, not a separate chevron stop.
        for segment in self.layout.visible_segments() {
            if let Some(node) = tree.get_mut(id(&format!("AddressChevron{}", segment.index))) {
                node.remove_action(Action::Focus);
            }
        }
        if let Some(field) = tree.get_mut(id("AddressField")) {
            field.remove_action(Action::Expand);
        }
        // PathBar exports popup activation but no public setter for the
        // highlighted row. Do not advertise row operations we cannot honor.
        if let Some(popup) = nodes.popup
            && let Some(menu) = tree.get_mut(popup.popup)
        {
            for child in menu.children().to_vec() {
                if let Some(row) = tree.get_mut(child) {
                    row.remove_action(Action::Focus);
                    row.remove_action(Action::ScrollIntoView);
                }
            }
        }
        nodes
    }
}
