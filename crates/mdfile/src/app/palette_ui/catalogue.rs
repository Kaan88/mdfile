//! The palette's rows: what each command is called, the ordinary words that also find it,
//! whether it can run now, and the ranking against the query.

use super::*;
use crate::app::clip::Take;
use crate::gridview::Size;
use crate::sidebar::Target as Place;
use mdfile_core::clipboard::Effect;
use mdfile_core::listing::{Column, Sort};
use mdshared_app::fuzzy;
use std::borrow::Cow;

/// Permanent command identities passed as `palette::Entry::id`. 26 stays free for sorting by
/// type, 55 for Paste.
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
    SortNameAscending = 24,
    SortNewest = 25,
    SortLargest = 27,
    ResetWidths = 28,
    ViewTree = 29,
    GridSmall = 30,
    GridMedium = 31,
    GridLarge = 32,
    GridHuge = 33,
    SelectAll = 40,
    SelectNone = 41,
    InvertSelection = 42,
    OpenInNewTab = 50,
    Cut = 51,
    Copy = 52,
    CopyPath = 53,
    CopyName = 54,
    SortNameDescending = 60,
    SortOldest = 61,
    SortSmallest = 62,
    Split = 70,
    SwitchPane = 71,
    SwapPanes = 72,
    SameFolder = 73,
    DividerLeft = 74,
    DividerRight = 75,
    EvenSplit = 76,
}

/// The list order. Groups must stay together: the toolkit prints a header per run.
pub(super) const ALL: &[CommandId] = &[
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
    CommandId::Split,
    CommandId::SwitchPane,
    CommandId::SwapPanes,
    CommandId::SameFolder,
    CommandId::DividerLeft,
    CommandId::DividerRight,
    CommandId::EvenSplit,
    CommandId::ViewDetails,
    CommandId::ViewGrid,
    CommandId::GridSmall,
    CommandId::GridMedium,
    CommandId::GridLarge,
    CommandId::GridHuge,
    CommandId::ViewTree,
    CommandId::SortNameAscending,
    CommandId::SortNameDescending,
    CommandId::SortNewest,
    CommandId::SortOldest,
    CommandId::SortLargest,
    CommandId::SortSmallest,
    CommandId::ToggleHidden,
    CommandId::ToggleSidebar,
    CommandId::ResetWidths,
    CommandId::SelectAll,
    CommandId::SelectNone,
    CommandId::InvertSelection,
    CommandId::OpenInNewTab,
    CommandId::Cut,
    CommandId::Copy,
    CommandId::CopyPath,
    CommandId::CopyName,
];

pub(super) const GROUP_RECENT: u8 = 0;
const GROUP_GO: u8 = 1;
const GROUP_TABS: u8 = 2;
const GROUP_VIEW: u8 = 3;
const GROUP_SELECT: u8 = 4;
const GROUP_FILE: u8 = 5;
const GROUP_PLACES: u8 = 6;

pub(super) const GROUPS: [(u8, &str); 7] = [
    (GROUP_RECENT, "Recent"),
    (GROUP_GO, "Go"),
    (GROUP_TABS, "Tabs and panes"),
    (GROUP_VIEW, "View"),
    (GROUP_SELECT, "Select"),
    (GROUP_FILE, "File"),
    (GROUP_PLACES, "Places"),
];

