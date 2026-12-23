//! What this window put on the clipboard as files, without any clipboard. The host reports
//! what happened to the real one; this decides which rows are drawn as cut, and what a paste
//! would mean.

use crate::location::FolderPath;
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Effect {
    Copy,
    Move,
}

/// The files behind one cut, by folder. Built on the clipboard's worker, looked up per row.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Marks {
    folders: HashMap<String, HashSet<OsString>>,
}

/// One folder can be reached in more than one spelling. Two folders that differ in case only
/// (a Windows folder can be set up for that) would share their marks: a wrong shade, no more.
fn key(folder: &Path) -> String {
    let text = folder.to_string_lossy();
    let text = text.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text.to_owned()
    }
}

impl Marks {
    pub fn new(paths: &[PathBuf]) -> Self {
        let mut marks = Self::default();
        // Almost always one folder. Don't spell its key once per file.
        let mut last: Option<(&Path, String)> = None;
        for path in paths {
            let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            let key = match &last {
                Some((seen, key)) if *seen == folder => key.clone(),
                _ => key(folder),
            };
            last = Some((folder, key.clone()));
            marks
                .folders
                .entry(key)
                .or_default()
                .insert(name.to_owned());
        }
        marks
    }

    pub fn folder(&self, folder: &Path) -> Option<&HashSet<OsString>> {
        self.folders.get(&key(folder))
    }

    pub fn contains(&self, folder: &Path, name: &OsStr) -> bool {
        self.folder(folder)
            .is_some_and(|names| names.contains(name))
    }

    pub fn is_empty(&self) -> bool {
        self.folders.is_empty()
    }
}

/// The rows drawn as cut. They stay so until they are pasted or the clipboard changes hands.
#[derive(Debug, Default)]
pub struct Clip {
    cut: Option<Arc<Marks>>,
}

impl Clip {
    /// Our files are on the clipboard. A copy ends an earlier cut.
    /// Returns whether the shaded rows changed.
    pub fn wrote(&mut self, effect: Effect, marks: Arc<Marks>) -> bool {
        let next = (effect == Effect::Move && !marks.is_empty()).then_some(marks);
        let changed = next.is_some() || self.cut.is_some();
        self.cut = next;
        changed
    }

    /// The clipboard holds something else, or nothing: another program copied, the paste is
    /// done, or a failed write emptied it.
    pub fn lost(&mut self) -> bool {
        self.cut.take().is_some()
    }

    pub fn cut(&self) -> Option<&Arc<Marks>> {
        self.cut.as_ref()
    }
}

/// Files on the clipboard, read and checked. What a paste hands to the operation queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub paths: Vec<PathBuf>,
    /// `Move` only if whoever put them there asked for a move and nothing else.
    pub effect: Effect,
    /// Names this offer when its move has finished. See [`Pasted`].
    pub ticket: u64,
}

/// What became of a pasted cut. Only `All` is ever told to the program that cut the files:
/// that report covers the whole selection, so a part of it must not be reported as done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pasted {
    All,
    Part,
}

/// Copy or move a selection into the other pane's folder. Built on demand, for the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToOtherPane {
    pub effect: Effect,
    pub sources: Vec<PathBuf>,
    pub to: FolderPath,
}

/// Paths as Explorer's "Copy as path" writes them: quoted, one to a line.
pub fn path_text(paths: &[PathBuf]) -> String {
    let lines: Vec<_> = paths
        .iter()
        .map(|path| format!("\"{}\"", path.display()))
        .collect();
    lines.join("\r\n")
}

pub fn name_text(paths: &[PathBuf]) -> String {
    let lines: Vec<_> = paths
        .iter()
        .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
        .collect();
    lines.join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    fn marks(list: &[&str]) -> Arc<Marks> {
        Arc::new(Marks::new(&paths(list)))
    }

    #[test]
    fn a_cut_shades_its_rows_until_the_clipboard_moves_on() {
        let mut clip = Clip::default();
        assert!(clip.wrote(Effect::Move, marks(&["/a/one", "/a/two", "/b/one"])));
        let cut = clip.cut().unwrap();
        assert!(cut.contains(Path::new("/a"), OsStr::new("two")));
        assert!(cut.contains(Path::new("/b/"), OsStr::new("one")));
        assert!(!cut.contains(Path::new("/b"), OsStr::new("two")));
        assert!(!cut.contains(Path::new("/"), OsStr::new("a")));
        assert!(clip.lost());
        assert!(clip.cut().is_none());
        assert!(!clip.lost(), "nothing left to repaint");
    }

    #[test]
    fn a_later_copy_or_cut_replaces_the_earlier_cut() {
        let mut clip = Clip::default();
        assert!(!clip.wrote(Effect::Copy, marks(&["/a/one"])));
        clip.wrote(Effect::Move, marks(&["/a/one"]));
        clip.wrote(Effect::Move, marks(&["/a/two"]));
        let cut = clip.cut().unwrap();
        assert!(!cut.contains(Path::new("/a"), OsStr::new("one")));
        assert!(cut.contains(Path::new("/a"), OsStr::new("two")));
        assert!(clip.wrote(Effect::Copy, marks(&["/a/two"])));
        assert!(clip.cut().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_is_the_same_in_any_spelling() {
        let marks = marks(&[r"C:\Users\Ada\notes.md"]);
        assert!(marks.contains(Path::new(r"c:\users\ADA\"), OsStr::new("notes.md")));
        assert!(marks.contains(Path::new("C:/Users/Ada"), OsStr::new("notes.md")));
    }

    #[test]
    fn copied_paths_and_names_are_one_to_a_line() {
        let list = paths(&["/a/with space", "/a/b"]);
        assert_eq!(path_text(&list), "\"/a/with space\"\r\n\"/a/b\"");
        assert_eq!(name_text(&list), "with space\r\nb");
        assert_eq!(path_text(&[]), "");
    }
}
