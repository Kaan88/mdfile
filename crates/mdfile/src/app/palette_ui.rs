//! Command palette card (`mdshared_ui::palette::Palette`) and bar opener button.
//!
//! Commands carry permanent `CommandId` discriminants so reordering (e.g. Recent
//! entries) and filtering never shift AccessKit row IDs or chosen dispatch.
//! "Go to folder…" reuses the existing `AddressBar` editor (`begin_edit`).

use mdfile_core::listing::{Column, PanePhase};
use mdfile_core::session::View;
#[cfg(feature = "a11y")]
use mdshared_ui::a11y::{self, accesskit};
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::host::{Button, Event, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::palette::{Entry, Outcome, Palette};
use mdshared_ui::press;

use super::input_host::InputHost;
use super::tabs::TabCommand;
use super::{Control, MdfileApp};

const GROUP_RECENT: u8 = 0;
const GROUP_GO: u8 = 1;
const GROUP_TABS: u8 = 2;
const GROUP_VIEW: u8 = 3;
const RECENT_LIMIT: usize = 5;
#[cfg(feature = "a11y")]
const COMMAND_BUTTON_AUTHOR: &str = "CommandPaletteButton";

/// Permanent command identities passed as `palette::Entry::id`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CommandId {
    Back = 1,
    Forward = 2,
    Up = 3,
    Refresh = 4,
    GoToFolder = 5,
    NewTab = 10,
    DuplicateTab = 11,
    CloseTab = 12,
    CloseOtherTabs = 13,
    CloseTabsToRight = 14,
    ReopenClosedTab = 15,
    NextTab = 16,
    PreviousTab = 17,
    ViewDetails = 20,
    ViewGrid = 21,
    ToggleSidebar = 22,
    ToggleHidden = 23,
    SortByName = 24,
    SortByModified = 25,
    SortBySize = 27,
}

impl CommandId {
    const ALL: &'static [CommandId] = &[
        CommandId::Back,
        CommandId::Forward,
        CommandId::Up,
        CommandId::Refresh,
        CommandId::GoToFolder,
        CommandId::NewTab,
        CommandId::DuplicateTab,
        CommandId::CloseTab,
        CommandId::CloseOtherTabs,
        CommandId::CloseTabsToRight,
        CommandId::ReopenClosedTab,
        CommandId::NextTab,
        CommandId::PreviousTab,
        CommandId::ViewDetails,
        CommandId::ViewGrid,
        CommandId::ToggleSidebar,
        CommandId::ToggleHidden,
        CommandId::SortByName,
        CommandId::SortByModified,
        CommandId::SortBySize,
    ];

    pub(crate) fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(Self::Back),
            2 => Some(Self::Forward),
            3 => Some(Self::Up),
            4 => Some(Self::Refresh),
            5 => Some(Self::GoToFolder),
            10 => Some(Self::NewTab),
            11 => Some(Self::DuplicateTab),
            12 => Some(Self::CloseTab),
            13 => Some(Self::CloseOtherTabs),
            14 => Some(Self::CloseTabsToRight),
            15 => Some(Self::ReopenClosedTab),
            16 => Some(Self::NextTab),
            17 => Some(Self::PreviousTab),
            20 => Some(Self::ViewDetails),
            21 => Some(Self::ViewGrid),
            22 => Some(Self::ToggleSidebar),
            23 => Some(Self::ToggleHidden),
            24 => Some(Self::SortByName),
            25 => Some(Self::SortByModified),
            27 => Some(Self::SortBySize),
            _ => None,
        }
    }

    fn group(self) -> u8 {
        match self {
            Self::Back | Self::Forward | Self::Up | Self::Refresh | Self::GoToFolder => GROUP_GO,
            Self::NewTab
            | Self::DuplicateTab
            | Self::CloseTab
            | Self::CloseOtherTabs
            | Self::CloseTabsToRight
            | Self::ReopenClosedTab
            | Self::NextTab
            | Self::PreviousTab => GROUP_TABS,
            Self::ViewDetails
            | Self::ViewGrid
            | Self::ToggleSidebar
            | Self::ToggleHidden
            | Self::SortByName
            | Self::SortByModified
            | Self::SortBySize => GROUP_VIEW,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Back => "Back",
            Self::Forward => "Forward",
            Self::Up => "Up",
            Self::Refresh => "Refresh",
            Self::GoToFolder => "Go to folder…",
            Self::NewTab => "New tab",
            Self::DuplicateTab => "Duplicate tab",
            Self::CloseTab => "Close tab",
            Self::CloseOtherTabs => "Close other tabs",
            Self::CloseTabsToRight => "Close tabs to the right",
            Self::ReopenClosedTab => "Reopen closed tab",
            Self::NextTab => "Next tab",
            Self::PreviousTab => "Previous tab",
            Self::ViewDetails => "Details view",
            Self::ViewGrid => "Grid view",
            Self::ToggleSidebar => "Toggle sidebar",
            Self::ToggleHidden => "Show hidden items",
            Self::SortByName => "Sort by name",
            Self::SortByModified => "Sort by date modified",
            Self::SortBySize => "Sort by size",
        }
    }

    fn shortcut(self) -> &'static str {
        match self {
            Self::Back => "Alt+Left",
            Self::Forward => "Alt+Right",
            Self::Up => "Alt+Up",
            Self::Refresh => "F5",
            Self::GoToFolder => "Ctrl+L",
            Self::NewTab => "Ctrl+T",
            Self::CloseTab => "Ctrl+W",
            Self::ReopenClosedTab => "Ctrl+Shift+T",
            Self::NextTab => "Ctrl+Tab",
            Self::PreviousTab => "Ctrl+Shift+Tab",
            Self::ViewDetails => "Ctrl+Shift+1",
            Self::ViewGrid => "Ctrl+Shift+2",
            Self::ToggleSidebar => "Ctrl+B",
            Self::DuplicateTab
            | Self::CloseOtherTabs
            | Self::CloseTabsToRight
            | Self::ToggleHidden
            | Self::SortByName
            | Self::SortByModified
            | Self::SortBySize => "",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Back => glyph::BACK,
            Self::Forward => glyph::FORWARD,
            Self::Up => glyph::ARROW_UP,
            Self::Refresh => glyph::RELOAD,
            Self::GoToFolder => glyph::FOLDER_OPEN,
            Self::NewTab => glyph::PLUS,
            Self::DuplicateTab => glyph::TABS,
            Self::CloseTab => glyph::CLOSE,
            Self::CloseOtherTabs => glyph::CLOSE_OTHERS,
            Self::CloseTabsToRight => glyph::CLOSE_ALL,
            Self::ReopenClosedTab => glyph::UNDO,
            Self::NextTab => glyph::RIGHT,
            Self::PreviousTab => glyph::BACK,
            Self::ViewDetails => glyph::VIEW,
            Self::ViewGrid => glyph::GRID_VIEW,
            Self::ToggleSidebar => glyph::SIDEBAR,
            Self::ToggleHidden => glyph::FILTER,
            Self::SortByName | Self::SortByModified | Self::SortBySize => glyph::SORT,
        }
    }
}

