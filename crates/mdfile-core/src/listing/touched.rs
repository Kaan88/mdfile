//! Names behind watch reports, for anything derived from a file's contents.
//! The pane itself only rescans; it never applies these to the rows.

use mdshared_app::{dirlist::Change, dirwatch::Signal};
use std::path::PathBuf;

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
        // Windows may report the short form of a name (PHOTOS~1.JPG), which
        // cannot be matched to its row.
        let short = path
            .file_name()
            .is_none_or(|name| name.as_encoded_bytes().contains(&b'~'));
        if short || self.paths.len() == MAX_PATHS {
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
