//! Address bar parsing and lexical path normalization.
//!
//! Parses text typed or pasted into the address field into a [`Location`] or a
//! structured [`AddressError`], with no disk access and no process environment
//! reads. Both the current location and environment lookup are passed in by the
//! caller so parsing is deterministic and testable headlessly.
//!
//! # Accepted forms
//! - Quoted paths: `"C:\a b\"`
//! - Forward and back slashes: `C:/Users/alice`, `C:\Users/alice\`
//! - `file://` URLs with percent-encoding: `file:///C:/Users/alice`,
//!   `file://localhost/C:/Users/alice`, `file:///home/alice`,
//!   `file://server/share/dir`, `file:////server/share/dir`
//! - UNC paths: `\\server\share\dir`, `//server/share/dir`
//! - Extended-length prefixes: `\\?\C:\very\long\path`,
//!   `\\?\UNC\server\share\dir` (normalized to the clean logical path)
//! - Single-pass `%ENV%` expansion (`%%` produces a literal `%`; unmatched `%`
//!   is kept literally; unknown `%NAME%` returns [`AddressError::UnknownEnvVar`])
//! - Relative paths resolved against the current location: `.`, `..`, `.\x`,
//!   `x\y`, and Windows root-relative `\x`
//! - Bare drive letters: `C:` normalizes to `C:\`
//!
//! # Decisions on ambiguous forms
//! - **Drive-relative paths (`C:foo`):** rejected with
//!   [`AddressError::DriveRelativePath`]. A GUI file manager has no hidden
//!   per-drive working directory, and matching Windows Explorer's address bar
//!   avoids silently resolving typos like `C:Windows` to an unintended folder.
//!   Bare `C:` is accepted as `C:\`.
//! - **`..` above a root:** on a drive root (`C:\..`) or POSIX root (`/..`),
//!   `..` clamps at the root. On a UNC share (`\\server\share\..`), `..`
//!   returns [`AddressError::AboveUncRoot`] because ascending above a share
//!   would leave the share boundary.
//! - **Single-pass `%ENV%`:** environment values are not re-scanned for
//!   `%...%`, preventing recursive expansion loops. `file://` URLs are not
//!   subject to `%ENV%` expansion so percent-encoding (`%20`, `%C3%A9`) is
//!   preserved.

use std::fmt;

use crate::location::{FolderPath, Location, PathRoot};

/// Environment variable lookup for deterministic, process-independent parsing.
pub trait EnvLookup {
    /// Returns the value of the environment variable `name`, if defined.
    fn get(&self, name: &str) -> Option<String>;
}

impl<F> EnvLookup for F
where
    F: Fn(&str) -> Option<String>,
{
    fn get(&self, name: &str) -> Option<String> {
        self(name)
    }
}

/// An [`EnvLookup`] that resolves no environment variables.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoEnv;

impl EnvLookup for NoEnv {
    fn get(&self, _name: &str) -> Option<String> {
        None
    }
}

/// Errors produced when parsing an address bar input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddressError {
    /// The input was empty or contained only whitespace (or empty quotes).
    Empty,
    /// The input had an unmatched leading or trailing double quote.
    UnmatchedQuote,
    /// An `%ENV%` reference was not found in the provided [`EnvLookup`].
    UnknownEnvVar(String),
    /// A `file:` URL was syntactically invalid or contained invalid percent-encoding / UTF-8.
    MalformedFileUrl(String),
    /// A UNC path was missing a valid server or share name (e.g. `\\server`).
    IncompleteUncPath,
    /// An unsupported Windows device or extended path prefix (e.g. `\\?\Volume{...}` or `\\.\`).
    UnsupportedPrefix(String),
    /// A drive-relative path such as `C:foo` was entered without a leading separator.
    DriveRelativePath { drive: char },
    /// `..` attempted to ascend above the root of a UNC share (`\\server\share`).
    AboveUncRoot,
    /// A relative path was entered without a current folder location to resolve against.
    NoBaseLocation,
    /// A path segment contained a character illegal for its filesystem root.
    IllegalCharacter { ch: char, segment: String },
}

impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("address is empty"),
            Self::UnmatchedQuote => f.write_str("unmatched quote in address"),
            Self::UnknownEnvVar(name) => write!(f, "unknown environment variable '%{name}%'"),
            Self::MalformedFileUrl(reason) => write!(f, "malformed file URL: {reason}"),
            Self::IncompleteUncPath => {
                f.write_str("UNC path must include both server and share (\\\\server\\share)")
            }
            Self::UnsupportedPrefix(prefix) => {
                write!(f, "unsupported path prefix '{prefix}'")
            }
            Self::DriveRelativePath { drive } => {
                write!(
                    f,
                    "ambiguous drive-relative path on {drive}:; use {drive}:\\ instead"
                )
            }
            Self::AboveUncRoot => f.write_str("cannot navigate above the root of a UNC share"),
            Self::NoBaseLocation => f.write_str("relative path requires a current folder location"),
            Self::IllegalCharacter { ch, segment } => {
                write!(
                    f,
                    "illegal character {:?} in path segment {:?}",
                    ch, segment
                )
            }
        }
    }
}

impl std::error::Error for AddressError {}

/// Parses user input from the address field into a normalized [`Location`].
pub fn parse_address(
    input: &str,
    current: Option<&Location>,
    env: &(impl EnvLookup + ?Sized),
) -> Result<Location, AddressError> {
    let unquoted = strip_outer_quotes(input)?;

    if has_file_scheme(unquoted) {
        return parse_file_url(unquoted).map(Location::Folder);
    }

    let expanded = expand_env_once(unquoted, env)?;
    if expanded.trim().is_empty() {
        return Err(AddressError::Empty);
    }

    parse_filesystem_path(&expanded, current).map(Location::Folder)
}

fn strip_outer_quotes(raw: &str) -> Result<&str, AddressError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AddressError::Empty);
    }

    let starts_quote = trimmed.starts_with('"');
    let ends_quote = trimmed.ends_with('"');
    if starts_quote && ends_quote {
        if trimmed.len() < 2 {
            return Err(AddressError::UnmatchedQuote);
        }
        let inner = &trimmed[1..trimmed.len() - 1];
        if inner.trim().is_empty() {
            return Err(AddressError::Empty);
        }
        Ok(inner)
    } else if starts_quote || ends_quote {
        Err(AddressError::UnmatchedQuote)
    } else {
        Ok(trimmed)
    }
}

fn has_file_scheme(s: &str) -> bool {
    s.len() >= 5 && s[..5].eq_ignore_ascii_case("file:")
}

fn expand_env_once(input: &str, env: &(impl EnvLookup + ?Sized)) -> Result<String, AddressError> {
    if !input.contains('%') {
        return Ok(input.to_string());
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            // Scan for a closing '%' within the same path segment (no '/' or '\').
            let mut j = i + 1;
            let mut found_close = false;
            while j < bytes.len() {
                if bytes[j] == b'%' {
                    found_close = true;
                    break;
                }
                if bytes[j] == b'/' || bytes[j] == b'\\' {
                    break;
                }
                j += 1;
            }

            if found_close {
                let name = &input[i + 1..j];
                if name.is_empty() {
                    // '%%' escapes a literal '%'.
                    out.push('%');
                } else {
                    let value = env
                        .get(name)
                        .ok_or_else(|| AddressError::UnknownEnvVar(name.to_string()))?;
                    out.push_str(&value);
                }
                i = j + 1;
            } else {
                // Unmatched '%' is kept as a literal character.
                out.push('%');
                i += 1;
            }
        } else {
            let next = input[i..]
                .find('%')
                .map_or(bytes.len(), |offset| i + offset);
            out.push_str(&input[i..next]);
            i = next;
        }
    }

    Ok(out)
}

fn parse_file_url(url: &str) -> Result<FolderPath, AddressError> {
    if url.len() < 7 || !url[..7].eq_ignore_ascii_case("file://") {
        return Err(AddressError::MalformedFileUrl(
            "expected 'file://' scheme".into(),
        ));
    }

    let rest = &url[7..];
    if rest.is_empty() {
        return Err(AddressError::MalformedFileUrl("missing path".into()));
    }
    if rest.contains('?') || rest.contains('#') {
        return Err(AddressError::MalformedFileUrl(
            "query and fragment are not supported".into(),
        ));
    }

    // `file:////server/share/...` (4 slashes after `file:`) is a common UNC URL form.
    if let Some(unc_rest) = rest.strip_prefix("//") {
        return parse_file_url_unc(unc_rest);
    }

    // `file:///...` (empty authority: local Windows drive or POSIX path).
    if let Some(path_part) = rest.strip_prefix('/') {
        return parse_file_url_local(path_part);
    }

    // `file://<authority>/...`
    let Some(slash_idx) = rest.find('/') else {
        return Err(AddressError::MalformedFileUrl(
            "missing path after host".into(),
        ));
    };
    let raw_authority = &rest[..slash_idx];
    let after_authority = &rest[slash_idx + 1..];
    let authority = percent_decode(raw_authority)?;

    if authority.eq_ignore_ascii_case("localhost") {
        return parse_file_url_local(after_authority);
    }

    if is_drive_spec(&authority) {
        return Err(AddressError::MalformedFileUrl(
            "local drive URLs must use three slashes (file:///C:/...)".into(),
        ));
    }

    parse_file_url_unc_parts(&authority, after_authority)
}

