//! Command palette card (`mdshared_ui::palette::Palette`) and bar opener button.
//!
//! Commands carry permanent `CommandId` discriminants so reordering (e.g. Recent
//! entries) and filtering never shift AccessKit row IDs or chosen dispatch.
//! "Go to folder…" reuses the existing `AddressBar` editor (`begin_edit`).
//!
//! ## Scope & mockup 12 notes
//! - A standalone top-bar opener button stands in while no `⋯` overflow menu exists
//!   (mockup 12 places "Find a command…" inside `⋯`).
//! - The card has one mode. `Ctrl+P` go-to, the right-aligned "Commands" mode hint, and
//!   file, split-pane and queue commands come with their features. See `docs/M2-PALETTE.md`.
//! - Toggle state for "Show hidden items" is placed in the label (`: on`/`: off`), reserving
//!   the right-hand `Entry::hint` slot for shortcuts and disabled reasons.
//! - Toolkit `a11y::palette` (`mdshared_ui/src/palette_access.rs`) intentionally omits the
//!   query box's right-click / `Shift+F10` edit menu. While `edit_menu_open()` is true,
//!   `command_palette_nodes` shifts focus off `nodes.field` onto the dialog node and omits
//!   `active_descendant` so assistive technology is not told the query/results list owns keyboard input.

mod catalogue;
pub(crate) use catalogue::CommandId;
use catalogue::{Choice, GROUPS, Row, browse, search};

use mdfile_core::listing::{Generation, PanePhase};
use mdfile_core::location::{FolderPath, PathRoot};
use mdfile_core::session::View;
use mdfile_core::sidebar::DriveUpdate;
use mdfile_core::state::{PaneId, TabDescriptor};
#[cfg(feature = "a11y")]
use mdshared_ui::a11y::{self, accesskit};
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::host::{Button, Event, KeyPress};
use mdshared_ui::keys::{self, KeyName, Mods};
use mdshared_ui::palette::{Entry, Outcome, Palette};
use mdshared_ui::press;

use super::input_host::InputHost;
use super::tabs::TabCommand;
use super::{Control, MdfileApp, sidebar};

const RECENT_LIMIT: usize = 5;
#[cfg(feature = "a11y")]
const COMMAND_BUTTON_AUTHOR: &str = "CommandPaletteButton";

pub(super) struct CommandPalette {
    palette: Palette,
    open: bool,
    painted: bool,
    painted_size: Option<(f32, f32)>,
    ime_enabled: bool,
    preedit: bool,
    discard_ime: bool,
    // Presses started on the open palette or command button still own their
    // matching Release even after dismissal or cancellation.
    held: Vec<Button>,
    button_hover: bool,
    button_pressed: bool,
    button_painted: Option<(f32, Rect)>,
    window_size: (f32, f32),
    recent: Vec<Choice>,
    // Drive letters whose topology changed when opening or while open; blocks
    // implicit commands from reopening or navigating onto a replaced drive
    // before the user has seen the retired state.
    retired_while_open: Vec<char>,
    /// The rows as last listed.
    rows: Vec<Row>,
    /// The row the user asked for that cannot run now: the best match of what they typed, or
    /// the row the highlight had. Enter must not run the row the highlight landed on instead.
    displaced: Option<u32>,
    /// The words the rows are ranked by.
    searched: String,
    /// `displaced` and the highlight before the input being handled. The toolkit moves the
    /// highlight on every edit, also one that searches for the same words.
    before: (Option<u32>, Option<u32>),
    /// The key that closed the card or ended a press on its button. It does nothing more until
    /// it is pressed again.
    spent_key: Option<KeyName>,
    resume: Option<Resume>,
    /// The rows as they were when the card closed. Enter opens no file there until the user
    /// has touched them again.
    no_file: Option<(PaneId, Option<Generation>, u64)>,
    #[cfg(feature = "a11y")]
    serial: u64,
}

/// The pane as the card found it. If nothing changed when it closes, Enter works there as before.
struct Resume {
    rows: (PaneId, Option<Generation>, u64),
    armed: bool,
}

