//! Strict, complete records. No partial recovery into a writable snapshot.
use super::{OpenIn, Preferences, SavedSplit, Tab, TabSession, View};
use crate::{
    address::{NoEnv, parse_address},
    listing::{Column, Sort},
    location::{FolderPath, PathRoot},
    state::TabDescriptor,
};
use std::{collections::BTreeMap, fmt::Write};

pub(super) const MAX_BYTES: usize = 64 * 1024;
const MAX_FOLDER: usize = 32 * 1024;
const MAX_DEPTH: usize = 256; // Breadcrumbs materialize every prefix.
const MAX_TABS: usize = 256;
// Leave room for the largest future placement and all non-tab records.
const MAX_RECORDS: usize = MAX_BYTES - 8192 - 128;

fn folder(raw: &str) -> Option<FolderPath> {
    if raw.len() > MAX_FOLDER
        || raw.contains(['\0', '\r', '\n'])
        || raw.matches(['/', '\\']).count() > MAX_DEPTH + 3
    {
        return None;
    }
    // As in FolderPath::edit_text, keep literal '%' and protect trailing
    // whitespace from address trimming. Quotes are never part of the record.
    let quoted = format!("\"{}\"", raw.replace('%', "%%"));
    let location = parse_address(&quoted, None, &NoEnv).ok()?;
    let path = location.as_folder()?;
    // Windows interprets a leading slash relative to the current drive.
    #[cfg(windows)]
    if !path.is_windows() {
        return None;
    }
    // Reject alternate spellings (including URLs, relative and device paths)
    // rather than silently restoring a different folder.
    (path.segments().len() <= MAX_DEPTH && path.to_path_string() == raw).then(|| path.clone())
}

pub(super) fn valid_placement(value: &str, validate: fn(&str) -> bool) -> bool {
    !value.is_empty()
        && value.len() <= 8192
        && !value.contains(['\0', '\r', '\n'])
        && validate(value)
}

fn valid_tab(tab: &Tab) -> bool {
    let path = &tab.folder;
    if let PathRoot::Unc { server, share } = path.root()
        && server.len() + share.len() > MAX_FOLDER
    {
        return false;
    }
    path.segments().len() <= MAX_DEPTH
        && path.segments().iter().map(String::len).sum::<usize>() <= MAX_FOLDER
        && folder(&path.to_path_string()).as_ref() == Some(path)
        && column_name(tab.sort.column).is_some()
}

fn column_name(column: Column) -> Option<&'static str> {
    match column {
        Column::Name => Some("name"),
        Column::Size => Some("size"),
        Column::Modified => Some("modified"),
        _ => None,
    }
}

fn write_record(text: &mut String, descriptor: &TabDescriptor) {
    let TabDescriptor::Folder(tab) = descriptor else {
        text.push_str("view=home\n");
        return;
    };
    let view = match tab.view {
        View::Details => "details",
        View::Grid => "grid",
        View::Tree => "tree",
    };
    let column = column_name(tab.sort.column).expect("validated sort");
    let direction = if tab.sort.descending { "desc" } else { "asc" };
    writeln!(
        text,
        "view={view}\nsort={column}:{direction}\nfolder={}",
        tab.folder
    )
    .unwrap();
}

fn write_split(text: &mut String, split: Option<&SavedSplit>) {
    let Some(split) = split else {
        text.push_str("split=none\n");
        return;
    };
    let side = if split.active_right { "right" } else { "left" };
    writeln!(text, "split={side}:{}", split.ratio).unwrap();
    write_record(text, &split.other);
}

pub(super) fn valid_tabs(tabs: &[TabDescriptor], splits: &BTreeMap<usize, SavedSplit>) -> bool {
    if tabs.len() > MAX_TABS || splits.keys().any(|&i| i >= tabs.len()) {
        return false;
    }
    let valid = |descriptor: &TabDescriptor| match descriptor {
        TabDescriptor::Folder(tab) => valid_tab(tab),
        TabDescriptor::Home => true,
    };
    let mut records = String::new();
    for (i, descriptor) in tabs.iter().enumerate() {
        let split = splits.get(&i);
        if !valid(descriptor) || split.is_some_and(|s| s.ratio > 1000 || !valid(&s.other)) {
            return false;
        }
        write_record(&mut records, descriptor);
        if !splits.is_empty() {
            write_split(&mut records, split);
        }
        if records.len() > MAX_RECORDS {
            return false;
        }
    }
    true
}