fn parse_file_url_local(path_part: &str) -> Result<FolderPath, AddressError> {
    if path_part.is_empty() {
        return Ok(FolderPath::new(PathRoot::Posix, Vec::new()));
    }

    let raw_parts: Vec<&str> = path_part.split('/').collect();
    let first = percent_decode(raw_parts[0])?;

    if let Some(drive) = parse_drive_spec(&first) {
        let root = PathRoot::Drive(drive);
        let mut decoded = Vec::with_capacity(raw_parts.len().saturating_sub(1));
        for part in &raw_parts[1..] {
            decoded.push(percent_decode(part)?);
        }
        return normalize_segments(&root, Vec::new(), decoded.iter().map(String::as_str));
    }

    // Catch malformed drive forms like `file:///C:foo`.
    if first.len() > 2 && is_drive_spec(&first[..2]) {
        return Err(AddressError::MalformedFileUrl(
            "missing slash after drive letter".into(),
        ));
    }

    let mut decoded = Vec::with_capacity(raw_parts.len());
    decoded.push(first);
    for part in &raw_parts[1..] {
        decoded.push(percent_decode(part)?);
    }
    normalize_segments(
        &PathRoot::Posix,
        Vec::new(),
        decoded.iter().map(String::as_str),
    )
}

fn parse_file_url_unc(unc_rest: &str) -> Result<FolderPath, AddressError> {
    let Some(slash_idx) = unc_rest.find('/') else {
        return Err(AddressError::MalformedFileUrl(
            "UNC file URL is missing share name".into(),
        ));
    };
    let server = percent_decode(&unc_rest[..slash_idx])?;
    let after_server = &unc_rest[slash_idx + 1..];
    parse_file_url_unc_parts(&server, after_server)
}

fn parse_file_url_unc_parts(server: &str, after_server: &str) -> Result<FolderPath, AddressError> {
    validate_unc_component(server, true)?;

    let raw_parts: Vec<&str> = after_server.split('/').collect();
    let share_raw = raw_parts.first().copied().unwrap_or("");
    let share = percent_decode(share_raw)?;
    if share.is_empty() {
        return Err(AddressError::MalformedFileUrl(
            "UNC file URL is missing share name".into(),
        ));
    }
    validate_unc_component(&share, true)?;

    let root = PathRoot::unc(server, share);
    let mut decoded = Vec::with_capacity(raw_parts.len().saturating_sub(1));
    for part in &raw_parts[1..] {
        decoded.push(percent_decode(part)?);
    }
    normalize_segments(&root, Vec::new(), decoded.iter().map(String::as_str))
}