impl CommandId {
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
            | Self::PreviousTab
            | Self::Split
            | Self::SwitchPane
            | Self::SwapPanes
            | Self::SameFolder
            | Self::DividerLeft
            | Self::DividerRight
            | Self::EvenSplit => GROUP_TABS,
            Self::ViewDetails
            | Self::ViewGrid
            | Self::GridSmall
            | Self::GridMedium
            | Self::GridLarge
            | Self::GridHuge
            | Self::ViewTree
            | Self::ToggleSidebar
            | Self::ToggleHidden
            | Self::SortNameAscending
            | Self::SortNameDescending
            | Self::SortNewest
            | Self::SortOldest
            | Self::SortLargest
            | Self::SortSmallest
            | Self::ResetWidths => GROUP_VIEW,
            Self::SelectAll | Self::SelectNone | Self::InvertSelection => GROUP_SELECT,
            Self::OpenInNewTab | Self::Cut | Self::Copy | Self::CopyPath | Self::CopyName => {
                GROUP_FILE
            }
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
            Self::Split => "Split",
            Self::SwitchPane => "Switch pane",
            Self::SwapPanes => "Swap panes",
            Self::SameFolder => "Same folder in other pane",
            Self::DividerLeft => "Move divider left",
            Self::DividerRight => "Move divider right",
            Self::EvenSplit => "Even split",
            Self::ViewDetails => "Details view",
            Self::ViewGrid => "Grid view",
            Self::ViewTree => "Tree view",
            Self::GridSmall => "Grid: small",
            Self::GridMedium => "Grid: medium",
            Self::GridLarge => "Grid: large",
            Self::GridHuge => "Grid: huge",
            Self::ToggleSidebar => "Toggle sidebar",
            Self::ToggleHidden => "Show hidden items",
            Self::SortNameAscending => "Sort by name, A to Z",
            Self::SortNameDescending => "Sort by name, Z to A",
            Self::SortNewest => "Sort by date, newest first",
            Self::SortOldest => "Sort by date, oldest first",
            Self::SortLargest => "Sort by size, largest first",
            Self::SortSmallest => "Sort by size, smallest first",
            Self::ResetWidths => "Reset column widths",
            Self::SelectAll => "Select all",
            Self::SelectNone => "Select none",
            Self::InvertSelection => "Invert selection",
            Self::OpenInNewTab => "Open in new tab",
            Self::Cut => "Cut",
            Self::Copy => "Copy",
            Self::CopyPath => "Copy path",
            Self::CopyName => "Copy name",
        }
    }

    /// Words people use for the same thing. A query finds these from the start of any word.
    fn words(self) -> &'static [&'static str] {
        match self {
            Self::Back => &["previous folder"],
            Self::Forward => &["next folder"],
            Self::Up => &["parent folder"],
            Self::Refresh => &["reload", "update"],
            Self::GoToFolder => &["address", "path", "location"],
            Self::DuplicateTab => &["copy tab", "clone"],
            Self::ReopenClosedTab => &["restore tab", "undo close"],
            Self::Split => &["unsplit", "two panes", "side by side", "dual pane"],
            Self::SwitchPane => &["other pane", "focus"],
            Self::SwapPanes => &["exchange panes"],
            Self::SameFolder => &["mirror", "sync panes"],
            Self::DividerLeft => &["resize panes", "narrower"],
            Self::DividerRight => &["resize panes", "wider"],
            Self::EvenSplit => &["reset divider", "equal panes"],
            Self::ViewDetails => &["list", "columns"],
            Self::ViewGrid => &["icons", "thumbnails", "tiles"],
            Self::ViewTree => &["expand folders", "nested", "outline"],
            Self::GridSmall => &["small icons"],
            Self::GridMedium => &["medium icons"],
            Self::GridLarge => &["large icons", "bigger"],
            Self::GridHuge => &["huge icons", "extra large"],
            Self::ToggleSidebar => &["hide sidebar", "show sidebar", "navigation pane"],
            Self::ToggleHidden => &["hide hidden files", "dotfiles", "invisible"],
            Self::SortNameAscending => &["order by name", "alphabetical"],
            Self::SortNameDescending => &["reverse alphabetical"],
            Self::SortNewest => &["order by date modified", "latest", "recent"],
            Self::SortOldest => &["earliest"],
            Self::SortLargest => &["order by size", "biggest"],
            Self::SortSmallest => &["tiniest"],
            Self::ResetWidths => &["default columns"],
            Self::SelectAll => &["mark everything"],
            Self::SelectNone => &["deselect", "clear selection"],
            Self::InvertSelection => &["reverse selection"],
            Self::OpenInNewTab => &["background tab"],
            Self::Cut => &["move files"],
            Self::Copy => &["clipboard", "duplicate files"],
            Self::CopyPath => &["copy as path", "full path"],
            Self::CopyName => &["file name"],
            _ => &[],
        }
    }

    pub(crate) fn shortcut(self) -> &'static str {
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
            Self::Split => "Ctrl+Shift+S",
            Self::DividerLeft => "Alt+Shift+Left",
            Self::DividerRight => "Alt+Shift+Right",
            Self::ViewDetails => "Ctrl+Shift+1",
            Self::ViewGrid => "Ctrl+Shift+2",
            Self::ViewTree => "Ctrl+Shift+3",
            Self::ToggleSidebar => "Ctrl+B",
            Self::ToggleHidden => "Ctrl+H",
            Self::SelectAll => "Ctrl+A",
            Self::OpenInNewTab => "Ctrl+Enter",
            Self::Cut => "Ctrl+X",
            Self::Copy => "Ctrl+C",
            Self::CopyPath => "Ctrl+Shift+C",
            _ => "",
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
            Self::Split
            | Self::SwitchPane
            | Self::SwapPanes
            | Self::SameFolder
            | Self::DividerLeft
            | Self::DividerRight
            | Self::EvenSplit => glyph::SPLIT,
            Self::ViewDetails => glyph::OUTLINE,
            Self::ViewGrid
            | Self::GridSmall
            | Self::GridMedium
            | Self::GridLarge
            | Self::GridHuge => glyph::GRID_VIEW,
            Self::ViewTree => glyph::TREE_VIEW,
            Self::ToggleSidebar => glyph::SIDEBAR,
            Self::ToggleHidden => glyph::FILTER,
            Self::SortNameAscending
            | Self::SortNameDescending
            | Self::SortNewest
            | Self::SortOldest
            | Self::SortLargest
            | Self::SortSmallest => glyph::SORT,
            Self::ResetWidths => glyph::TABLE,
            Self::SelectAll | Self::SelectNone | Self::InvertSelection => glyph::SELECT_ALL,
            Self::OpenInNewTab => glyph::OPEN,
            Self::Cut => glyph::CUT,
            Self::Copy | Self::CopyPath | Self::CopyName => glyph::COPY,
        }
    }

    /// The order a sort command gives, whatever the order was before.
    pub(super) fn sort(self) -> Option<Sort> {
        let (column, descending) = match self {
            Self::SortNameAscending => (Column::Name, false),
            Self::SortNameDescending => (Column::Name, true),
            Self::SortNewest => (Column::Modified, true),
            Self::SortOldest => (Column::Modified, false),
            Self::SortLargest => (Column::Size, true),
            Self::SortSmallest => (Column::Size, false),
            _ => return None,
        };
        Some(Sort { column, descending })
    }

    pub(super) fn take(self) -> Option<Take> {
        match self {
            Self::Cut => Some(Take::Files(Effect::Move)),
            Self::Copy => Some(Take::Files(Effect::Copy)),
            Self::CopyPath => Some(Take::Paths),
            Self::CopyName => Some(Take::Names),
            _ => None,
        }
    }

    pub(super) fn grid_size(self) -> Option<Size> {
        match self {
            Self::GridSmall => Some(Size::Small),
            Self::GridMedium => Some(Size::Medium),
            Self::GridLarge => Some(Size::Large),
            Self::GridHuge => Some(Size::Huge),
            _ => None,
        }
    }
}