pub(super) fn encode(session: &TabSession) -> String {
    let snapshot = session.snapshot();
    let open = match snapshot.preferences.open_in {
        OpenIn::NewTab => "tab",
        OpenIn::NewWindow => "window",
    };
    let placement = snapshot.window.placement.as_deref().unwrap_or_default();
    let legacy = session.fits_single_visit();
    // Only a window with a split tab needs the third form, so everyone else keeps a file that
    // an older mdfile reads.
    let version = match (legacy, session.splits.is_empty()) {
        (true, _) => "v1",
        (_, true) => "v2",
        _ => "v3",
    };
    let mut text = format!("[mdfile-{version}]\nopen={open}\n[window]\nplacement={placement}\n");
    if session.tabs.is_empty() {
        text.push_str("view=none\n");
    } else {
        if !legacy {
            writeln!(
                text,
                "tabs={}\nactive={}",
                session.tabs.len(),
                session.active_index
            )
            .unwrap();
        }
        for (i, descriptor) in session.tabs.iter().enumerate() {
            write_record(&mut text, descriptor);
            if version == "v3" {
                write_split(&mut text, session.splits.get(&i));
            }
        }
    }
    text.push_str("[end]\n");
    text
}

fn number(raw: &str) -> Option<usize> {
    let n = raw.parse::<usize>().ok()?;
    (raw == n.to_string()).then_some(n)
}

fn read_record(lines: &mut std::str::Split<'_, char>, legacy: bool) -> Option<TabDescriptor> {
    let view = match lines.next()? {
        "view=home" if !legacy => return Some(TabDescriptor::Home),
        "view=details" => View::Details,
        "view=grid" if !legacy => View::Grid,
        "view=tree" if !legacy => View::Tree,
        _ => return None,
    };
    let (key, direction) = lines.next()?.strip_prefix("sort=")?.split_once(':')?;
    let column = [Column::Name, Column::Size, Column::Modified]
        .into_iter()
        .find(|&c| column_name(c) == Some(key))?;
    let descending = match direction {
        "desc" => true,
        "asc" => false,
        _ => return None,
    };
    Some(TabDescriptor::Folder(Tab {
        folder: folder(lines.next()?.strip_prefix("folder=")?)?,
        view,
        sort: Sort { column, descending },
    }))
}

fn read_split(lines: &mut std::str::Split<'_, char>) -> Option<Option<SavedSplit>> {
    let value = lines.next()?.strip_prefix("split=")?;
    if value == "none" {
        return Some(None);
    }
    let (side, ratio) = value.split_once(':')?;
    let active_right = match side {
        "left" => false,
        "right" => true,
        _ => return None,
    };
    let ratio = u16::try_from(number(ratio)?).ok().filter(|&r| r <= 1000)?;
    Some(Some(SavedSplit {
        other: read_record(lines, false)?,
        active_right,
        ratio,
    }))
}

pub(super) fn decode(text: &str, validate: fn(&str) -> bool) -> Option<TabSession> {
    if text.len() > MAX_BYTES {
        return None;
    }
    let mut lines = text.strip_suffix("\n[end]\n")?.split('\n');
    let (legacy, split) = match lines.next()? {
        "[mdfile-v1]" => (true, false),
        "[mdfile-v2]" => (false, false),
        "[mdfile-v3]" => (false, true),
        _ => return None,
    };
    let open_in = match lines.next()? {
        "open=tab" => OpenIn::NewTab,
        "open=window" => OpenIn::NewWindow,
        _ => return None,
    };
    if lines.next()? != "[window]" {
        return None;
    }
    let placement = match lines.next()?.strip_prefix("placement=")? {
        "" => None,
        value if valid_placement(value, validate) => Some(value.to_owned()),
        _ => return None,
    };
    let (count, active) = if legacy {
        if lines.clone().next()? == "view=none" {
            lines.next();
            (0, 0)
        } else {
            (1, 0)
        }
    } else {
        let count = number(lines.next()?.strip_prefix("tabs=")?)?;
        let active = number(lines.next()?.strip_prefix("active=")?)?;
        if count > MAX_TABS || active >= count {
            return None;
        }
        (count, active)
    };
    if lines.clone().map(|line| line.len() + 1).sum::<usize>() > MAX_RECORDS {
        return None;
    }
    let mut tabs = Vec::with_capacity(count);
    let mut splits = BTreeMap::new();
    for i in 0..count {
        tabs.push(read_record(&mut lines, legacy)?);
        if split {
            splits.extend(read_split(&mut lines)?.map(|s| (i, s)));
        }
    }
    if lines.next().is_some() {
        return None;
    }
    let mut session = TabSession::default();
    session.snapshot.preferences = Preferences { open_in };
    session.snapshot.window.placement = placement;
    session.install(tabs, splits, active);
    Some(session)
}
