//! Platform-neutral pane locations.
//!
//! [`Location`] names what a pane displays. M1 supports filesystem folders via
//! [`FolderPath`]; [`Location`] is `#[non_exhaustive]` so later milestones can
//! add `Home`, `Search`, `Archive`, and `RecycleBin` without breaking callers.

use std::fmt;
use std::path::PathBuf;

/// The root of a normalized, absolute filesystem path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PathRoot {
    /// A Windows drive root, e.g. `C:\`. The drive letter is always ASCII uppercase.
    Drive(char),
    /// A Windows UNC share root, e.g. `\\server\share`.
    Unc { server: String, share: String },
    /// A POSIX filesystem root (`/`).
    Posix,
}

impl PathRoot {
    /// Creates a Windows drive root, normalizing `letter` to ASCII uppercase.
    /// Returns `None` if `letter` is not an ASCII letter.
    pub fn drive(letter: char) -> Option<Self> {
        if letter.is_ascii_alphabetic() {
            Some(Self::Drive(letter.to_ascii_uppercase()))
        } else {
            None
        }
    }

    /// Creates a Windows UNC share root (`\\server\share`).
    pub fn unc(server: impl Into<String>, share: impl Into<String>) -> Self {
        Self::Unc {
            server: server.into(),
            share: share.into(),
        }
    }

    /// Returns `true` for Windows roots ([`PathRoot::Drive`] or [`PathRoot::Unc`]).
    pub fn is_windows(&self) -> bool {
        matches!(self, Self::Drive(_) | Self::Unc { .. })
    }

    /// Returns `true` for [`PathRoot::Unc`].
    pub fn is_unc(&self) -> bool {
        matches!(self, Self::Unc { .. })
    }

    /// Returns `true` for [`PathRoot::Posix`].
    pub fn is_posix(&self) -> bool {
        matches!(self, Self::Posix)
    }

    /// The canonical path separator for this root (`\` for Windows, `/` for POSIX).
    pub fn separator(&self) -> char {
        match self {
            Self::Drive(_) | Self::Unc { .. } => '\\',
            Self::Posix => '/',
        }
    }

    /// Formats the root itself (`C:\`, `\\server\share`, or `/`).
    pub fn display_string(&self) -> String {
        match self {
            Self::Drive(letter) => format!("{letter}:\\"),
            Self::Unc { server, share } => format!("\\\\{server}\\{share}"),
            Self::Posix => "/".to_string(),
        }
    }
}

impl fmt::Display for PathRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_string())
    }
}

/// One segment in a breadcrumb bar for a [`FolderPath`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Breadcrumb {
    pub label: String,
    pub path: FolderPath,
}

/// A normalized, absolute filesystem path stored in a platform-neutral form.
///
/// Segments never contain `.` or `..` and never contain path separators.
/// Drive letters are stored as ASCII uppercase.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FolderPath {
    root: PathRoot,
    segments: Vec<String>,
}

impl FolderPath {
    /// Constructs a [`FolderPath`] from a root and already-normalized segments.
    pub fn new(root: PathRoot, segments: Vec<String>) -> Self {
        Self { root, segments }
    }

    /// Returns the root of this path.
    pub fn root(&self) -> &PathRoot {
        &self.root
    }

    /// Returns the path segments below the root.
    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    /// Returns `true` if this path is at its root (has no child segments).
    pub fn is_root(&self) -> bool {
        self.segments.is_empty()
    }

    /// Returns `true` if this path is on a UNC network share.
    pub fn is_unc(&self) -> bool {
        self.root.is_unc()
    }

    /// Returns `true` if this path uses Windows root conventions.
    pub fn is_windows(&self) -> bool {
        self.root.is_windows()
    }

    /// Returns `true` if this path uses POSIX root conventions.
    pub fn is_posix(&self) -> bool {
        self.root.is_posix()
    }

    /// Returns the final segment name, or `None` if this path is at its root.
    pub fn leaf_name(&self) -> Option<&str> {
        self.segments.last().map(String::as_str)
    }