pub(super) struct CommandPalette {
    palette: Palette,
    open: bool,
    painted: bool,
    ime_enabled: bool,
    preedit: bool,
    discard_ime: bool,
    // Presses started on the open palette or command button still own their
    // matching Release even after dismissal or cancellation.
    held: Vec<Button>,
    button_hover: bool,
    button_pressed: bool,
    button_painted: Option<f32>,
    window_size: (f32, f32),
    recent: Vec<CommandId>,
    #[cfg(feature = "a11y")]
    serial: u64,
}

impl Default for CommandPalette {
    fn default() -> Self {
        let mut palette = Palette::new();
        palette.set_placeholder("Type a command…");
        palette.set_undo(true);
        palette.set_groups(vec![
            (GROUP_RECENT, "Recent".into()),
            (GROUP_GO, "Go".into()),
            (GROUP_TABS, "Tabs".into()),
            (GROUP_VIEW, "View".into()),
        ]);
        palette.set_footer(Some("↑↓ move · Enter run · Esc close".into()));
        Self {
            palette,
            open: false,
            painted: false,
            ime_enabled: false,
            preedit: false,
            discard_ime: false,
            held: Vec::new(),
            button_hover: false,
            button_pressed: false,
            button_painted: None,
            window_size: (1280.0, 800.0),
            recent: Vec::new(),
            #[cfg(feature = "a11y")]
            serial: 0,
        }
    }
}

impl CommandPalette {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn busy(&self) -> bool {
        self.open || self.button_pressed
    }

    pub(super) fn set_window_size(&mut self, size: (f32, f32)) {
        self.window_size = size;
    }

    fn composing(&self) -> bool {
        self.ime_enabled || self.preedit
    }

    fn record_held(&mut self, button: Button) {
        self.held.retain(|b| *b != button);
        self.held.push(button);
    }

    fn take_held(&mut self, button: Button) -> bool {
        if let Some(i) = self.held.iter().position(|b| *b == button) {
            self.held.swap_remove(i);
            true
        } else {
            false
        }
    }

    fn record_recent(&mut self, id: CommandId) {
        self.recent.retain(|&seen| seen != id);
        self.recent.insert(0, id);
        self.recent.truncate(RECENT_LIMIT);
    }

    #[cfg(feature = "a11y")]
    fn author(&self) -> String {
        format!("CommandPalette-{}", self.serial)
    }

    #[cfg(test)]
    pub(crate) fn query(&self) -> &str {
        self.palette.query()
    }

    #[cfg(test)]
    pub(crate) fn listed_ids(&self) -> Vec<u32> {
        self.palette.listed_ids()
    }

    #[cfg(test)]
    pub(crate) fn selected_id(&self) -> Option<u32> {
        self.palette.selected_id()
    }

    #[cfg(test)]
    pub(crate) fn row_rect(&self, index: usize) -> Rect {
        self.palette.row_rect(index)
    }

    #[cfg(test)]
    pub(crate) fn card_rect(&self) -> Rect {
        self.palette.rect()
    }

    #[cfg(test)]
    pub(crate) fn field_rect(&self) -> Rect {
        self.palette.field_rect()
    }

    #[cfg(test)]
    pub(crate) fn is_painted(&self) -> bool {
        self.painted
    }