fn percent_decode(input: &str) -> Result<String, AddressError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(AddressError::MalformedFileUrl(
                    "truncated percent-encoding".into(),
                ));
            }
            let hi = hex_val(bytes[i + 1]).ok_or_else(|| {
                AddressError::MalformedFileUrl("invalid hex digit in percent-encoding".into())
            })?;
            let lo = hex_val(bytes[i + 2]).ok_or_else(|| {
                AddressError::MalformedFileUrl("invalid hex digit in percent-encoding".into())
            })?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8(out).map_err(|_| {
        AddressError::MalformedFileUrl("percent-decoded bytes are not valid UTF-8".into())
    })
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_filesystem_path(
    path: &str,
    current: Option<&Location>,
) -> Result<FolderPath, AddressError> {
    // Extended-length prefix `\\?\...`.
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("UNC\\") {
            return parse_unc_path(&rest[4..]);
        }
        if rest.len() >= 3 && is_drive_spec(&rest[..2]) && rest.as_bytes()[2] == b'\\' {
            let drive = (rest.as_bytes()[0] as char).to_ascii_uppercase();
            let root = PathRoot::Drive(drive);
            return normalize_segments(&root, Vec::new(), split_windows_segments(&rest[3..]));
        }
        return Err(AddressError::UnsupportedPrefix(path.to_string()));
    }

    // Device namespace prefix `\\.\...`.
    if path.starts_with(r"\\.\") || path == r"\\." || path == r"\\?" {
        return Err(AddressError::UnsupportedPrefix(path.to_string()));
    }

    // UNC path `\\server\share\...` or `//server/share/...`.
    if let Some(rest) = path.strip_prefix(r"\\").or_else(|| path.strip_prefix("//")) {
        return parse_unc_path(rest);
    }

    // Windows drive prefix `C:`, `C:\...`, `C:/...`, or drive-relative `C:foo`.
    if path.len() >= 2 && is_drive_spec(&path[..2]) {
        let drive = (path.as_bytes()[0] as char).to_ascii_uppercase();
        let rest = &path[2..];
        if rest.is_empty() {
            return Ok(FolderPath::new(PathRoot::Drive(drive), Vec::new()));
        }
        if let Some(after_sep) = rest.strip_prefix('\\').or_else(|| rest.strip_prefix('/')) {
            let root = PathRoot::Drive(drive);
            return normalize_segments(&root, Vec::new(), split_windows_segments(after_sep));
        }
        return Err(AddressError::DriveRelativePath { drive });
    }

    // Windows root-relative path `\foo\bar` against the current Windows drive or UNC share.
    if let Some(after_sep) = path.strip_prefix('\\') {
        let base = current
            .and_then(Location::as_folder)
            .filter(|folder| folder.is_windows())
            .ok_or(AddressError::NoBaseLocation)?;
        return normalize_segments(base.root(), Vec::new(), split_windows_segments(after_sep));
    }

    // POSIX absolute path `/foo/bar`.
    if let Some(after_sep) = path.strip_prefix('/') {
        return normalize_segments(&PathRoot::Posix, Vec::new(), after_sep.split('/'));
    }

    // Relative path against the current folder location.
    let base = current
        .and_then(Location::as_folder)
        .ok_or(AddressError::NoBaseLocation)?;
    let initial = base.segments().to_vec();
    if base.is_windows() {
        normalize_segments(base.root(), initial, split_windows_segments(path))
    } else {
        normalize_segments(base.root(), initial, path.split('/'))
    }
}

fn parse_unc_path(rest: &str) -> Result<FolderPath, AddressError> {
    let mut parts = rest.split(['\\', '/']);
    let server = parts.next().unwrap_or("");
    if server.is_empty() {
        return Err(AddressError::IncompleteUncPath);
    }
    validate_unc_component(server, false)?;

    let share = parts.next().unwrap_or("");
    if share.is_empty() {
        return Err(AddressError::IncompleteUncPath);
    }
    validate_unc_component(share, false)?;

    let root = PathRoot::unc(server, share);
    normalize_segments(&root, Vec::new(), parts)
}

fn validate_unc_component(name: &str, from_file_url: bool) -> Result<(), AddressError> {
    if name.trim().is_empty() || name == "." || name == ".." {
        return if from_file_url {
            Err(AddressError::MalformedFileUrl(format!(
                "invalid UNC host or share '{name}'"
            )))
        } else {
            Err(AddressError::IncompleteUncPath)
        };
    }
    validate_windows_segment(name)
}