/// What a row runs: a command, or a pin or drive of the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Command(CommandId),
    Place(Place),
}

impl Choice {
    /// Fixed per command, known folder and drive letter, so a reordered list never moves an
    /// accessibility node or a pending choice to another row.
    pub(super) fn id(self) -> u32 {
        match self {
            Self::Command(id) => id as u32,
            Self::Place(Place::Known(alias)) => 1000 + alias as u32,
            Self::Place(Place::Drive(letter)) => 2000 + u32::from(letter),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub(super) choice: Choice,
    pub(super) label: Cow<'static, str>,
    icon: &'static str,
    /// Why it cannot run now.
    pub(super) blocked: Option<&'static str>,
}

impl Row {
    fn group(&self) -> u8 {
        match self.choice {
            Choice::Command(id) => id.group(),
            Choice::Place(_) => GROUP_PLACES,
        }
    }

    fn words(&self) -> &'static [&'static str] {
        match self.choice {
            Choice::Command(id) => id.words(),
            Choice::Place(Place::Known(_)) => &["pinned"],
            Choice::Place(Place::Drive(_)) => &["drive", "disk"],
        }
    }

    fn entry(&self, group: u8, marks: Vec<u32>) -> Entry {
        let key = match self.choice {
            Choice::Command(id) => id.shortcut(),
            Choice::Place(_) => "",
        };
        // The toolkit row has one slot at the right, so the reason shares it with the key.
        let hint = match self.blocked {
            Some(reason) if !key.is_empty() => format!("{reason} · {key}"),
            reason => reason.unwrap_or(key).to_string(),
        };
        Entry::new(self.choice.id(), self.label.as_ref())
            .icon(self.icon)
            .group(group)
            .enabled(self.blocked.is_none())
            .hint(hint)
            .marks(marks)
    }

    /// The better of the label's fuzzy match and a word match, and what to mark in the label.
    fn score(&self, needle: &str) -> Option<(i32, Vec<u32>)> {
        let label = fuzzy::score(needle, &self.label);
        let word = self
            .words()
            .iter()
            .filter_map(|words| word_score(needle, words))
            .max();
        let score = label.as_ref().map(|m| m.score).max(word)?;
        Some((score, label.map(|m| m.positions).unwrap_or_default()))
    }
}

fn word_score(needle: &str, words: &str) -> Option<i32> {
    let needle = needle.to_lowercase();
    words
        .match_indices(' ')
        .map(|(i, _)| &words[i + 1..])
        .chain([words])
        .find(|rest| rest.starts_with(&needle))
        // The indent costs the match its start-of-label bonuses, so a label that holds the
        // same word is never listed below a synonym.
        .and_then(|rest| fuzzy::score(&needle, &format!("      {rest}")))
        .map(|m| m.score)
}

/// Rows for an empty box: recent commands, then each group with what can run now first.
pub(super) fn browse(rows: &[Row], recent: &[Choice]) -> Vec<Entry> {
    let promoted: Vec<&Row> = recent
        .iter()
        .filter_map(|c| rows.iter().find(|r| r.choice == *c && r.blocked.is_none()))
        .collect();
    let mut rest: Vec<&Row> = rows.iter().filter(|r| !promoted.contains(r)).collect();
    rest.sort_by_key(|r| (r.group(), r.blocked.is_some()));
    promoted
        .into_iter()
        .map(|r| r.entry(GROUP_RECENT, Vec::new()))
        .chain(rest.into_iter().map(|r| r.entry(r.group(), Vec::new())))
        .collect()
}

/// Rows for a query, best first. Ties go to the shorter label, then the table's order.
pub(super) fn search(rows: &[Row], needle: &str) -> Vec<Entry> {
    let mut found: Vec<_> = rows
        .iter()
        .filter_map(|r| r.score(needle).map(|(score, marks)| (r, score, marks)))
        .collect();
    // A label match has marks; it goes before a synonym of equal score.
    found.sort_by_key(|(r, score, marks)| {
        (
            std::cmp::Reverse(*score),
            marks.is_empty(),
            r.label.chars().count(),
        )
    });
    found
        .into_iter()
        .map(|(r, _, marks)| r.entry(r.group(), marks))
        .collect()
}

impl MdfileApp {
    pub(super) fn command_rows(&self) -> Vec<Row> {
        ALL.iter()
            .map(|&id| self.command_row(id))
            .chain(self.sidebar.destinations().map(|(place, title, icon)| Row {
                choice: Choice::Place(place),
                label: format!("Go to {title}").into(),
                icon,
                blocked: self.place_retired(place).then_some("drive changed"),
            }))
            .collect()
    }

    fn command_row(&self, id: CommandId) -> Row {
        let blocked = self.command_availability(id).err();
        let label = if id == CommandId::ToggleHidden {
            let state = if self.hidden_shown() { "on" } else { "off" };
            format!("{}: {state}", id.label()).into()
        } else if id == CommandId::Split {
            self.split_label().into()
        } else {
            id.label().into()
        };
        Row {
            choice: Choice::Command(id),
            label,
            icon: id.icon(),
            blocked,
        }
    }

    fn place_retired(&self, place: Place) -> bool {
        match place {
            Place::Drive(letter) => self.commands.drive_retired(letter),
            Place::Known(_) => self
                .places
                .destination(place)
                .is_some_and(|dest| self.folder_on_retired_drive(&dest.folder)),
        }
    }
}
