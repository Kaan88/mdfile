//! Names behind watch reports, for anything derived from a file's contents.
//! The pane itself only rescans; it never applies these to the rows.

use mdshared_app::{dirlist::Change, dirwatch::Signal};
use std::{ffi::OsStr, path::PathBuf};

/// Beyond this, reload everything rather than keep a list.
const MAX_PATHS: usize = 64;

/// Files the watch named since the last take. `all` means that it could not
/// name them, so anything in the folder may have changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Touched {
    pub all: bool,
    pub paths: Vec<PathBuf>,
}

impl Touched {
    pub(super) fn note(&mut self, signals: &[Signal]) {
        for signal in signals {
            match signal {
                Signal::Rescan | Signal::Lost => self.everything(),
                Signal::Changed(Change::Removed(path)) => self.name(path.clone()),
                Signal::Changed(Change::Created(entry) | Change::Modified(entry)) => {
                    self.name(entry.path.clone());
                }
                Signal::Changed(Change::Renamed { from, to }) => {
                    self.name(from.clone());
                    self.name(to.path.clone());
                }
            }
        }
    }

    fn name(&mut self, path: PathBuf) {
        // A short name cannot be matched to its row.
        if path.file_name().is_none_or(is_short) || self.paths.len() == MAX_PATHS {
            self.everything();
        } else if !self.all && !self.paths.contains(&path) {
            self.paths.push(path);
        }
    }

    fn everything(&mut self) {
        self.all = true;
        self.paths = Vec::new();
    }
}

/// Could this be the 8.3 form that Windows makes for a longer name
/// (`PHOTOS~1.JPG`)? Not every `~`: Office and editors use it in the names of
/// their temporary files.
fn is_short(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let (base, ext) = name.split_once('.').unwrap_or((&name, ""));
    let stem = base.trim_end_matches(|c: char| c.is_ascii_digit());
    base.chars().count() <= 8
        && stem.len() < base.len()
        && stem.len() > 1
        && stem.ends_with('~')
        && ext.chars().count() <= 3
        && !ext.contains('.')
}