    #[cfg(test)]
    #[cfg(feature = "a11y")]
    pub(crate) fn current_author(&self) -> String {
        self.author()
    }
}

fn open_shortcut(event: &Event) -> bool {
    let Event::Key(k) = event else {
        return false;
    };
    if k.repeat {
        return false;
    }
    match k.name {
        Some(KeyName::F(1)) => k.mods.none(),
        Some(KeyName::Char('p' | 'P')) => {
            k.mods.ctrl && k.mods.shift && !k.mods.alt && !k.mods.control
        }
        _ => false,
    }
}

impl MdfileApp {
    pub(super) fn command_button_rect(&self, w: f32) -> Option<Rect> {
        let addr = self.skin.address_rect(w);
        let bw = self.skin.nav_width;
        let x = w - self.skin.nav_left - bw;
        if x < addr.right() + self.skin.nav_gap {
            return None;
        }
        Some(Rect::new(x, addr.y, bw, addr.h))
    }

    fn can_open_command_palette(&self) -> bool {
        self.post_first_frame_started
            && !self.commands.open
            && !self.commands.button_pressed
            && !self.title.busy()
            && self.history_menu.is_none()
            && !self.address.modal_popup()
            && !self.address.dragging()
            && self.pressed.held().is_none()
            && !self.sidebar.captures_pointer()
            && !self.details.captured()
            && !self.pages.captured()
    }