fn is_drive_spec(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parse_drive_spec(s: &str) -> Option<char> {
    if is_drive_spec(s) {
        Some((s.as_bytes()[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

fn split_windows_segments(s: &str) -> impl Iterator<Item = &str> {
    s.split(['\\', '/'])
}

fn normalize_segments<'a>(
    root: &PathRoot,
    mut segments: Vec<String>,
    raw: impl Iterator<Item = &'a str>,
) -> Result<FolderPath, AddressError> {
    for seg in raw {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if segments.pop().is_none() && root.is_unc() {
                return Err(AddressError::AboveUncRoot);
            }
            continue;
        }
        if root.is_windows() {
            validate_windows_segment(seg)?;
        } else {
            validate_posix_segment(seg)?;
        }
        segments.push(seg.to_string());
    }

    Ok(FolderPath::new(root.clone(), segments))
}

fn validate_windows_segment(seg: &str) -> Result<(), AddressError> {
    for ch in seg.chars() {
        if ch < '\x20' || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') {
            return Err(AddressError::IllegalCharacter {
                ch,
                segment: seg.to_string(),
            });
        }
    }
    Ok(())
}

fn validate_posix_segment(seg: &str) -> Result<(), AddressError> {
    for ch in seg.chars() {
        if matches!(ch, '\0' | '\r' | '\n' | '/') {
            return Err(AddressError::IllegalCharacter {
                ch,
                segment: seg.to_string(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(letter: char, segs: &[&str]) -> Location {
        Location::Folder(FolderPath::new(
            PathRoot::Drive(letter),
            segs.iter().map(|s| (*s).to_string()).collect(),
        ))
    }

    fn unc(server: &str, share: &str, segs: &[&str]) -> Location {
        Location::Folder(FolderPath::new(
            PathRoot::unc(server, share),
            segs.iter().map(|s| (*s).to_string()).collect(),
        ))
    }

    fn posix(segs: &[&str]) -> Location {
        Location::Folder(FolderPath::new(
            PathRoot::Posix,
            segs.iter().map(|s| (*s).to_string()).collect(),
        ))
    }

    fn test_env(name: &str) -> Option<String> {
        match name.to_ascii_uppercase().as_str() {
            "USERPROFILE" => Some(r"C:\Users\alice".into()),
            "TRAILING" => Some(r"C:\Users\alice\".into()),
            "DRIVE" => Some("D:".into()),
            "SUB" => Some("Downloads".into()),
            "SHARE" => Some(r"\\nas\media".into()),
            "SELF_REF" => Some("%USERPROFILE%".into()),
            "EMPTY_VAR" => Some(String::new()),
            _ => None,
        }
    }

    #[test]
    fn table_accepted_addresses() {
        let win_cur = drive('C', &["Users", "alice", "Documents"]);
        let win_root = drive('C', &[]);
        let unc_cur = unc("nas", "media", &["photos", "2026"]);
        let posix_cur = posix(&["home", "alice"]);

        let cases: &[(&str, &str, Option<&Location>, Location)] = &[
            // Quoted paths & whitespace
            (
                "quoted with spaces and trailing slash",
                r#""C:\a b\""#,
                None,
                drive('C', &["a b"]),
            ),
            (
                "surrounding whitespace",
                "   C:\\Users\\alice   ",
                None,
                drive('C', &["Users", "alice"]),
            ),
            (
                "quoted file url",
                r#""file:///C:/Program%20Files/""#,
                None,
                drive('C', &["Program Files"]),
            ),
            (
                "quoted env path",
                r#""%USERPROFILE%\My Docs""#,
                None,
                drive('C', &["Users", "alice", "My Docs"]),
            ),
            // Slashes & drive letters
            (
                "lowercase drive and forward slashes",
                "c:/Users/alice/Downloads/",
                None,
                drive('C', &["Users", "alice", "Downloads"]),
            ),
            (
                "mixed slashes and repeated separators",
                r"D:\a//b\\\c/",
                None,
                drive('D', &["a", "b", "c"]),
            ),
            ("bare drive letter", "c:", None, drive('C', &[])),
            ("drive root with slash", "C:\\", None, drive('C', &[])),
            (
                "drive root with forward slash",
                "C:/",
                None,
                drive('C', &[]),
            ),
            // Normalization on drive & POSIX
            (
                "lexical dot and dotdot",
                r"C:\a\.\b\..\c\",
                None,
                drive('C', &["a", "c"]),
            ),
            (
                "dotdot clamps at drive root",
                r"C:\..",
                None,
                drive('C', &[]),
            ),
            (
                "multiple dotdot clamps at drive root",
                r"C:\a\b\..\..\..\..",
                None,
                drive('C', &[]),
            ),
            (
                "posix absolute normalized",
                "/home/alice/../bob/./docs/",
                None,
                posix(&["home", "bob", "docs"]),
            ),
            ("posix root dotdot clamps", "/../../", None, posix(&[])),
            // UNC paths
            (
                "unc backslash",
                r"\\server\share\dir\sub\",
                None,
                unc("server", "share", &["dir", "sub"]),
            ),
            (
                "unc forward slash",
                "//server/share/dir/sub",
                None,
                unc("server", "share", &["dir", "sub"]),
            ),
            (
                "unc mixed slash",
                r"\\server/share\dir/sub",
                None,
                unc("server", "share", &["dir", "sub"]),
            ),
            (
                "unc root",
                r"\\server\share",
                None,
                unc("server", "share", &[]),
            ),
            (
                "unc root trailing slash",
                r"\\server\share\",
                None,
                unc("server", "share", &[]),
            ),
            (
                "unc dotdot back to share root",
                r"\\server\share\a\..",
                None,
                unc("server", "share", &[]),
            ),
            // Extended-length prefixes
            (
                "extended drive path",
                r"\\?\C:\very\long\..\path\",
                None,
                drive('C', &["very", "path"]),
            ),
            ("extended drive root", r"\\?\d:\", None, drive('D', &[])),
            (
                "extended unc path",
                r"\\?\UNC\nas\media\a\b\",
                None,
                unc("nas", "media", &["a", "b"]),
            ),
            (
                "extended unc lowercase",
                r"\\?\unc\nas\media",
                None,
                unc("nas", "media", &[]),
            ),
            // file:// URLs
            (
                "file url drive",
                "file:///C:/Users/alice/Downloads",
                None,
                drive('C', &["Users", "alice", "Downloads"]),
            ),
            (
                "file url uppercase scheme",
                "FILE:///c:/Users/",
                None,
                drive('C', &["Users"]),
            ),
            (
                "file url drive root no trailing slash",
                "file:///C:",
                None,
                drive('C', &[]),
            ),
            (
                "file url percent spaces and utf8",
                "file:///C:/Users/caf%C3%A9/My%20Docs/",
                None,
                drive('C', &["Users", "café", "My Docs"]),
            ),
            (
                "file url percent literal percent",
                "file:///C:/100%25%20done",
                None,
                drive('C', &["100% done"]),
            ),
            (
                "file url localhost drive",
                "file://localhost/C:/Windows",
                None,
                drive('C', &["Windows"]),
            ),
            (
                "file url localhost posix",
                "file://LOCALHOST/var/log/",
                None,
                posix(&["var", "log"]),
            ),
            (
                "file url posix",
                "file:///home/alice/my%20files",
                None,
                posix(&["home", "alice", "my files"]),
            ),
            ("file url posix root", "file:///", None, posix(&[])),
            (
                "file url unc two slashes",
                "file://server/share/dir%20one/sub",
                None,
                unc("server", "share", &["dir one", "sub"]),
            ),
            (
                "file url unc four slashes",
                "file:////server/share/dir%20two/",
                None,
                unc("server", "share", &["dir two"]),
            ),
            (
                "file url dotdot normalization",
                "file:///C:/a/b/../c/./",
                None,
                drive('C', &["a", "c"]),
            ),
            // %env% expansion
            (
                "env userprofile",
                r"%USERPROFILE%\Downloads",
                None,
                drive('C', &["Users", "alice", "Downloads"]),
            ),
            (
                "env case insensitive via lookup",
                r"%userprofile%\Desktop",
                None,
                drive('C', &["Users", "alice", "Desktop"]),
            ),
            (
                "env with trailing slash",
                r"%TRAILING%\Pictures",
                None,
                drive('C', &["Users", "alice", "Pictures"]),
            ),
            (
                "env multiple vars",
                r"%DRIVE%\%SUB%\files",
                None,
                drive('D', &["Downloads", "files"]),
            ),
            (
                "env unc value",
                r"%SHARE%\music",
                None,
                unc("nas", "media", &["music"]),
            ),
            (
                "env single pass no recursion",
                "%SELF_REF%",
                Some(&win_cur),
                drive('C', &["Users", "alice", "Documents", "%USERPROFILE%"]),
            ),
            (
                "env escaped double percent",
                r"C:\100%% done",
                None,
                drive('C', &["100% done"]),
            ),
            (
                "env unmatched percent is literal",
                r"C:\50% off\75% off",
                None,
                drive('C', &["50% off", "75% off"]),
            ),
            // Relative paths
            (
                "relative dot",
                ".",
                Some(&win_cur),
                drive('C', &["Users", "alice", "Documents"]),
            ),
            (
                "relative dotdot",
                "..",
                Some(&win_cur),
                drive('C', &["Users", "alice"]),
            ),
            (
                "relative dotdot at drive root clamps",
                "..",
                Some(&win_root),
                drive('C', &[]),
            ),
            (
                "relative dot slash child",
                r".\Notes",
                Some(&win_cur),
                drive('C', &["Users", "alice", "Documents", "Notes"]),
            ),
            (
                "relative nested",
                r"work\2026/q4",
                Some(&win_cur),
                drive('C', &["Users", "alice", "Documents", "work", "2026", "q4"]),
            ),
            (
                "relative sibling",
                r"..\Downloads",
                Some(&win_cur),
                drive('C', &["Users", "alice", "Downloads"]),
            ),
            (
                "windows root-relative on drive",
                r"\Windows\System32",
                Some(&win_cur),
                drive('C', &["Windows", "System32"]),
            ),
            (
                "windows root-relative on unc",
                r"\videos\clips",
                Some(&unc_cur),
                unc("nas", "media", &["videos", "clips"]),
            ),
            (
                "relative on unc",
                r"..\2025",
                Some(&unc_cur),
                unc("nas", "media", &["photos", "2025"]),
            ),
            (
                "relative on unc to share root",
                r"..\..",
                Some(&unc_cur),
                unc("nas", "media", &[]),
            ),
            (
                "relative on posix",
                "../bob/docs",
                Some(&posix_cur),
                posix(&["home", "bob", "docs"]),
            ),
            (
                "env inside relative path",
                r"%SUB%\archive",
                Some(&win_cur),
                drive(
                    'C',
                    &["Users", "alice", "Documents", "Downloads", "archive"],
                ),
            ),
        ];

        for (label, input, current, expected) in cases {
            let actual = parse_address(input, *current, &test_env)
                .unwrap_or_else(|err| panic!("case '{label}' ({input:?}) failed: {err}"));
            assert_eq!(&actual, expected, "case '{label}' ({input:?})");
        }
    }

    #[test]
    fn table_rejected_addresses() {
        let win_cur = drive('C', &["Users", "alice"]);
        let unc_root = unc("nas", "media", &[]);
        let unc_sub = unc("nas", "media", &["photos"]);
        let posix_cur = posix(&["home", "alice"]);

        let cases: &[(&str, &str, Option<&Location>, AddressError)] = &[
            // Empty / quotes
            ("empty string", "", None, AddressError::Empty),
            ("whitespace only", "   \t  ", None, AddressError::Empty),
            ("empty quotes", r#""""#, None, AddressError::Empty),
            (
                "whitespace in quotes",
                r#""   ""#,
                None,
                AddressError::Empty,
            ),
            (
                "env expands to empty",
                "%EMPTY_VAR%",
                None,
                AddressError::Empty,
            ),
            (
                "unmatched leading quote",
                r#""C:\Users"#,
                None,
                AddressError::UnmatchedQuote,
            ),
            (
                "unmatched trailing quote",
                r#"C:\Users""#,
                None,
                AddressError::UnmatchedQuote,
            ),
            ("single quote", r#"""#, None, AddressError::UnmatchedQuote),
            // Unknown env var
            (
                "unknown env var",
                r"%NO_SUCH_VAR%\foo",
                None,
                AddressError::UnknownEnvVar("NO_SUCH_VAR".into()),
            ),
            (
                "unknown env var standalone",
                "%MISSING%",
                None,
                AddressError::UnknownEnvVar("MISSING".into()),
            ),
            // Malformed file URLs
            (
                "file url single slash",
                "file:/C:/Users",
                None,
                AddressError::MalformedFileUrl("expected 'file://' scheme".into()),
            ),
            (
                "file url bare",
                "file://",
                None,
                AddressError::MalformedFileUrl("missing path".into()),
            ),
            (
                "file url two slashes drive",
                "file://C:/Users",
                None,
                AddressError::MalformedFileUrl(
                    "local drive URLs must use three slashes (file:///C:/...)".into(),
                ),
            ),
            (
                "file url drive without slash",
                "file:///C:Users",
                None,
                AddressError::MalformedFileUrl("missing slash after drive letter".into()),
            ),
            (
                "file url host no path",
                "file://server",
                None,
                AddressError::MalformedFileUrl("missing path after host".into()),
            ),
            (
                "file url host no share",
                "file://server/",
                None,
                AddressError::MalformedFileUrl("UNC file URL is missing share name".into()),
            ),
            (
                "file url truncated percent",
                "file:///C:/bad%2",
                None,
                AddressError::MalformedFileUrl("truncated percent-encoding".into()),
            ),
            (
                "file url bad hex",
                "file:///C:/bad%ZZ",
                None,
                AddressError::MalformedFileUrl("invalid hex digit in percent-encoding".into()),
            ),
            (
                "file url invalid utf8",
                "file:///C:/%FF%FE",
                None,
                AddressError::MalformedFileUrl("percent-decoded bytes are not valid UTF-8".into()),
            ),
            (
                "file url query rejected",
                "file:///C:/Users?foo=1",
                None,
                AddressError::MalformedFileUrl("query and fragment are not supported".into()),
            ),
            (
                "file url fragment rejected",
                "file:///C:/Users#top",
                None,
                AddressError::MalformedFileUrl("query and fragment are not supported".into()),
            ),
            // UNC errors & escaping above UNC share root
            (
                "unc server only",
                r"\\server",
                None,
                AddressError::IncompleteUncPath,
            ),
            (
                "unc server with trailing slash",
                r"\\server\",
                None,
                AddressError::IncompleteUncPath,
            ),
            (
                "unc bare slashes",
                r"\\",
                None,
                AddressError::IncompleteUncPath,
            ),
            (
                "unc dotdot above share root",
                r"\\server\share\..",
                None,
                AddressError::AboveUncRoot,
            ),
            (
                "unc nested dotdot above share root",
                r"\\server\share\a\..\..",
                None,
                AddressError::AboveUncRoot,
            ),
            (
                "unc file url dotdot above share root",
                "file://server/share/..",
                None,
                AddressError::AboveUncRoot,
            ),
            (
                "relative dotdot from unc root",
                "..",
                Some(&unc_root),
                AddressError::AboveUncRoot,
            ),
            (
                "relative dotdot past unc root",
                r"..\..",
                Some(&unc_sub),
                AddressError::AboveUncRoot,
            ),
            // Drive-relative
            (
                "drive relative child",
                "C:foo",
                Some(&win_cur),
                AddressError::DriveRelativePath { drive: 'C' },
            ),
            (
                "drive relative lowercase",
                "d:bar\\baz",
                Some(&win_cur),
                AddressError::DriveRelativePath { drive: 'D' },
            ),
            (
                "drive relative dotdot",
                "C:..",
                Some(&win_cur),
                AddressError::DriveRelativePath { drive: 'C' },
            ),
            // Unsupported prefixes
            (
                "extended volume prefix",
                r"\\?\Volume{1234}\",
                None,
                AddressError::UnsupportedPrefix(r"\\?\Volume{1234}\".into()),
            ),
            (
                "device namespace prefix",
                r"\\.\PhysicalDrive0",
                None,
                AddressError::UnsupportedPrefix(r"\\.\PhysicalDrive0".into()),
            ),
            // Missing base location
            (
                "relative with no base",
                "Downloads",
                None,
                AddressError::NoBaseLocation,
            ),
            (
                "dotdot with no base",
                "..",
                None,
                AddressError::NoBaseLocation,
            ),
            (
                "windows root-relative with no base",
                r"\Windows",
                None,
                AddressError::NoBaseLocation,
            ),
            (
                "windows root-relative on posix base",
                r"\Windows",
                Some(&posix_cur),
                AddressError::NoBaseLocation,
            ),
            // Illegal characters
            (
                "windows asterisk",
                r"C:\Users\a*b",
                None,
                AddressError::IllegalCharacter {
                    ch: '*',
                    segment: "a*b".into(),
                },
            ),
            (
                "windows question mark",
                r"C:\Users\what?",
                None,
                AddressError::IllegalCharacter {
                    ch: '?',
                    segment: "what?".into(),
                },
            ),
            (
                "windows angle bracket",
                r"C:\Users\a<b",
                None,
                AddressError::IllegalCharacter {
                    ch: '<',
                    segment: "a<b".into(),
                },
            ),
            (
                "windows pipe",
                r"C:\Users\a|b",
                None,
                AddressError::IllegalCharacter {
                    ch: '|',
                    segment: "a|b".into(),
                },
            ),
            (
                "windows colon in segment",
                r"C:\Users\a:b",
                None,
                AddressError::IllegalCharacter {
                    ch: ':',
                    segment: "a:b".into(),
                },
            ),
            (
                "windows embedded quote",
                r#"C:\Users\a"b"#,
                None,
                AddressError::IllegalCharacter {
                    ch: '"',
                    segment: r#"a"b"#.into(),
                },
            ),
            (
                "windows control char",
                "C:\\Users\\a\tb",
                None,
                AddressError::IllegalCharacter {
                    ch: '\t',
                    segment: "a\tb".into(),
                },
            ),
            (
                "file url decoded nul",
                "file:///C:/a%00b",
                None,
                AddressError::IllegalCharacter {
                    ch: '\0',
                    segment: "a\0b".into(),
                },
            ),
            (
                "file url decoded slash in segment",
                "file:///C:/a%2Fb",
                None,
                AddressError::IllegalCharacter {
                    ch: '/',
                    segment: "a/b".into(),
                },
            ),
            (
                "posix nul char",
                "/home/a\0b",
                None,
                AddressError::IllegalCharacter {
                    ch: '\0',
                    segment: "a\0b".into(),
                },
            ),
        ];

        for (label, input, current, expected) in cases {
            let actual = parse_address(input, *current, &test_env);
            assert_eq!(
                actual.as_ref().err(),
                Some(expected),
                "case '{label}' ({input:?}) got {actual:?}"
            );
        }
    }

    #[test]
    fn no_env_helper_rejects_env_vars_and_accepts_plain_paths() {
        let ok = parse_address(r"C:\Windows", None, &NoEnv).expect("plain path");
        assert_eq!(ok, drive('C', &["Windows"]));

        let err = parse_address(r"%TEMP%\a", None, &NoEnv).expect_err("unknown var");
        assert_eq!(err, AddressError::UnknownEnvVar("TEMP".into()));
    }
}