    /// Returns the parent folder, or `None` if already at the root.
    ///
    /// Never ascends above a drive root (`C:\`), UNC share (`\\server\share`), or `/`.
    pub fn parent(&self) -> Option<Self> {
        if self.segments.is_empty() {
            return None;
        }
        let mut segments = self.segments.clone();
        segments.pop();
        Some(Self {
            root: self.root.clone(),
            segments,
        })
    }

    /// Appends a single normalized segment and returns the resulting path.
    pub fn join_segment(&self, segment: impl Into<String>) -> Self {
        let mut segments = self.segments.clone();
        segments.push(segment.into());
        Self {
            root: self.root.clone(),
            segments,
        }
    }

    /// Returns the breadcrumb trail from the root down to this folder.
    pub fn breadcrumbs(&self) -> Vec<Breadcrumb> {
        let mut trail = Vec::with_capacity(self.segments.len() + 1);
        trail.push(Breadcrumb {
            label: self.root.display_string(),
            path: Self::new(self.root.clone(), Vec::new()),
        });
        for i in 0..self.segments.len() {
            trail.push(Breadcrumb {
                label: self.segments[i].clone(),
                path: Self::new(self.root.clone(), self.segments[..=i].to_vec()),
            });
        }
        trail
    }

    /// Formats this path for display using its root's canonical separator.
    ///
    /// For display only (window chrome, breadcrumbs, labels). Do not feed this
    /// directly into an editable address field because literal `%` characters
    /// would be interpreted as `%ENV%` references on submit; use
    /// [`FolderPath::edit_text`] instead.
    pub fn to_path_string(&self) -> String {
        match &self.root {
            PathRoot::Drive(letter) => {
                if self.segments.is_empty() {
                    format!("{letter}:\\")
                } else {
                    format!("{letter}:\\{}", self.segments.join("\\"))
                }
            }
            PathRoot::Unc { server, share } => {
                if self.segments.is_empty() {
                    format!("\\\\{server}\\{share}")
                } else {
                    format!("\\\\{server}\\{share}\\{}", self.segments.join("\\"))
                }
            }
            PathRoot::Posix => {
                if self.segments.is_empty() {
                    "/".to_string()
                } else {
                    format!("/{}", self.segments.join("/"))
                }
            }
        }
    }

    /// Formats this path for pre-filling an editable address field so that
    /// submitting the text unchanged round-trips back to the same [`FolderPath`].
    ///
    /// Escapes `%` as `%%` so literal `%` characters are not expanded as
    /// environment variables, and wraps the path in double quotes if it starts
    /// or ends with whitespace or a double quote.
    pub fn edit_text(&self) -> String {
        let escaped = self.to_path_string().replace('%', "%%");
        if escaped.starts_with('"') || escaped.ends_with('"') || escaped.trim() != escaped {
            format!("\"{escaped}\"")
        } else {
            escaped
        }
    }

    /// Converts this path into a [`PathBuf`].
    pub fn to_path_buf(&self) -> PathBuf {
        PathBuf::from(self.to_path_string())
    }
}

impl fmt::Display for FolderPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_path_string())
    }
}

/// Names what a pane currently displays.
///
/// M1 supports filesystem folders. Later milestones add `Home`, `Search`,
/// `Archive`, and `RecycleBin`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Location {
    /// A local or network filesystem folder.
    Folder(FolderPath),
}

impl Location {
    /// Wraps a [`FolderPath`] in [`Location::Folder`].
    pub fn folder(path: FolderPath) -> Self {
        Self::Folder(path)
    }

    /// Returns the inner [`FolderPath`] if this location is a filesystem folder.
    pub fn as_folder(&self) -> Option<&FolderPath> {
        match self {
            Self::Folder(path) => Some(path),
        }
    }

    /// Returns the parent location, if one exists.
    pub fn parent(&self) -> Option<Self> {
        match self {
            Self::Folder(path) => path.parent().map(Self::Folder),
        }
    }

    /// Returns `true` if this location points to a network share.
    pub fn is_network(&self) -> bool {
        match self {
            Self::Folder(path) => path.is_unc(),
        }
    }

