//! Strict, complete records. No partial recovery into a writable snapshot.
use super::{OpenIn, Preferences, Snapshot, Tab, View, WindowSession};
use crate::{
    address::{NoEnv, parse_address},
    listing::{Column, Sort},
    location::FolderPath,
};

pub(super) const MAX_BYTES: usize = 64 * 1024;
const MAX_FOLDER: usize = 32 * 1024;
const MAX_DEPTH: usize = 256; // Breadcrumbs materialize every prefix.

fn folder(raw: &str) -> Option<FolderPath> {
    if raw.len() > MAX_FOLDER
        || raw.contains(['\0', '\r', '\n'])
        || raw.matches(['/', '\\']).count() > MAX_DEPTH + 3
    {
        return None;
    }
    let location = parse_address(&raw.replace('%', "%%"), None, &NoEnv).ok()?;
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

pub(super) fn valid_tab(tab: &Tab) -> bool {
    let path = &tab.folder;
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

pub(super) fn encode(snapshot: &Snapshot) -> String {
    let open = match snapshot.preferences.open_in {
        OpenIn::NewTab => "tab",
        OpenIn::NewWindow => "window",
    };
    let placement = snapshot.window.placement.as_deref().unwrap_or_default();
    let mut text = format!("[mdfile-v1]\nopen={open}\n[window]\nplacement={placement}\n");
    if let Some(tab) = &snapshot.window.tab {
        let column = column_name(tab.sort.column).expect("validated M1 sort");
        let direction = if tab.sort.descending { "desc" } else { "asc" };
        let path = &tab.folder;
        text.push_str(&format!(
            "view=details\nsort={column}:{direction}\nfolder={path}\n"
        ));
    } else {
        text.push_str("view=none\n");
    }
    text.push_str("[end]\n");
    text
}

pub(super) fn decode(text: &str, validate: fn(&str) -> bool) -> Option<Snapshot> {
    if text.len() > MAX_BYTES {
        return None;
    }
    let mut lines = text.strip_suffix("\n[end]\n")?.split('\n');
    if lines.next()? != "[mdfile-v1]" {
        return None;
    }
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
    let tab = match lines.next()? {
        "view=none" => None,
        "view=details" => {
            let (key, direction) = lines.next()?.strip_prefix("sort=")?.split_once(':')?;
            let column = [Column::Name, Column::Size, Column::Modified]
                .into_iter()
                .find(|&c| column_name(c) == Some(key))?;
            let descending = match direction {
                "desc" => true,
                "asc" => false,
                _ => return None,
            };
            Some(Tab {
                folder: folder(lines.next()?.strip_prefix("folder=")?)?,
                view: View::Details,
                sort: Sort { column, descending },
            })
        }
        _ => return None,
    };
    lines.next().is_none().then_some(Snapshot {
        preferences: Preferences { open_in },
        window: WindowSession { placement, tab },
    })
}