impl Default for CommandPalette {
    fn default() -> Self {
        let mut palette = Palette::new();
        palette.set_placeholder("Type a command…");
        palette.set_undo(true);
        palette.set_groups(GROUPS.map(|(g, name)| (g, name.into())).into());
        // The toolkit prints the Enter and Esc hints itself, at the right.
        palette.set_footer(Some("↑↓ to move".into()));
        Self {
            palette,
            open: false,
            painted: false,
            painted_size: None,
            ime_enabled: false,
            preedit: false,
            discard_ime: false,
            held: Vec::new(),
            button_hover: false,
            button_pressed: false,
            button_painted: None,
            window_size: (1280.0, 800.0),
            recent: Vec::new(),
            retired_while_open: Vec::new(),
            rows: Vec::new(),
            displaced: None,
            searched: String::new(),
            before: (None, None),
            spent_key: None,
            resume: None,
            no_file: None,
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

    #[cfg(feature = "a11y")]
    pub(super) fn window_size(&self) -> (f32, f32) {
        self.window_size
    }

    pub(super) fn set_window_size(&mut self, size: (f32, f32)) {
        self.window_size = size;
    }

    fn invalidate_paint(&mut self) {
        self.painted = false;
        self.painted_size = None;
    }

    fn painted_at(&self, size: (f32, f32)) -> bool {
        self.painted && self.painted_size == Some(size)
    }

    fn record_retired_drives(&mut self, update: &DriveUpdate) {
        for letter in 'A'..='Z' {
            if update.changed(letter) && !self.retired_while_open.contains(&letter) {
                self.retired_while_open.push(letter);
            }
        }
    }

    fn drive_retired(&self, letter: char) -> bool {
        self.retired_while_open
            .contains(&letter.to_ascii_uppercase())
    }

    fn composing(&self) -> bool {
        self.ime_enabled || self.preedit
    }

    /// The words typed. The space around and between them does not count.
    fn words(&self) -> String {
        let needle = self.palette.needle();
        needle.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Lists `rows` against the query. A changed query starts at its best match; otherwise the
    /// selection stays on its row.
    fn list(&mut self, rows: Vec<Row>, restart: bool) {
        let mut kept = self.displaced.or(self.palette.selected_id());
        self.searched = self.words();
        let needle = self.searched.as_str();
        let entries = if needle.is_empty() {
            browse(&rows, &self.recent)
        } else {
            search(&rows, needle)
        };
        if restart {
            self.palette.set_entries(Vec::new());
            // The toolkit starts at the first row that can run. After typing that is a worse
            // match than the one the user sees on top.
            kept = entries
                .first()
                .filter(|e| !needle.is_empty() && !e.enabled)
                .map(|e| e.id);
        }
        // Ranked here, so that synonyms count. The toolkit only ranks labels.
        self.palette.set_literal(!needle.is_empty());
        self.palette
            .set_message(entries.is_empty().then(|| "No matches".into()));
        self.palette.set_entries(entries);
        self.rows = rows;
        self.displaced = kept.filter(|&id| !self.select_id(id));
    }

    fn select_id(&mut self, id: u32) -> bool {
        let index = self.palette.listed_ids().iter().position(|&i| i == id);
        index.is_some_and(|i| self.palette.select(i))
    }

    fn note_highlight(&mut self) {
        self.before = (self.displaced, self.palette.selected_id());
    }

    /// After an edit of the query.
    fn relist(&mut self) {
        let rows = std::mem::take(&mut self.rows);
        let same = self.words() == self.searched;
        self.list(rows, !same);
        if same {
            // The same rows: the highlight, and what it stands for, stay as they were.
            let (displaced, selected) = self.before;
            self.displaced = displaced;
            if let Some(id) = selected {
                self.select_id(id);
            }
        }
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

    fn record_recent(&mut self, choice: Choice) {
        self.recent.retain(|&seen| seen != choice);
        self.recent.insert(0, choice);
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
    pub(crate) fn labels(&self) -> Vec<String> {
        self.rows.iter().map(|r| r.label.to_string()).collect()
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
    pub(crate) fn scroll(&self) -> f32 {
        self.palette.scroll()
    }

    #[cfg(test)]
    pub(crate) fn list_rect(&self) -> Rect {
        self.palette.list_rect()
    }

    #[cfg(test)]
    pub(crate) fn edit_menu_open(&self) -> bool {
        self.palette.edit_menu_open()
    }

    #[cfg(test)]
    pub(crate) fn edit_menu_bounds(&self) -> Option<Rect> {
        self.palette.edit_menu_bounds()
    }

    #[cfg(test)]
    pub(crate) fn button_is_pressed(&self) -> bool {
        self.button_pressed
    }

    #[cfg(test)]
    pub(crate) fn button_is_painted(&self) -> bool {
        self.button_painted.is_some()
    }

    #[cfg(test)]
    #[cfg(feature = "a11y")]
    pub(crate) fn current_author(&self) -> String {
        self.author()
    }
}

fn is_open_shortcut_key(event: &Event) -> bool {
    let Event::Key(k) = event else {
        return false;
    };
    match k.name {
        Some(KeyName::F(1)) => k.mods.none(),
        Some(KeyName::Char('p' | 'P')) => {
            k.mods.ctrl && k.mods.shift && !k.mods.alt && !k.mods.control
        }
        _ => false,
    }
}

fn fully_painted(p: &Painter, eff: (i32, i32, i32, i32), rect: Rect) -> bool {
    let (x0, y0, x1, y1) = p.dev_rect(rect);
    x0 < x1 && y0 < y1 && eff.0 <= x0 && eff.1 <= y0 && eff.2 >= x1 && eff.3 >= y1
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
            && self.commands.held.is_empty()
            && !self.title.busy()
            && self.history_menu.is_none()
            && !self.address.modal_popup()
            && !self.address.dragging()
            && self.pressed.held().is_none()
            && !self.sidebar.captures_pointer()
            && !self.details.captured()
            && !self.pages.captured()
    }

    fn folder_on_retired_drive(&self, folder: &FolderPath) -> bool {
        matches!(folder.root(), PathRoot::Drive(c) if self.commands.drive_retired(*c))
    }

    fn active_folder_on_retired_drive(&self) -> bool {
        if self.commands.retired_while_open.is_empty() {
            return false;
        }
        if self
            .address
            .base()
            .as_folder()
            .is_some_and(|f| self.folder_on_retired_drive(f))
        {
            return true;
        }
        if let Some(pane) = &self.pane {
            if pane
                .target_location()
                .and_then(|l| l.as_folder())
                .is_some_and(|f| self.folder_on_retired_drive(f))
            {
                return true;
            }
            if pane
                .content_location()
                .and_then(|l| l.as_folder())
                .is_some_and(|f| self.folder_on_retired_drive(f))
            {
                return true;
            }
        }
        if let Some(pane) = self.window().active_tab().active_pane()
            && let TabDescriptor::Folder(tab) = &pane.descriptor
            && self.folder_on_retired_drive(&tab.folder)
        {
            return true;
        }
        false
    }

    fn command_targets_retired_drive(&self, id: CommandId) -> bool {
        if self.commands.retired_while_open.is_empty() {
            return false;
        }
        match id {
            CommandId::Back => self
                .address
                .base()
                .as_folder()
                .and_then(|base| self.history.travel(Control::Back, base))
                .is_some_and(|(dest, _)| self.folder_on_retired_drive(&dest.folder)),
            CommandId::Forward => self
                .address
                .base()
                .as_folder()
                .and_then(|base| self.history.travel(Control::Forward, base))
                .is_some_and(|(dest, _)| self.folder_on_retired_drive(&dest.folder)),
            CommandId::Up
            | CommandId::Refresh
            | CommandId::DuplicateTab
            | CommandId::ViewDetails
            | CommandId::ViewGrid
            | CommandId::GridSmall
            | CommandId::GridMedium
            | CommandId::GridLarge
            | CommandId::GridHuge
            | CommandId::ViewTree
            | CommandId::SortNameAscending
            | CommandId::SortNameDescending
            | CommandId::SortNewest
            | CommandId::SortOldest
            | CommandId::SortLargest
            | CommandId::SortSmallest
            | CommandId::SelectAll
            | CommandId::SelectNone
            | CommandId::InvertSelection
            | CommandId::OpenInNewTab
            | CommandId::Cut
            | CommandId::Copy
            | CommandId::CopyPath
            | CommandId::CopyName => self.active_folder_on_retired_drive(),
            // WindowState does not expose the closed tab's drive letter directly, so
            // refuse reopening a closed tab while a drive change occurred in this session.
            CommandId::ReopenClosedTab => true,
            CommandId::NextTab | CommandId::PreviousTab => {
                let tabs = self.window().tabs();
                if tabs.len() <= 1 {
                    return false;
                }
                let idx = self.window().active_index();
                let target = if id == CommandId::NextTab {
                    (idx + 1) % tabs.len()
                } else {
                    (idx + tabs.len() - 1) % tabs.len()
                };
                tabs[target]
                    .active_pane()
                    .is_some_and(|pane| match &pane.descriptor {
                        TabDescriptor::Folder(tab) => self.folder_on_retired_drive(&tab.folder),
                        TabDescriptor::Home => false,
                    })
            }
            CommandId::GoToFolder
            | CommandId::NewTab
            | CommandId::CloseTab
            | CommandId::CloseOtherTabs
            | CommandId::CloseTabsToRight
            | CommandId::Split
            | CommandId::SwitchPane
            | CommandId::SwapPanes
            | CommandId::SameFolder
            | CommandId::DividerLeft
            | CommandId::DividerRight
            | CommandId::EvenSplit
            | CommandId::ToggleSidebar
            | CommandId::ToggleHidden
            | CommandId::ResetWidths => false,
        }
    }

    fn folder_view_ready(&self) -> Result<(), &'static str> {
        let Some(pane) = &self.pane else {
            return Err("no folder open");
        };
        match pane.phase() {
            PanePhase::Ready { .. } => {
                if self.details.blocks_listing() || pane.is_showing_previous() {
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

    /// Commands name no place on screen, so they do not wait for a paint as clicks do.
    pub(super) fn rows_ready(&self) -> Result<(), &'static str> {
        self.folder_view_ready()?;
        if self.pane.as_ref().is_some_and(|p| p.row_count() == 0) {
            Err("folder is empty")
        } else {
            Ok(())
        }
    }

    /// The folder Ctrl+Enter would open. Unseen rows cannot supply one.
    fn new_tab_folder(&self) -> Option<FolderPath> {
        if self.page_blocks_details() {
            return None;
        }
        self.details.background_folder(self.pane.as_ref()?)
    }

    pub(super) fn command_availability(&self, id: CommandId) -> Result<(), &'static str> {
        let base = match id {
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
                self.rows_ready()?;
                if self.details.view() == View::Details {
                    Err("already in Details view")
                } else {
                    Ok(())
                }
            }
            CommandId::ViewGrid => {
                self.rows_ready()?;
                if self.details.view() == View::Grid {
                    Err("already in Grid view")
                } else {
                    Ok(())
                }
            }
            CommandId::ViewTree => {
                self.rows_ready()?;
                if self.details.view() == View::Tree {
                    Err("already in Tree view")
                } else {
                    Ok(())
                }
            }
            CommandId::GridSmall
            | CommandId::GridMedium
            | CommandId::GridLarge
            | CommandId::GridHuge => {
                self.rows_ready()?;
                if self.details.view() == View::Grid
                    && id.grid_size() == Some(self.details.grid_size())
                {
                    Err("already this size")
                } else {
                    Ok(())
                }
            }
            CommandId::ResetWidths => {
                if self.pane.is_none() || self.details.grid_view() {
                    Err("no columns here")
                } else {
                    Ok(())
                }
            }
            CommandId::SelectAll | CommandId::InvertSelection => self.rows_ready(),
            CommandId::SelectNone => self.selection_ready(),
            CommandId::OpenInNewTab => {
                self.rows_ready()?;
                if self.new_tab_folder().is_some() {
                    Ok(())
                } else {
                    Err("select one folder")
                }
            }
            CommandId::Cut | CommandId::Copy | CommandId::CopyPath | CommandId::CopyName => {
                self.selection_ready()
            }
            CommandId::Split
            | CommandId::SwitchPane
            | CommandId::SwapPanes
            | CommandId::SameFolder
            | CommandId::DividerLeft
            | CommandId::DividerRight
            | CommandId::EvenSplit => self.split_available(id),
            // A setting of the window. A folder that is loading applies it once it is in.
            CommandId::ToggleHidden => Ok(()),
            CommandId::SortNameAscending
            | CommandId::SortNameDescending
            | CommandId::SortNewest
            | CommandId::SortOldest
            | CommandId::SortLargest
            | CommandId::SortSmallest => self.folder_view_ready(),
        };
        base?;
        if self.command_targets_retired_drive(id) {
            return Err("drive changed");
        }
        Ok(())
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

    pub(super) fn on_drives_changed_for_palette(
        &mut self,
        cx: &mut impl InputHost,
        update: &DriveUpdate,
    ) {
        if self.commands.open && update.topology_changed() {
            self.commands.record_retired_drives(update);
            self.refresh_open_command_palette(cx);
        }
    }

    pub(super) fn sync_open_command_palette(&mut self, cx: &mut impl InputHost) {
        if !self.commands.open {
            return;
        }
        if self.command_rows() != self.commands.rows {
            self.refresh_open_command_palette(cx);
        }
    }

    fn refresh_open_command_palette(&mut self, cx: &mut impl InputHost) {
        if !self.commands.open {
            return;
        }
        self.commands.palette.cancel();
        let rows = self.command_rows();
        self.commands.list(rows, false);
        let size = cx.size();
        self.commands.window_size = size;
        self.commands
            .palette
            .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
        self.commands.invalidate_paint();
        self.schedule_command_field(cx);
        cx.request_redraw_all();
    }

    pub(super) fn open_command_palette(
        &mut self,
        cx: &mut impl InputHost,
        drained: Option<DriveUpdate>,
    ) {
        if self.commands.open {
            return;
        }
        let drained = drained.or_else(|| {
            if self.post_first_frame_started {
                self.drain_drives(cx)
            } else {
                None
            }
        });
        let composing = self.address.composing() || self.details.composing();
        cx.cancel_ime_composition();
        cx.clear_ime_focus();
        if composing {
            self.commands.discard_ime = true;
        }
        self.commands.resume = Some(Resume {
            rows: self.rows_state(),
            armed: !self.details_disarmed && self.queued_visit.is_none(),
        });
        self.queued_visit = None;
        self.details_disarmed = true;
        self.details.disarm_file_click();
        self.details.blur();
        self.schedule_listing(cx);
        self.pages.cancel_pointer();
        self.sidebar.cancel_pointer();
        self.release_press(cx);
        self.address.suspend_for_palette();
        cx.schedule_address(&self.address);

        self.commands.retired_while_open.clear();
        if let Some(update) = drained.as_ref().filter(|u| u.topology_changed()) {
            self.commands.record_retired_drives(update);
        }

        #[cfg(feature = "a11y")]
        {
            self.commands.serial = self.commands.serial.wrapping_add(1);
        }
        self.hover = None;
        self.details.clear_hover();
        let size = cx.size();
        self.commands.window_size = size;
        self.commands.palette.open("");
        let rows = self.command_rows();
        self.commands.list(rows, true);
        self.commands
            .palette
            .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
        self.commands.open = true;
        self.commands.invalidate_paint();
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
        self.commands.invalidate_paint();
        self.commands.retired_while_open.clear();
        self.commands.rows.clear();
        self.commands.ime_enabled = false;
        self.commands.preedit = false;
        self.commands.palette.set_preedit(None);
        self.commands.palette.cancel();
        let rows = self.rows_state();
        self.details_disarmed = !self
            .commands
            .resume
            .take()
            .is_some_and(|r| r.armed && r.rows == rows);
        self.commands.no_file = Some(rows);
        self.details.disarm_file_click();
        cx.cancel_timer("command-field");
        cx.set_cursor(Cursor::Default);
        cx.request_redraw_all();
    }

    fn execute_command(&mut self, cx: &mut impl InputHost, raw_id: u32) {
        let listed = |rows: &[Row]| rows.iter().find(|r| r.choice.id() == raw_id).cloned();
        let Some(Row { choice, .. }) = listed(&self.commands.rows) else {
            return;
        };
        if self.post_first_frame_started {
            self.drain_drives(cx);
        }
        // Ask again at the moment of running: the listed reason can be out of date.
        if listed(&self.command_rows()).is_none_or(|row| row.blocked.is_some()) {
            self.refresh_open_command_palette(cx);
            return;
        }
        self.close_command_palette(cx);
        self.commands.record_recent(choice);
        match choice {
            Choice::Command(id) => self.run_command(cx, id),
            Choice::Place(place) => {
                self.leave_fields(cx);
                self.details.blur();
                self.schedule_listing(cx);
                self.sidebar_action(cx, sidebar::Action::Open(place));
            }
        }
        self.commands.no_file = Some(self.rows_state());
    }

    /// Changes when the pane, its read or the user's own input on the rows does.
    fn rows_state(&self) -> (PaneId, Option<Generation>, u64) {
        (
            self.window().active_tab().pane_id(),
            self.pane.as_ref().map(|p| p.generation()),
            self.details.input_revision(),
        )
    }

    /// Whether Enter still belongs to the card that just closed, as far as files go.
    pub(super) fn palette_holds_files(&self) -> bool {
        self.commands
            .no_file
            .is_some_and(|rows| rows == self.rows_state())
    }

    fn leave_fields(&mut self, cx: &mut impl InputHost) {
        self.address.blur();
        self.sidebar.blur();
        self.pages.blur();
        cx.schedule_address(&self.address);
    }

    /// What the user sees: the folder's own state, or the setting where no folder shows.
    fn hidden_shown(&self) -> bool {
        match &self.pane {
            Some(pane) if !matches!(pane.phase(), PanePhase::Idle | PanePhase::Failed(_)) => {
                pane.show_hidden()
            }
            _ => self.show_hidden,
        }
    }

    /// Hidden items are a setting of the window: every tab and every later folder follows.
    /// A folder that shows them only because the user went to a hidden item is turned off first.
    fn toggle_hidden(&mut self, cx: &mut impl InputHost) {
        let next = !self.hidden_shown();
        self.show_hidden = next;
        let now = cx.now();
        let mut follow = |app: &mut Self| {
            if let Some(pane) = &mut app.pane {
                pane.set_show_hidden(next, now);
            }
            app.history.forget_hidden(next);
            if app.hidden_reveal.take().is_some() {
                app.select_name = None;
            }
            app.select_parent_entry &= next;
            app.schedule_listing(cx);
        };
        follow(self);
        self.on_other(follow);
        self.hidden_changed_in_other_tabs(next);
        cx.request_redraw_all();
    }

    /// Runs a command that is available now.
    fn run_command(&mut self, cx: &mut impl InputHost, id: CommandId) {
        match id {
            CommandId::Back | CommandId::Forward | CommandId::Up | CommandId::Refresh => {
                let control = match id {
                    CommandId::Back => Control::Back,
                    CommandId::Forward => Control::Forward,
                    CommandId::Up => Control::Up,
                    CommandId::Refresh => Control::Refresh,
                    _ => unreachable!(),
                };
                self.leave_fields(cx);
                self.details.blur();
                self.schedule_listing(cx);
                self.control(cx, control);
            }
            CommandId::GoToFolder => {
                self.sidebar.blur();
                self.pages.blur();
                self.details.blur();
                self.queued_visit = None;
                self.schedule_listing(cx);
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
            CommandId::ViewDetails
            | CommandId::ViewGrid
            | CommandId::GridSmall
            | CommandId::GridMedium
            | CommandId::GridLarge
            | CommandId::GridHuge
            | CommandId::ViewTree => {
                self.leave_fields(cx);
                // As by its key: Enter works afterwards if it did before.
                let disarmed = self.details_disarmed;
                if let (Some(size), Some(pane)) = (id.grid_size(), &self.pane) {
                    self.details.set_grid_size(pane, size);
                }
                let view = match id {
                    CommandId::ViewDetails => View::Details,
                    CommandId::ViewTree => View::Tree,
                    _ => View::Grid,
                };
                self.select_view(cx, view);
                self.details_disarmed = disarmed;
                self.schedule_details(cx);
            }
            CommandId::ResetWidths => {
                self.details.reset_widths();
                self.layout_content(cx.size());
                cx.request_redraw_all();
            }
            CommandId::SelectAll | CommandId::SelectNone | CommandId::InvertSelection => {
                self.leave_fields(cx);
                match id {
                    CommandId::SelectAll => self.details.select_all(),
                    CommandId::SelectNone => self.details.select_none(),
                    _ => self.details.invert_selection(),
                }
                // A selection made by name counts as one made by hand.
                self.details_disarmed = false;
                self.schedule_details(cx);
                cx.request_redraw_all();
            }
            CommandId::OpenInNewTab => {
                if let Some(folder) = self.new_tab_folder() {
                    self.tab_command(cx, TabCommand::Background(folder));
                }
            }
            CommandId::Cut | CommandId::Copy | CommandId::CopyPath | CommandId::CopyName => {
                if let Some(take) = id.take() {
                    self.take_selection(cx, take);
                }
            }
            CommandId::Split
            | CommandId::SwitchPane
            | CommandId::SwapPanes
            | CommandId::SameFolder
            | CommandId::DividerLeft
            | CommandId::DividerRight
            | CommandId::EvenSplit => {
                self.leave_fields(cx);
                self.split_command(cx, id);
            }
            CommandId::ToggleSidebar => {
                self.address.blur();
                self.pages.blur();
                cx.schedule_address(&self.address);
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
                self.leave_fields(cx);
                self.toggle_hidden(cx);
            }
            CommandId::SortNameAscending
            | CommandId::SortNameDescending
            | CommandId::SortNewest
            | CommandId::SortOldest
            | CommandId::SortLargest
            | CommandId::SortSmallest => {
                self.leave_fields(cx);
                if let (Some(sort), Some(pane)) = (id.sort(), &mut self.pane) {
                    pane.set_sort(sort, cx.now());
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
        menu_before: bool,
    ) {
        match outcome {
            Outcome::Chosen(id) => self.execute_command(cx, id),
            Outcome::Closed => self.close_command_palette(cx),
            Outcome::QueryChanged => {
                self.commands.relist();
                self.commands.invalidate_paint();
                let size = cx.size();
                self.commands
                    .palette
                    .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
                self.schedule_command_field(cx);
                cx.request_redraw_all();
            }
            Outcome::Redraw => {
                if (self.commands.palette.scroll() - scroll_before).abs() > f32::EPSILON
                    || self.commands.palette.edit_menu_open() != menu_before
                {
                    self.commands.invalidate_paint();
                }
                self.schedule_command_field(cx);
                cx.request_redraw_all();
            }
            Outcome::Submitted | Outcome::None | Outcome::Unused => {
                if self.commands.palette.edit_menu_open() != menu_before {
                    self.commands.invalidate_paint();
                    cx.request_redraw_all();
                }
                self.schedule_command_field(cx);
            }
        }
    }

    /// Commands with a key of their own. They leave the focus where it is; a text field keeps
    /// its keys.
    pub(super) fn command_key(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if self.take_key(cx, event) || self.split_key(cx, event) {
            return true;
        }
        let Event::Key(k) = event else { return false };
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        if k.name != Some(KeyName::Char('h')) || k.mods != ctrl {
            return false;
        }
        if !k.repeat
            && cx.focused()
            && self.address.permits_shortcut(event)
            && !self.details.composing()
            && !self.details.captured()
            && !self.pages.captured()
            && self.pressed.held().is_none()
            && self.command_availability(CommandId::ToggleHidden).is_ok()
        {
            self.toggle_hidden(cx);
        }
        true
    }

    pub(super) fn command_palette_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if self.commands.discard_ime {
            match event {
                Event::Preedit(_) => return true,
                Event::Text(_) | Event::ImeDisabled => {
                    self.commands.discard_ime = false;
                    return true;
                }
                Event::ImeEnabled
                | Event::Focus(_)
                | Event::Key(_)
                | Event::Press { .. }
                | Event::MenuKey { .. } => {
                    // Clean OS cancel without an orphan Text/ImeDisabled: clear once a
                    // fresh focus transition, key, press, or new composition arrives so
                    // subsequent genuine text is preserved.
                    self.commands.discard_ime = false;
                }
                #[cfg(feature = "a11y")]
                Event::Action(_) => {
                    self.commands.discard_ime = false;
                }
                _ => {}
            }
        }

        // Wherever the focus went, the key that ended the card is not meant for it.
        if let Event::Key(k) = event
            && k.name.is_some()
            && k.name == self.commands.spent_key
        {
            if k.repeat {
                return true;
            }
            self.commands.spent_key = None;
        }

        if self.commands.open {
            let done = self.open_palette_input(cx, event);
            if !self.commands.open
                && let Event::Key(k) = event
            {
                self.commands.spent_key = k.name.clone();
            }
            return done;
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
            match *event {
                Event::PressLost { button } => {
                    self.commands.take_held(button);
                }
                Event::Focus(false) => self.commands.held.clear(),
                _ => {}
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

        // An active press on the command button owns pointer, wheel, keyboard,
        // and accessibility input until cancelled or released.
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

        if is_open_shortcut_key(event) {
            let repeat = matches!(event, Event::Key(k) if k.repeat);
            if !repeat && cx.focused() {
                let drained = if self.post_first_frame_started {
                    self.drain_drives(cx)
                } else {
                    None
                };
                if self.can_open_command_palette() {
                    self.open_command_palette(cx, drained);
                }
            }
            // Never let Ctrl+Shift+P or F1 fall through when unavailable or repeated.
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
            Event::Wheel { .. } => true,
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                self.commands.button_pressed = false;
                self.commands.take_held(Button::Left);
                let activate = rect.is_some_and(|r| {
                    self.commands.button_painted == Some((w, r)) && r.contains(x, y)
                });
                if let Some(r) = rect {
                    cx.request_redraw(r);
                }
                if activate {
                    let drained = if self.post_first_frame_started {
                        self.drain_drives(cx)
                    } else {
                        None
                    };
                    if self.can_open_command_palette() {
                        self.open_command_palette(cx, drained);
                    }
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
                // Cancel the held press without leaking Enter/Esc/text/MenuKey underneath;
                // Button::Left stays in `held` so its matching Release is still consumed.
                self.commands.button_pressed = false;
                if let Event::Key(k) = event {
                    self.commands.spent_key = k.name.clone();
                }
                if let Some(r) = rect {
                    cx.request_redraw(r);
                }
                true
            }
            #[cfg(feature = "a11y")]
            Event::Action(_) => {
                // Cancel the held press and consume the competing a11y action so it cannot
                // open the palette or act behind the held mouse button.
                self.commands.button_pressed = false;
                if let Some(r) = rect {
                    cx.request_redraw(r);
                }
                true
            }
            _ => false,
        }
    }

    fn open_palette_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        self.commands.note_highlight();
        match event {
            Event::Focus(false) | Event::CloseRequested => {
                self.close_command_palette(cx);
                if matches!(event, Event::Focus(false)) {
                    // The releases may go to another window.
                    self.commands.held.clear();
                }
                return false;
            }
            Event::Theme { .. } => return false,
            Event::Resize { .. } | Event::Scale(_) => {
                self.commands.invalidate_paint();
                self.commands.button_painted = None;
                self.commands.palette.cancel();
                cx.cancel_timer("command-field");
                cx.request_redraw_all();
                return false;
            }
            Event::PressLost { button } => {
                self.commands.take_held(*button);
                let menu = self.commands.palette.edit_menu_open();
                if self.commands.palette.cancel() {
                    // Letting go of a row moves nothing. A closed menu uncovers rows.
                    if menu {
                        self.commands.invalidate_paint();
                    }
                    cx.request_redraw_all();
                }
                cx.cancel_timer("command-field");
                return false;
            }
            // The folder underneath still wants to know, to reconnect a share.
            Event::Focus(true) => {
                cx.request_redraw_all();
                return false;
            }
            _ => {}
        }

        // Windows IME can send keys before the first Preedit arrives.
        match event {
            Event::ImeEnabled if cfg!(windows) => {
                if !self.commands.palette.edit_menu_open() {
                    self.commands.ime_enabled = true;
                }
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
                    let menu_before = self.commands.palette.edit_menu_open();
                    let outcome =
                        self.commands
                            .palette
                            .key(&KeyName::Space, Mods::default(), Some(text));
                    self.apply_palette_outcome(cx, outcome, scroll_before, menu_before);
                } else if cleared {
                    cx.request_redraw_all();
                }
                return true;
            }
            _ => {}
        }

        // Reconcile pending drive updates ahead of open-palette dispatch. If that moves the
        // highlight, this Enter was meant for the row it left.
        let seen = self.commands.palette.selected_id();
        if self.post_first_frame_started {
            self.drain_drives(cx);
        }
        self.commands.note_highlight();
        let selected_before = self.commands.palette.selected_id();
        let moved = selected_before != seen;

        let scroll_before = self.commands.palette.scroll();
        let menu_before = self.commands.palette.edit_menu_open();
        let now = cx.now();
        match event {
            Event::Key(k)
                if k.name == Some(KeyName::Enter)
                    && !menu_before
                    && !self.commands.composing()
                    && (self.commands.displaced.is_some() || moved || !k.mods.none()) =>
            {
                cx.request_redraw_all();
            }
            Event::Key(k) => {
                // During active IME composition, leave all keys (Enter, Tab, arrows,
                // Backspace/Delete, Home/End, Escape, chords) to the OS IME so nothing
                // mutates the query, moves selection, or closes under live preedit.
                if self.commands.composing() {
                    return true;
                }
                if k.repeat && matches!(k.name, Some(KeyName::Enter | KeyName::Escape)) {
                    return true;
                }
                if !self.commands.palette.edit_menu_open() && self.commands.palette.cancel() {
                    cx.request_redraw_all();
                }
                // The highlight is on a row nobody chose: the first step down stops there.
                if k.name == Some(KeyName::Down)
                    && k.mods.none()
                    && !menu_before
                    && selected_before.is_some()
                    && self.commands.displaced.take().is_some()
                {
                    cx.request_redraw_all();
                    return true;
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
                    None if !self.commands.palette.edit_menu_open() && keys::types_text(k.mods) => {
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
                // With one row left to choose, stepping to it doesn't move the highlight.
                let stepped = !menu_before
                    && matches!(
                        k.name,
                        Some(
                            KeyName::Up
                                | KeyName::Down
                                | KeyName::PageUp
                                | KeyName::PageDown
                                | KeyName::Home
                                | KeyName::End
                        )
                    )
                    && k.mods.none();
                if stepped || self.commands.palette.selected_id() != selected_before {
                    self.commands.displaced = None;
                }
                self.apply_palette_outcome(cx, outcome, scroll_before, menu_before);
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
                        self.apply_palette_outcome(cx, outcome, scroll_before, menu_before);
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
                if !self.commands.painted_at(cx.size()) {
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
                // A press on a row chooses it, wherever it ends.
                let palette = &self.commands.palette;
                if *button == Button::Left
                    && !menu_before
                    && palette.list_rect().contains(*x, *y)
                    && palette
                        .selected_index()
                        .is_some_and(|i| palette.row_rect(i).contains(*x, *y))
                {
                    self.commands.displaced = None;
                }
                self.apply_palette_outcome(cx, outcome, scroll_before, menu_before);
            }
            Event::Release { x, y, button } => {
                if !self.commands.take_held(*button) {
                    // Stale release from a press that began before the palette
                    // opened: consume without activating any row.
                    return true;
                }
                if *button != Button::Left {
                    return true;
                }
                if !self.commands.painted_at(cx.size()) {
                    // A press (e.g. scrollbar track click) may have invalidated paint
                    // before Release arrived: end capture cleanly without accepting any
                    // stale row so subsequent hover motion cannot keep dragging.
                    if self.commands.palette.cancel() {
                        cx.request_redraw_all();
                    }
                    self.schedule_command_field(cx);
                    return true;
                }
                let outcome = if let Some(gfx) = cx.gfx() {
                    self.commands.palette.pointer_release((*x, *y), now, gfx)
                } else {
                    self.commands.palette.release(*x, *y)
                };
                self.apply_palette_outcome(cx, outcome, scroll_before, menu_before);
            }
            Event::PointerMove { x, y } => {
                if !self.commands.painted_at(cx.size()) {
                    return true;
                }
                let moved = if let Some(gfx) = cx.gfx() {
                    self.commands.palette.pointer_motion((*x, *y), now, gfx)
                } else {
                    #[allow(deprecated)]
                    self.commands.palette.pointer_move(*x, *y)
                };
                if self.commands.palette.selected_id() != selected_before {
                    self.commands.displaced = None;
                }
                if (self.commands.palette.scroll() - scroll_before).abs() > f32::EPSILON {
                    self.commands.invalidate_paint();
                }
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
                    self.commands.invalidate_paint();
                    cx.request_redraw_all();
                }
                if self.commands.palette.wheel(-dy) {
                    self.commands.invalidate_paint();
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
                    let composing = self.commands.composing();
                    cx.cancel_ime_composition();
                    if composing {
                        self.commands.discard_ime = true;
                    }
                    self.commands.palette.cancel();
                    self.commands.ime_enabled = false;
                    self.commands.preedit = false;
                    self.commands.palette.set_preedit(None);
                    self.commands.palette.set_query(text);
                    self.commands.relist();
                    self.commands.invalidate_paint();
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
                let cancelled = self.commands.palette.cancel();
                if self.commands.palette.select(index) {
                    self.commands.displaced = None;
                    let size = cx.size();
                    self.commands
                        .palette
                        .layout(Rect::new(0.0, 0.0, size.0, size.1), self.skin.title_h);
                    self.commands.invalidate_paint();
                    self.schedule_command_field(cx);
                    cx.request_redraw_all();
                } else if cancelled {
                    self.commands.invalidate_paint();
                    self.schedule_command_field(cx);
                    cx.request_redraw_all();
                }
            }
            Action::Click => {
                let cancelled = self.commands.palette.cancel();
                let scroll_before = self.commands.palette.scroll();
                let menu_before = self.commands.palette.edit_menu_open();
                if self.commands.palette.select(index) {
                    self.commands.displaced = None;
                    let outcome = self
                        .commands
                        .palette
                        .key(&KeyName::Enter, Mods::default(), None);
                    self.apply_palette_outcome(cx, outcome, scroll_before, menu_before);
                    if cancelled && self.commands.open {
                        cx.request_redraw_all();
                    }
                } else if cancelled {
                    self.commands.invalidate_paint();
                    self.schedule_command_field(cx);
                    cx.request_redraw_all();
                }
            }
            _ => {}
        }
    }

    pub(super) fn command_button_input(&mut self, cx: &mut impl InputHost, event: &Event) -> bool {
        if !self.post_first_frame_started
            || self.commands.open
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
                if *button == Button::Left && self.commands.button_painted == Some((w, r)) {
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
                let drained = if self.post_first_frame_started {
                    self.drain_drives(cx)
                } else {
                    None
                };
                if rect.is_some() && self.can_open_command_palette() {
                    self.open_command_palette(cx, drained);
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
        let bar = skin.bar_rect(w);
        let clip = p.clip(bar);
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
        let (bx0, by0, bx1, by1) = p.dev_rect(bar);
        let eff = (
            clip.0.max(bx0),
            clip.1.max(by0),
            clip.2.min(bx1),
            clip.3.min(by1),
        );
        if fully_painted(p, eff, rect) {
            self.commands.button_painted = Some((w, rect));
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
        // The pane was painted just before the card, which can make its selection usable.
        let rows = self.command_rows();
        if rows != self.commands.rows {
            // The toolkit remembers a pressed row by its place in the list.
            self.commands.palette.cancel();
            self.commands.list(rows, false);
            self.commands.invalidate_paint();
        }
        let clip = p.clip(window);
        self.commands
            .palette
            .draw(p, &self.pal, window, self.skin.title_h, focused);
        let (wx0, wy0, wx1, wy1) = p.dev_rect(window);
        let eff = (
            clip.0.max(wx0),
            clip.1.max(wy0),
            clip.2.min(wx1),
            clip.3.min(wy1),
        );
        let card_ok = fully_painted(p, eff, self.commands.palette.rect());
        let menu_ok = if self.commands.palette.edit_menu_open() {
            self.commands
                .palette
                .edit_menu_bounds()
                .is_some_and(|menu| {
                    let x0 = menu.x.max(window.x);
                    let y0 = menu.y.max(window.y);
                    let x1 = menu.right().min(window.right());
                    let y1 = menu.bottom().min(window.bottom());
                    let visible = Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0));
                    let (mx0, my0, mx1, my1) = p.dev_rect(menu);
                    mx0 < mx1 && my0 < my1 && fully_painted(p, eff, visible)
                })
        } else {
            true
        };
        if card_ok && menu_ok {
            self.commands.painted = true;
            self.commands.painted_size = Some(size);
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

    /// Build the modal command-palette accessibility subtree.
    ///
    /// Toolkit `a11y::palette` (`mdshared_ui/src/palette_access.rs`) intentionally
    /// omits the query box's right-click / `Shift+F10` edit menu. While
    /// `edit_menu_open()` is true, omit `active_descendant` and move focus off
    /// `nodes.field` onto `nodes.popup` so screen readers do not see the field or
    /// results list as active while keyboard input is captured by the edit menu.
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
        let edit_menu_open = self.commands.palette.edit_menu_open();
        let nodes = a11y::palette(tree, &self.commands.palette, "Command palette", &author);
        if !edit_menu_open
            && let (Some(field), Some(active)) = (nodes.field, nodes.active)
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
        if edit_menu_open {
            Some(nodes.popup)
        } else {
            Some(nodes.field.unwrap_or(nodes.popup))
        }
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