    /// Formats this location for display in the address bar or window chrome.
    ///
    /// For display only; use [`Location::edit_text`] when populating an
    /// editable address field so literal `%` characters round-trip without
    /// environment expansion.
    pub fn display_path(&self) -> String {
        match self {
            Self::Folder(path) => path.to_path_string(),
        }
    }

    /// Formats this location for an editable address field so submitting it
    /// unchanged parses back to the same [`Location`].
    pub fn edit_text(&self) -> String {
        match self {
            Self::Folder(path) => path.edit_text(),
        }
    }
}

impl From<FolderPath> for Location {
    fn from(path: FolderPath) -> Self {
        Self::Folder(path)
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_root_normalizes_letter_and_formats() {
        let root = PathRoot::drive('c').expect("valid drive letter");
        assert_eq!(root, PathRoot::Drive('C'));
        assert!(root.is_windows());
        assert!(!root.is_unc());
        assert!(!root.is_posix());
        assert_eq!(root.separator(), '\\');
        assert_eq!(root.to_string(), "C:\\");
        assert!(PathRoot::drive('1').is_none());
        assert!(PathRoot::drive('$').is_none());
    }

    #[test]
    fn folder_path_parent_never_exceeds_root() {
        let drive = FolderPath::new(PathRoot::Drive('C'), vec!["Users".into(), "alice".into()]);
        assert_eq!(drive.to_string(), "C:\\Users\\alice");
        assert_eq!(drive.leaf_name(), Some("alice"));

        let users = drive.parent().expect("has parent");
        assert_eq!(users.to_string(), "C:\\Users");

        let root = users.parent().expect("has root");
        assert_eq!(root.to_string(), "C:\\");
        assert!(root.is_root());
        assert_eq!(root.leaf_name(), None);
        assert_eq!(root.parent(), None);

        let unc_root = FolderPath::new(PathRoot::unc("nas", "media"), Vec::new());
        assert_eq!(unc_root.to_string(), "\\\\nas\\media");
        assert!(unc_root.is_unc());
        assert_eq!(unc_root.parent(), None);

        let posix_root = FolderPath::new(PathRoot::Posix, Vec::new());
        assert_eq!(posix_root.to_string(), "/");
        assert!(posix_root.is_posix());
        assert_eq!(posix_root.parent(), None);
    }

    #[test]
    fn breadcrumbs_cover_root_and_each_segment() {
        let path = FolderPath::new(PathRoot::Drive('D'), vec!["Work".into(), "mdfile".into()]);
        let crumbs = path.breadcrumbs();
        assert_eq!(crumbs.len(), 3);
        assert_eq!(crumbs[0].label, "D:\\");
        assert_eq!(crumbs[0].path.to_string(), "D:\\");
        assert_eq!(crumbs[1].label, "Work");
        assert_eq!(crumbs[1].path.to_string(), "D:\\Work");
        assert_eq!(crumbs[2].label, "mdfile");
        assert_eq!(crumbs[2].path.to_string(), "D:\\Work\\mdfile");

        let unc = FolderPath::new(PathRoot::unc("nas", "media"), vec!["photos".into()]);
        let unc_crumbs = unc.breadcrumbs();
        assert_eq!(unc_crumbs.len(), 2);
        assert_eq!(unc_crumbs[0].label, "\\\\nas\\media");
        assert_eq!(unc_crumbs[1].label, "photos");
        assert_eq!(unc_crumbs[1].path.to_string(), "\\\\nas\\media\\photos");
    }

    #[test]
    fn location_delegates_folder_operations() {
        let folder = FolderPath::new(PathRoot::unc("nas", "docs"), vec!["2026".into()]);
        let loc = Location::from(folder);
        assert!(loc.is_network());
        assert_eq!(loc.display_path(), "\\\\nas\\docs\\2026");
        assert_eq!(
            loc.parent().map(|p| p.display_path()),
            Some("\\\\nas\\docs".to_string())
        );
        assert_eq!(loc.parent().and_then(|p| p.parent()), None);
    }
}