    fn folder_view_ready(&self) -> Result<(), &'static str> {
        if self.home() {
            return Err("no folder open");
        }
        let Some(pane) = &self.pane else {
            return Err("no folder open");
        };
        match pane.phase() {
            PanePhase::Ready { .. } => {
                if self.details.blocks_listing() {
                    Err("folder is loading")
                } else {
                    Ok(())
                }
            }
            PanePhase::Loading { .. } | PanePhase::Streaming { .. } => Err("folder is loading"),
            PanePhase::Failed(_) | PanePhase::Disconnected { .. } | PanePhase::Idle => {
                Err("folder unavailable")
            }
        }
    }

    fn command_availability(&self, id: CommandId) -> Result<(), &'static str> {
        match id {
            CommandId::Back => {
                if self.enabled(Control::Back) {
                    Ok(())
                } else if self.pane.is_none() {
                    Err("no folder open")
                } else {
                    Err("no previous folder")
                }
            }
            CommandId::Forward => {
                if self.enabled(Control::Forward) {
                    Ok(())
                } else if self.pane.is_none() {
                    Err("no folder open")
                } else {
                    Err("no next folder")
                }
            }
            CommandId::Up => {
                if self.enabled(Control::Up) {
                    Ok(())
                } else if self.pane.is_none() {
                    Err("no folder open")
                } else {
                    Err("already at root")
                }
            }
            CommandId::Refresh => {
                if self.enabled(Control::Refresh) {
                    Ok(())
                } else {
                    Err("no folder open")
                }
            }
            CommandId::GoToFolder
            | CommandId::NewTab
            | CommandId::DuplicateTab
            | CommandId::CloseTab
            | CommandId::ToggleSidebar => Ok(()),
            CommandId::CloseOtherTabs | CommandId::NextTab | CommandId::PreviousTab => {
                if self.window().tabs().len() > 1 {
                    Ok(())
                } else {
                    Err("only one tab open")
                }
            }
            CommandId::CloseTabsToRight => {
                let tabs = self.window().tabs();
                let active = self.window().active_tab().id();
                if tabs
                    .iter()
                    .position(|t| t.id() == active)
                    .is_some_and(|i| i + 1 < tabs.len())
                {
                    Ok(())
                } else {
                    Err("no tabs to the right")
                }
            }
            CommandId::ReopenClosedTab => {
                if self.window().can_reopen() {
                    Ok(())
                } else {
                    Err("no closed tab")
                }
            }
            CommandId::ViewDetails => {
                self.folder_view_ready()?;
                if self.details.view() == View::Details {
                    Err("already in Details view")
                } else {
                    Ok(())
                }
            }
            CommandId::ViewGrid => {
                self.folder_view_ready()?;
                if self.details.view() == View::Grid {
                    Err("already in Grid view")
                } else {
                    Ok(())
                }
            }
            CommandId::ToggleHidden
            | CommandId::SortByName
            | CommandId::SortByModified
            | CommandId::SortBySize => self.folder_view_ready(),
        }
    }

    fn command_entry(&self, id: CommandId, group: u8) -> Entry {
        let availability = self.command_availability(id);
        let enabled = availability.is_ok();
        let hint = match availability {
            Ok(()) => {
                if id == CommandId::ToggleHidden {
                    if self.pane.as_ref().is_some_and(|p| p.show_hidden()) {
                        "on"
                    } else {
                        "off"
                    }
                } else {
                    id.shortcut()
                }
            }
            Err(reason) => reason,
        };
        let mut entry = Entry::new(id as u32, id.label())
            .icon(id.icon())
            .group(group)
            .enabled(enabled);
        if !hint.is_empty() {
            entry = entry.hint(hint);
        }
        entry
    }

    fn build_command_entries(&self) -> Vec<Entry> {
        let mut entries = Vec::with_capacity(CommandId::ALL.len());
        let mut promoted = Vec::new();
        for &id in &self.commands.recent {
            if self.command_availability(id).is_ok() {
                entries.push(self.command_entry(id, GROUP_RECENT));
                promoted.push(id);
            }
        }
        for &id in CommandId::ALL {
            if !promoted.contains(&id) {
                entries.push(self.command_entry(id, id.group()));
            }
        }
        entries
    }

    fn schedule_command_field(&self, cx: &mut impl InputHost) {
        if self.commands.open
            && let Some(at) = self.commands.palette.text_deadline()
        {
            cx.timer_at("command-field", at);
        } else {
            cx.cancel_timer("command-field");
        }
    }

    pub(super) fn tick_command_field(&mut self, cx: &mut impl InputHost) {
        if !self.commands.open {
            cx.cancel_timer("command-field");
            return;
        }
        let now = cx.now();
        let moved = cx
            .gfx()
            .is_some_and(|gfx| self.commands.palette.tick_text(now, gfx));
        self.schedule_command_field(cx);
        if moved {
            cx.request_redraw_all();
        }
    }

    pub(super) fn open_command_palette(&mut self, cx: &mut impl InputHost) {
        if self.commands.open {
            return;
        }
        let composing = self.address.composing() || self.details.composing();
        cx.cancel_ime_composition();
        cx.clear_ime_focus();
        if composing {
            self.commands.discard_ime = true;
        }
        self.details_disarmed = true;
        self.details.disarm_file_click();
        self.details.blur();
        self.pages.cancel_pointer();
        self.sidebar.cancel_pointer();
        self.release_press(cx);
        self.address.suspend_for_palette();
        cx.schedule_address(&self.address);

        #[cfg(feature = "a11y")]
        {
            self.commands.serial = self.commands.serial.wrapping_add(1);
        }
        let entries = self.build_command_entries();
        let size = cx.size();
        self.commands.window_size = size;
        self.commands.palette.open("");
        self.commands.palette.set_entries(entries);
        self.commands
            .palette
            .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
        self.commands.open = true;
        self.commands.painted = false;
        self.commands.ime_enabled = false;
        self.commands.preedit = false;
        self.commands.button_pressed = false;
        self.commands.button_hover = false;
        self.schedule_command_field(cx);
        cx.request_redraw_all();
    }

    fn close_command_palette(&mut self, cx: &mut impl InputHost) {
        if !self.commands.open {
            return;
        }
        let composing = self.commands.composing();
        cx.cancel_ime_composition();
        cx.clear_ime_focus();
        if composing {
            self.commands.discard_ime = true;
        }
        self.commands.open = false;
        self.commands.painted = false;
        self.commands.ime_enabled = false;
        self.commands.preedit = false;
        self.commands.palette.set_preedit(None);
        self.commands.palette.cancel();
        self.details_disarmed = true;
        self.details.disarm_file_click();
        cx.cancel_timer("command-field");
        cx.set_cursor(Cursor::Default);
        cx.request_redraw_all();
    }

    fn execute_command(&mut self, cx: &mut impl InputHost, raw_id: u32) {
        let Some(id) = CommandId::from_u32(raw_id) else {
            return;
        };
        if self.command_availability(id).is_err() {
            let entries = self.build_command_entries();
            self.commands.palette.set_entries(entries);
            self.commands.painted = false;
            cx.request_redraw_all();
            return;
        }
        self.close_command_palette(cx);
        self.commands.record_recent(id);
        match id {
            CommandId::Back | CommandId::Forward | CommandId::Up | CommandId::Refresh => {
                let control = match id {
                    CommandId::Back => Control::Back,
                    CommandId::Forward => Control::Forward,
                    CommandId::Up => Control::Up,
                    CommandId::Refresh => Control::Refresh,
                    _ => unreachable!(),
                };
                self.address.blur();
                self.sidebar.blur();
                self.pages.blur();
                self.details.blur();
                cx.schedule_address(&self.address);
                self.control(cx, control);
            }
            CommandId::GoToFolder => {
                self.sidebar.blur();
                self.pages.blur();
                self.details.blur();
                self.queued_visit = None;
                let (_, action) = self.address.begin_edit(cx.now());
                if let Some(action) = action {
                    self.address_action(cx, action);
                }
                cx.schedule_address(&self.address);
                cx.request_redraw_all();
            }
            CommandId::NewTab => self.tab_command(cx, TabCommand::New),
            CommandId::DuplicateTab => {
                self.tab_command(cx, TabCommand::Duplicate(self.window().active_tab().id()));
            }
            CommandId::CloseTab => {
                self.tab_command(cx, TabCommand::Close(self.window().active_tab().id()));
            }
            CommandId::CloseOtherTabs => {
                self.tab_command(cx, TabCommand::CloseOthers(self.window().active_tab().id()));
            }
            CommandId::CloseTabsToRight => {
                self.tab_command(cx, TabCommand::CloseRight(self.window().active_tab().id()));
            }
            CommandId::ReopenClosedTab => self.tab_command(cx, TabCommand::Reopen),
            CommandId::NextTab => self.tab_command(cx, TabCommand::Next),
            CommandId::PreviousTab => self.tab_command(cx, TabCommand::Previous),
            CommandId::ViewDetails | CommandId::ViewGrid => {
                let view = if id == CommandId::ViewDetails {
                    View::Details
                } else {
                    View::Grid
                };
                self.address.blur();
                self.sidebar.blur();
                self.pages.blur();
                cx.schedule_address(&self.address);
                self.details.set_view(view);
                self.commit_tab(true);
                self.session
                    .capture(self.state.window(self.window_key).unwrap());
                self.schedule_details(cx);
                cx.request_redraw_all();
            }
            CommandId::ToggleSidebar => {
                let key = KeyPress {
                    name: Some(KeyName::Char('b')),
                    mods: Mods {
                        ctrl: true,
                        ..Mods::default()
                    },
                    repeat: false,
                    text: None,
                };
                if let Some(action) = self.sidebar.shortcut(&key) {
                    self.sidebar_action(cx, action);
                    self.layout_content(cx.size());
                    self.schedule_listing(cx);
                }
            }
            CommandId::ToggleHidden => {
                if let Some(pane) = &mut self.pane {
                    let next = !pane.show_hidden();
                    pane.set_show_hidden(next, cx.now());
                    self.schedule_listing(cx);
                    cx.request_redraw_all();
                }
            }
            CommandId::SortByName | CommandId::SortByModified | CommandId::SortBySize => {
                let column = match id {
                    CommandId::SortByName => Column::Name,
                    CommandId::SortByModified => Column::Modified,
                    CommandId::SortBySize => Column::Size,
                    _ => unreachable!(),
                };
                if let Some(pane) = &mut self.pane {
                    pane.toggle_sort(column, cx.now());
                    self.schedule_listing(cx);
                    cx.request_redraw_all();
                }
            }
        }
    }

    fn apply_palette_outcome(
        &mut self,
        cx: &mut impl InputHost,
        outcome: Outcome,
        scroll_before: f32,
    ) {
        match outcome {
            Outcome::Chosen(id) => self.execute_command(cx, id),
            Outcome::Closed => self.close_command_palette(cx),
            Outcome::QueryChanged => {
                self.commands.painted = false;
                let size = cx.size();
                self.commands
                    .palette
                    .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
                self.schedule_command_field(cx);
                cx.request_redraw_all();
            }
            Outcome::Redraw => {
                if (self.commands.palette.scroll() - scroll_before).abs() > f32::EPSILON {
                    self.commands.painted = false;
                }
                self.schedule_command_field(cx);
                cx.request_redraw_all();
            }
            Outcome::Submitted | Outcome::None | Outcome::Unused => {
                self.schedule_command_field(cx);
            }
        }
    }

    pub(super) fn command_palette_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if self.commands.discard_ime {
            match event {
                Event::Preedit(_) => return true,
                Event::Text(_) | Event::ImeDisabled => {
                    self.commands.discard_ime = false;
                    return true;
                }
                Event::ImeEnabled => {
                    self.commands.discard_ime = false;
                }
                _ => {}
            }
        }

        if self.commands.open {
            return self.open_palette_input(cx, event);
        }

        // Geometry / focus / capture loss while closed: drop armed button state
        // and invalidate button geometry before normal routing continues.
        if matches!(event, Event::Resize { .. } | Event::Scale(_)) {
            self.commands.button_painted = None;
            if self.commands.button_pressed {
                self.commands.button_pressed = false;
                cx.request_redraw_all();
            }
        }
        if press::is_lost(event) || matches!(event, Event::CloseRequested) {
            if let Event::PressLost { button } = *event {
                self.commands.take_held(button);
            }
            if self.commands.button_pressed || self.commands.button_hover {
                self.commands.button_pressed = false;
                if matches!(event, Event::Focus(false)) {
                    self.commands.button_hover = false;
                }
                cx.request_redraw_all();
            }
            return false;
        }

        // An active press on the command button owns motion/release until up,
        // and cancels on keyboard/a11y input.
        if self.commands.button_pressed {
            return self.held_command_button_input(cx, event);
        }

        // Consume trailing Release of any press that closed the palette or was
        // cancelled on the command button so it cannot leak underneath.
        match *event {
            Event::Release { button, .. } => {
                if self.commands.take_held(button) {
                    return true;
                }
            }
            Event::Press { button, .. } => {
                self.commands.held.retain(|b| *b != button);
            }
            Event::PointerMove { x, y } if self.commands.button_hover => {
                let rect = self.command_button_rect(cx.size().0);
                if !rect.is_some_and(|r| r.contains(x, y)) {
                    self.commands.button_hover = false;
                    if let Some(r) = rect {
                        cx.request_redraw(r);
                    }
                }
            }
            Event::PointerLeave if self.commands.button_hover => {
                self.commands.button_hover = false;
                if let Some(r) = self.command_button_rect(cx.size().0) {
                    cx.request_redraw(r);
                }
            }
            _ => {}
        }

        if open_shortcut(event) && cx.focused() && self.can_open_command_palette() {
            self.open_command_palette(cx);
            return true;
        }

        false
    }

    fn held_command_button_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        let w = cx.size().0;
        let rect = self.command_button_rect(w);
        match *event {
            Event::PointerMove { x, y } => {
                let over = rect.is_some_and(|r| r.contains(x, y));
                if over != self.commands.button_hover {
                    self.commands.button_hover = over;
                    if let Some(r) = rect {
                        cx.request_redraw(r);
                    }
                }
                true
            }
            Event::PointerLeave => {
                if self.commands.button_hover {
                    self.commands.button_hover = false;
                    if let Some(r) = rect {
                        cx.request_redraw(r);
                    }
                }
                true
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                self.commands.button_pressed = false;
                self.commands.take_held(Button::Left);
                let activate = self.commands.button_painted == Some(w)
                    && rect.is_some_and(|r| r.contains(x, y));
                if let Some(r) = rect {
                    cx.request_redraw(r);
                }
                if activate && self.can_open_command_palette() {
                    self.open_command_palette(cx);
                }
                true
            }
            Event::Release { button, .. } => {
                self.commands.take_held(button);
                true
            }
            Event::Press { button, .. } => {
                self.commands.record_held(button);
                cx.forget_click();
                true
            }
            Event::Key(_) | Event::Text(_) | Event::MenuKey { .. } => {
                self.commands.button_pressed = false;
                if let Some(r) = rect {
                    cx.request_redraw(r);
                }
                open_shortcut(event)
            }
            #[cfg(feature = "a11y")]
            Event::Action(_) => {
                self.commands.button_pressed = false;
                if let Some(r) = rect {
                    cx.request_redraw(r);
                }
                false
            }
            _ => false,
        }
    }

    fn open_palette_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        match event {
            Event::Focus(false) | Event::CloseRequested => {
                self.close_command_palette(cx);
                return false;
            }
            Event::Theme { .. } => return false,
            Event::Resize { .. } | Event::Scale(_) => {
                self.commands.painted = false;
                self.commands.button_painted = None;
                self.commands.palette.cancel();
                cx.cancel_timer("command-field");
                cx.request_redraw_all();
                return false;
            }
            Event::PressLost { button } => {
                self.commands.take_held(*button);
                if self.commands.palette.cancel() {
                    cx.request_redraw_all();
                }
                cx.cancel_timer("command-field");
                return false;
            }
            Event::Focus(true) => {
                cx.request_redraw_all();
                return true;
            }
            _ => {}
        }

        // Windows IME can send Enter before the first Preedit arrives.
        match event {
            Event::ImeEnabled if cfg!(windows) => {
                self.commands.ime_enabled = true;
                return true;
            }
            Event::ImeEnabled => return true,
            Event::Preedit(preedit) => {
                if self.commands.palette.edit_menu_open() && preedit.is_some() {
                    return true;
                }
                self.commands.preedit = preedit.is_some();
                if preedit.is_none() {
                    self.commands.ime_enabled = false;
                }
                if self.commands.palette.set_preedit(preedit.clone()) {
                    cx.request_redraw_all();
                }
                return true;
            }
            Event::ImeDisabled => {
                self.commands.ime_enabled = false;
                self.commands.preedit = false;
                if self.commands.palette.set_preedit(None) {
                    cx.request_redraw_all();
                }
                return true;
            }
            Event::Text(text) => {
                self.commands.ime_enabled = false;
                self.commands.preedit = false;
                let cleared = self.commands.palette.set_preedit(None);
                if !self.commands.palette.edit_menu_open()
                    && !text.is_empty()
                    && !text.chars().any(char::is_control)
                {
                    let scroll_before = self.commands.palette.scroll();
                    let outcome =
                        self.commands
                            .palette
                            .key(&KeyName::Space, Mods::default(), Some(text));
                    self.apply_palette_outcome(cx, outcome, scroll_before);
                } else if cleared {
                    cx.request_redraw_all();
                }
                return true;
            }
            _ => {}
        }

        let scroll_before = self.commands.palette.scroll();
        let now = cx.now();
        match event {
            Event::Key(k) => {
                if self.commands.composing()
                    && (k.name == Some(KeyName::Enter)
                        || (k.name == Some(KeyName::Tab) && !k.mods.shift))
                {
                    return true;
                }
                if k.repeat && matches!(k.name, Some(KeyName::Enter | KeyName::Escape)) {
                    return true;
                }
                if !self.commands.palette.edit_menu_open() && self.commands.palette.cancel() {
                    cx.request_redraw_all();
                }
                let outcome = match &k.name {
                    Some(name) => {
                        if let Some(gfx) = cx.gfx() {
                            self.commands.palette.key_with_menu(
                                name,
                                k.mods,
                                k.text.as_deref(),
                                gfx,
                            )
                        } else {
                            self.commands.palette.key(name, k.mods, k.text.as_deref())
                        }
                    }
                    None if !self.commands.palette.edit_menu_open() => {
                        match k
                            .text
                            .as_deref()
                            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                        {
                            Some(text) => self.commands.palette.key(
                                &KeyName::Space,
                                Mods::default(),
                                Some(text),
                            ),
                            None => Outcome::None,
                        }
                    }
                    None => Outcome::None,
                };
                self.apply_palette_outcome(cx, outcome, scroll_before);
            }
            Event::MenuKey { mods, repeat } => {
                if !*repeat && mods.none() && !self.commands.composing() {
                    let shift_f10 = Mods {
                        shift: true,
                        ..Mods::default()
                    };
                    if let Some(gfx) = cx.gfx() {
                        let outcome = self.commands.palette.key_with_menu(
                            &KeyName::F(10),
                            shift_f10,
                            None,
                            gfx,
                        );
                        self.apply_palette_outcome(cx, outcome, scroll_before);
                    }
                }
            }
            Event::Press {
                x,
                y,
                button,
                clicks,
            } => {
                self.commands.record_held(*button);
                cx.forget_click();
                if !self.commands.painted {
                    cx.request_redraw_all();
                    return true;
                }
                let mods = cx.mods();
                let clicks = (*clicks).min(u32::from(u8::MAX)) as u8;
                let outcome = match *button {
                    Button::Left => {
                        if let Some(gfx) = cx.gfx() {
                            self.commands
                                .palette
                                .pointer_press((*x, *y), mods, clicks, now, gfx)
                        } else {
                            #[allow(deprecated)]
                            self.commands.palette.press(*x, *y, mods, clicks)
                        }
                    }
                    Button::Right => {
                        if let Some(gfx) = cx.gfx() {
                            self.commands.palette.secondary_press((*x, *y), now, gfx)
                        } else if !self.commands.palette.contains(*x, *y) {
                            Outcome::Closed
                        } else {
                            self.commands.palette.cancel();
                            Outcome::None
                        }
                    }
                    _ => {
                        if !self.commands.palette.contains(*x, *y)
                            && !self.commands.palette.edit_menu_open()
                        {
                            Outcome::Closed
                        } else {
                            self.commands.palette.cancel();
                            Outcome::Redraw
                        }
                    }
                };
                self.apply_palette_outcome(cx, outcome, scroll_before);
            }
            Event::Release { x, y, button } => {
                if !self.commands.take_held(*button) {
                    // Stale release from a press that began before the palette
                    // opened: consume without activating any row.
                    return true;
                }
                if !self.commands.painted || *button != Button::Left {
                    return true;
                }
                let outcome = if let Some(gfx) = cx.gfx() {
                    self.commands.palette.pointer_release((*x, *y), now, gfx)
                } else {
                    self.commands.palette.release(*x, *y)
                };
                self.apply_palette_outcome(cx, outcome, scroll_before);
            }
            Event::PointerMove { x, y } => {
                if !self.commands.painted {
                    return true;
                }
                let moved = if let Some(gfx) = cx.gfx() {
                    self.commands.palette.pointer_motion((*x, *y), now, gfx)
                } else {
                    #[allow(deprecated)]
                    self.commands.palette.pointer_move(*x, *y)
                };
                cx.set_cursor(
                    self.commands
                        .palette
                        .cursor_at((*x, *y))
                        .unwrap_or(Cursor::Default),
                );
                self.schedule_command_field(cx);
                if moved {
                    cx.request_redraw_all();
                }
            }
            Event::PointerLeave => {
                cx.set_cursor(Cursor::Default);
            }
            Event::Wheel { dy, .. } => {
                if self.commands.palette.cancel() {
                    cx.request_redraw_all();
                }
                if self.commands.palette.wheel(-dy) {
                    self.commands.painted = false;
                    cx.request_redraw_all();
                }
            }
            #[cfg(feature = "a11y")]
            Event::Action(req) => {
                self.command_palette_action(cx, req);
            }
            _ => {}
        }
        true
    }

    #[cfg(feature = "a11y")]
    fn command_palette_action(&mut self, cx: &mut impl InputHost, req: &accesskit::ActionRequest) {
        use accesskit::{Action, ActionData};
        let author = self.commands.author();
        if req.target_node == a11y::id(&author) && req.action == Action::Collapse {
            self.close_command_palette(cx);
            return;
        }
        let query_id = a11y::id(&format!("{author}Query"));
        if req.target_node == query_id {
            match (&req.action, &req.data) {
                (Action::Focus, _) => cx.request_redraw_all(),
                (Action::SetValue, Some(ActionData::Value(text))) => {
                    self.commands.palette.cancel();
                    self.commands.ime_enabled = false;
                    self.commands.preedit = false;
                    self.commands.palette.set_preedit(None);
                    self.commands.palette.set_query(text);
                    self.commands.painted = false;
                    let size = cx.size();
                    self.commands
                        .palette
                        .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
                    self.schedule_command_field(cx);
                    cx.request_redraw_all();
                }
                _ => {}
            }
            return;
        }
        let Some(entry_id) = a11y::palette_entry(&author, &self.commands.palette, req.target_node)
        else {
            return;
        };
        let Some(index) = self
            .commands
            .palette
            .listed_ids()
            .into_iter()
            .position(|id| id == entry_id)
        else {
            return;
        };
        match req.action {
            Action::Focus | Action::ScrollIntoView => {
                self.commands.palette.cancel();
                if self.commands.palette.select(index) {
                    let size = cx.size();
                    self.commands
                        .palette
                        .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
                    self.commands.painted = false;
                    cx.request_redraw_all();
                }
            }
            Action::Click => {
                self.commands.palette.cancel();
                let scroll_before = self.commands.palette.scroll();
                if self.commands.palette.select(index) {
                    let outcome = self
                        .commands
                        .palette
                        .key(&KeyName::Enter, Mods::default(), None);
                    self.apply_palette_outcome(cx, outcome, scroll_before);
                }
            }
            _ => {}
        }
    }

    pub(super) fn command_button_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if self.commands.open
            || self.title.busy()
            || self.history_menu.is_some()
            || self.address.modal_popup()
            || self.address.dragging()
            || self.pressed.held().is_some()
            || self.sidebar.captures_pointer()
            || self.details.captured()
            || self.pages.captured()
        {
            return false;
        }
        let w = cx.size().0;
        let rect = self.command_button_rect(w);
        match event {
            Event::PointerMove { x, y } => {
                let over = rect.is_some_and(|r| r.contains(*x, *y));
                if over != self.commands.button_hover {
                    self.commands.button_hover = over;
                    if let Some(r) = rect {
                        cx.request_redraw(r);
                    }
                }
                false
            }
            Event::PointerLeave => {
                if self.commands.button_hover {
                    self.commands.button_hover = false;
                    if let Some(r) = rect {
                        cx.request_redraw(r);
                    }
                }
                false
            }
            Event::Press { x, y, button, .. } => {
                let Some(r) = rect else {
                    return false;
                };
                if !r.contains(*x, *y) {
                    return false;
                }
                self.commands.record_held(*button);
                cx.forget_click();
                self.details.disarm_file_click();
                if *button == Button::Left && self.commands.button_painted == Some(w) {
                    self.commands.button_pressed = true;
                    self.commands.button_hover = true;
                }
                cx.request_redraw(r);
                true
            }
            #[cfg(feature = "a11y")]
            Event::Action(req)
                if req.action == accesskit::Action::Click
                    && req.target_node == a11y::id(COMMAND_BUTTON_AUTHOR) =>
            {
                if rect.is_some() && self.can_open_command_palette() {
                    self.open_command_palette(cx);
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn draw_command_button(&mut self, p: &mut Painter, w: f32) {
        let Some(rect) = self.command_button_rect(w) else {
            self.commands.button_painted = None;
            return;
        };
        let skin = self.skin;
        let pal = &self.pal;
        if self.commands.button_hover || self.commands.button_pressed {
            p.rbox(
                rect,
                skin.radius,
                if self.commands.button_pressed {
                    pal.press
                } else {
                    pal.hover
                },
            );
        }
        let cy = ((skin.title_h + skin.bar_h * 0.5) * p.scale - 0.5).round() / p.scale;
        p.icon(glyph::MORE, skin.icon_size, rect.cx(), cy, pal.text);
        let clip = p.clip(skin.bar_rect(w));
        let (x0, y0, x1, y1) = p.dev_rect(rect);
        if clip.0 <= x0 && clip.1 <= y0 && clip.2 >= x1 && clip.3 >= y1 {
            self.commands.button_painted = Some(w);
        }
        p.restore(clip);
    }

    pub(super) fn draw_command_palette(
        &mut self,
        p: &mut Painter,
        size: (f32, f32),
        focused: bool,
    ) -> Option<Rect> {
        let window = Rect::new(0.0, 0.0, size.0, size.1);
        self.commands.window_size = size;
        let clip = p.clip(window);
        self.commands
            .palette
            .draw(p, &self.pal, window, self.skin.title_h, focused);
        let (x0, y0, x1, y1) = p.dev_rect(self.commands.palette.rect());
        if clip.0 <= x0 && clip.1 <= y0 && clip.2 >= x1 && clip.3 >= y1 {
            self.commands.painted = true;
        }
        p.restore(clip);
        (focused && !self.commands.palette.edit_menu_open())
            .then(|| self.commands.palette.field_rect())
    }

    #[cfg(feature = "a11y")]
    pub(super) fn layout_command_palette(&mut self, size: (f32, f32)) {
        self.commands.window_size = size;
        if self.commands.open {
            self.commands
                .palette
                .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
        }
    }

    #[cfg(feature = "a11y")]
    pub(super) fn command_palette_nodes(
        &self,
        tree: &mut a11y::Tree,
        title: &str,
        scale: f32,
    ) -> Option<accesskit::NodeId> {
        if !self.commands.open {
            return None;
        }
        let author = self.commands.author();
        let nodes = a11y::palette(tree, &self.commands.palette, "Command palette", &author);
        if let (Some(field), Some(active)) = (nodes.field, nodes.active)
            && let Some(node) = tree.get_mut(field)
        {
            node.set_active_descendant(active);
        }
        if let Some(popup) = tree.get_mut(nodes.popup) {
            popup.add_action(accesskit::Action::Collapse);
        }
        let root = tree.root();
        tree.add(root, a11y::window(title, scale, vec![nodes.popup]));
        tree.hide_behind(nodes.popup);
        Some(nodes.field.unwrap_or(nodes.popup))
    }

    #[cfg(feature = "a11y")]
    pub(super) fn command_button_node(
        &self,
        tree: &mut a11y::Tree,
        children: &mut Vec<accesskit::NodeId>,
    ) {
        let Some(rect) = self.command_button_rect(self.commands.window_size.0) else {
            return;
        };
        let id = a11y::id(COMMAND_BUTTON_AUTHOR);
        let mut node = a11y::button("Command palette", COMMAND_BUTTON_AUTHOR, rect, false);
        node.remove_action(accesskit::Action::Focus);
        tree.add(id, node);
        children.push(id);
    }
}
