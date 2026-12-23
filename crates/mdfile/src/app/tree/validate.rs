//! Pure, zero-I/O eligibility and native-component validation for Tree branches.
//!
//! # `FolderPath` UTF-8 / Win32 API limitation
//!
//! [`mdfile_core::location::FolderPath`] currently stores path segments as
//! `Vec<String>` (valid UTF-8) and formats non-verbatim native paths via
//! [`FolderPath::to_path_buf`]. Because of that representation:
//!
//! 1. Directory entries whose native filename is not valid UTF-8 (for example,
//!    unpaired UTF-16 surrogates on Windows or arbitrary non-UTF-8 bytes on
//!    Unix) cannot be represented losslessly in `FolderPath`. Converting them
//!    with `OsStr::to_string_lossy` would replace invalid units with U+FFFD and
//!    could silently target a different folder on disk. We therefore fail
//!    closed with [`IneligibleReason::LossyNativeName`].
//! 2. On Windows roots (`Drive` or `Unc`), non-verbatim paths passed to Win32
//!    APIs strip trailing dots and spaces, interpret reserved DOS device names
//!    (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, etc.), and
//!    disallow control characters or `< > : " | ? * / \`. Entries with any such
//!    component fail closed with [`IneligibleReason::UnsafeComponent`] rather
//!    than silently opening a different directory or device.
//!
//! Until `FolderPath` and `FolderReader`/`FolderWatcher` carry lossless
//! verbatim `OsString` path segments, these entries remain non-expandable in
//! Tree view.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use mdfile_core::address::is_windows_reserved_device_name;
use mdfile_core::listing::CompactEntry;
use mdfile_core::location::FolderPath;
use mdfile_core::treelist::ListingSource;
use mdshared_app::dirlist::{Kind, ReparseKind};

/// Why a visible entry cannot be armed as a live Tree branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IneligibleReason {
    /// Entry is not a directory (`Kind::File`, `Kind::Other`, etc.).
    NotAFolder,
    /// Entry carries the offline attribute; never read or watch automatically.
    Offline,
    /// Entry carries a cloud placeholder / recall-on-open / unpinned hint.
    Placeholder,
    /// Entry is a link, junction, mount point, or other reparse point.
    ReparsePoint(ReparseKind),
    /// Entry name is not valid UTF-8 (e.g. unpaired UTF-16 surrogate) and
    /// cannot be represented losslessly by [`FolderPath`].
    LossyNativeName,
    /// Entry name is empty, multi-component, `.`/`..`, contains illegal or
    /// control characters, or relies on Windows verbatim-only syntax (trailing
    /// dot/space or reserved DOS device name).
    UnsafeComponent,
}

/// Validated child target ready to construct a branch [`FolderPath`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedChild {
    pub(crate) folder: FolderPath,
    pub(crate) native_path: PathBuf,
}

/// Checks whether a [`ListingSource`] bound directory agrees with `expected`.
///
/// Sources returning `None` opt out of automatic binding verification (as
/// documented on [`ListingSource::directory`]); sources returning `Some(dir)`
/// must match `expected` by exact native `Path` component equality.
pub(crate) fn source_matches_directory(source: &dyn ListingSource, expected: &Path) -> bool {
    source.directory().is_none_or(|bound| bound == expected)
}

/// Returns `Some(name)` iff `name` parses as exactly one [`Component::Normal`]
/// equal to `name` itself (no separators, prefixes, `.`, `..`, or empty names).
pub(crate) fn single_normal_name(name: &OsStr) -> Option<&OsStr> {
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(component)), None) if component == name => Some(component),
        _ => None,
    }
}

/// Validates a borrowed [`CompactEntry`] inside `parent_folder` / `parent_path`
/// without performing any filesystem I/O.
pub(crate) fn validate_entry_for_expansion(
    parent_folder: &FolderPath,
    parent_path: &Path,
    entry: CompactEntry<'_>,
) -> Result<ValidatedChild, IneligibleReason> {
    // Check reparse before Kind::Folder because directory junctions and links
    // are often reported with Kind::Other + ReparseKind::DirectoryLink/Link.
    if entry.attributes.reparse != ReparseKind::None {
        return Err(IneligibleReason::ReparsePoint(entry.attributes.reparse));
    }
    if entry.kind != Kind::Folder {
        return Err(IneligibleReason::NotAFolder);
    }
    if entry.attributes.offline {
        return Err(IneligibleReason::Offline);
    }
    if entry.attributes.placeholder {
        return Err(IneligibleReason::Placeholder);
    }

    let Some(normal_os) = single_normal_name(entry.name) else {
        return Err(IneligibleReason::UnsafeComponent);
    };

    // Fail closed on unpaired UTF-16 surrogates / non-UTF-8 bytes so we never
    // lossily target a different folder via U+FFFD replacement.
    let Some(segment) = normal_os.to_str() else {
        return Err(IneligibleReason::LossyNativeName);
    };

    if !is_safe_segment_for_root(parent_folder, segment) {
        return Err(IneligibleReason::UnsafeComponent);
    }

    let child_folder = parent_folder.join_segment(segment);
    let native_path = child_folder.to_path_buf();
    let expected_joined = parent_path.join(normal_os);

    // Belt-and-suspenders round-trip verification: exact component equality,
    // exact parent identity, and exact lossless leaf OsStr identity.
    if native_path != expected_joined
        || native_path.parent() != Some(parent_path)
        || native_path.file_name() != Some(normal_os)
    {
        return Err(IneligibleReason::UnsafeComponent);
    }

    Ok(ValidatedChild {
        folder: child_folder,
        native_path,
    })
}

/// Looks up `target_path` in `parent_source` by exact native path and validates
/// the matching [`CompactEntry`] for Tree expansion.
pub(crate) fn lookup_and_validate_child(
    parent_folder: &FolderPath,
    parent_path: &Path,
    parent_source: &dyn ListingSource,
    target_path: &Path,
) -> Result<Option<ValidatedChild>, IneligibleReason> {
    if !source_matches_directory(parent_source, parent_path) {
        return Ok(None);
    }
    if target_path
        .components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(IneligibleReason::UnsafeComponent);
    }
    let Some(leaf) = target_path.file_name() else {
        return Err(IneligibleReason::UnsafeComponent);
    };
    let Some(expected_leaf) = single_normal_name(leaf) else {
        return Err(IneligibleReason::UnsafeComponent);
    };
    if target_path.parent() != Some(parent_path) {
        return Ok(None);
    }

    let lookup_path = parent_path.join(expected_leaf);
    let Some(local_row) = parent_source.row_of(&lookup_path) else {
        return Ok(None);
    };
    let Some(entry) = parent_source.entry(local_row) else {
        return Ok(None);
    };

    // Exact lossless case-sensitive component match against the parent row.
    if entry.name != expected_leaf {
        return Ok(None);
    }

    validate_entry_for_expansion(parent_folder, parent_path, entry).map(Some)
}

fn is_safe_segment_for_root(parent_folder: &FolderPath, segment: &str) -> bool {
    if segment.is_empty() || segment == "." || segment == ".." || segment.contains('\0') {
        return false;
    }

    if parent_folder.is_windows() {
        // Non-verbatim Win32 APIs strip trailing dots/spaces and redirect DOS
        // device names, which would silently target another folder or device.
        if segment.ends_with('.') || segment.ends_with(' ') {
            return false;
        }
        if is_windows_reserved_device_name(segment) {
            return false;
        }
        if segment.chars().any(|ch| {
            ch < '\x20' || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\')
        }) {
            return false;
        }
    } else if segment.contains('/') {
        return false;
    }

    true
}
