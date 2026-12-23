//! The planning pass: walk the sources once, resolve identities, find conflicts,
//! check free space, names and features — and write nothing (PLAN §5.4).
//!
//! Identity, not path strings, decides whether a destination is a source's own
//! self or sits inside it: the planner compares volume and file ids, so a copy
//! onto itself or into its own subfolder is refused even through a mapped drive,
//! `subst`, a junction, a hard link or a UNC path. A child already covered by a
//! selected parent is dropped from the plan, whichever was selected first. Where
//! files have no identity (FAT32, exFAT, some network paths), moves away from the
//! volume are refused; plain copies go ahead, and the path Windows resolves
//! ([`Fs::final_path`]) answers whether the destination is the source.
//!
//! Known gap: a copy onto a volume without sparse files or compression grows to its
//! full size. The free-space check counts that full size; nothing reports the change.
//!
//! Review §6's execution-time rules live in the runner, not here: planning cannot
//! prevent a directory being exchanged for a junction while a conflict dialog is
//! open, so every step records the identities it planned against and the runner
//! revalidates them before acting.

use super::fs::{
    Attrs, DirEntry, FileIdentity, FileInfo, Fs, Reparse, Times, VolumeCaps, VolumeId, VolumeInfo,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

/// The longest a single name component may be (Windows' 255); the keep-both
/// suffix must never push a name past it (PLAN §5.4).
pub const MAX_NAME_CHARS: usize = 255;

/// The most `Keep both` suffix attempts before giving a name up.
pub(super) const MAX_SUFFIX_ATTEMPTS: u32 = 1_000;

/// What the caller asked for. Paths are native; names are single components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Copy the sources into the destination directory.
    Copy {
        sources: Vec<PathBuf>,
        destination_dir: PathBuf,
    },
    /// Move the sources into the destination directory. Same-volume sources
    /// become renames; cross-volume sources go through the verified
    /// copy-flush-verify-delete flow.
    Move {
        sources: Vec<PathBuf>,
        destination_dir: PathBuf,
    },
    /// Rename one entry within its directory (case-only renames included).
    Rename { path: PathBuf, new_name: String },
    /// Create one new folder.
    NewFolder { parent: PathBuf, name: String },
    /// Send the items to the Recycle Bin. What it does not take stays where it is.
    Recycle { items: Vec<PathBuf> },
}

impl Request {
    /// The kind tag this request writes into the journal header.
    pub fn kind(&self) -> super::OpKind {
        match self {
            Request::Copy { .. } => super::OpKind::Copy,
            Request::Move { .. } => super::OpKind::Move,
            Request::Rename { .. } => super::OpKind::Rename,
            Request::NewFolder { .. } => super::OpKind::NewFolder,
            Request::Recycle { .. } => super::OpKind::Recycle,
        }
    }

    fn sources(&self) -> Vec<PathBuf> {
        match self {
            Request::Copy { sources, .. } | Request::Move { sources, .. } => sources.clone(),
            Request::Rename { path, .. } => vec![path.clone()],
            Request::NewFolder { parent, .. } => vec![parent.clone()],
            Request::Recycle { items } => items.clone(),
        }
    }
}

/// One unit of work the runner executes, in order. Every step that reads a
/// source or writes beside an existing parent records the identities it planned
/// against; the runner revalidates them at execution time (review §6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Create a destination directory (parents before children).
    /// `parent_identity` is what the parent was at planning time: `Some` when
    /// the parent already existed (a merged folder), `None` when the parent is
    /// created by this same plan and so is the runner's own work.
    CreateDir {
        path: PathBuf,
        parent_identity: Option<FileIdentity>,
    },
    /// Copy one file to a destination on another volume. `verify` is true for a
    /// move: the runner confirms the flushed copy against the unchanged source
    /// before the source may be deleted. `parent_identity` is the destination
    /// parent as planned, revalidated at execution (review §6).
    CopyFile {
        source: PathBuf,
        source_identity: Option<FileIdentity>,
        destination: PathBuf,
        parent_identity: Option<FileIdentity>,
        size: u64,
        verify: bool,
    },
    /// Rename without replacing (a same-volume move, or a rename request). A
    /// case-only rename through an intermediate name is two of these; both are
    /// journalled (PLAN §5.4). `parent_identity` is the shared directory as
    /// planned.
    Rename {
        from: PathBuf,
        source_identity: Option<FileIdentity>,
        to: PathBuf,
        parent_identity: Option<FileIdentity>,
    },
    /// Apply a directory's recorded times and attributes after its contents are
    /// in place.
    ApplyDirTimes {
        path: PathBuf,
        times: Times,
        attrs: Attrs,
    },
    /// Delete one moved file source: hold it, confirm it is still the file the
    /// copy was verified against (identity and content), journal the
    /// permission and flush, then delete through the verified hold. The
    /// planned identity rides on the step; the runner supplies the verified
    /// fingerprint at execution time.
    DeleteSource {
        source: PathBuf,
        source_identity: Option<FileIdentity>,
    },
    /// Remove a directory once everything planned has left it and it is empty.
    /// A child that appeared during the move survives. `times` and `attrs` are the
    /// folder's own from before the operation: emptying it moves its modified date,
    /// so the ones undo gives back are read while planning.
    RemoveDirIfEmpty {
        path: PathBuf,
        times: Times,
        attrs: Attrs,
    },
    /// Send one item, with all it holds, to the Recycle Bin of its volume.
    Recycle {
        /// The item's real path, links and `subst` drives resolved.
        source: PathBuf,
        source_identity: FileIdentity,
        /// Everything in it, for the bin's quota.
        size: u64,
        /// A file's modified date, to see on restoring whether it changed in the bin.
        /// `None` for a folder.
        modified: Option<i64>,
    },
    /// Put a new file in an old one's place, as the owner chose to: the old one is renamed to
    /// `backup`, then the new one to `destination`, and neither ever over anything. See
    /// [`super::replace`].
    Replace {
        /// Where the new file is from.
        source: PathBuf,
        source_identity: Option<FileIdentity>,
        destination: PathBuf,
        parent_identity: Option<FileIdentity>,
        /// The new file's copy beside `destination`, made by the step before this one.
        /// `None` for a move on one volume, which renames the source itself.
        temporary: Option<PathBuf>,
        old: Replaced,
        /// The old file's name from then on, in its own folder. A [`Step::Recycle`] at the
        /// plan's end sends it to the bin, where there can be one.
        backup: PathBuf,
    },
}

/// The file that a [`Step::Replace`] is to replace, as it was when the owner was asked.
/// Anything else that has its name by then is left alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    /// Its path with its own capitals: the new file's name may differ in them.
    pub path: PathBuf,
    pub identity: Option<FileIdentity>,
    pub size: u64,
    pub modified: i64,
}

impl Step {
    /// The step's own destination-side path, for subtree pruning by conflict
    /// decision.
    pub fn primary_path(&self) -> &Path {
        match self {
            Step::CreateDir { path, .. }
            | Step::ApplyDirTimes { path, .. }
            | Step::RemoveDirIfEmpty { path, .. } => path,
            Step::CopyFile { destination, .. } | Step::Replace { destination, .. } => destination,
            Step::Rename { to, .. } => to,
            Step::DeleteSource { source, .. } | Step::Recycle { source, .. } => source,
        }
    }

    /// The step's source-side path, when it works on the source tree (a move's
    /// deletions and folder removals).
    pub fn source_side_path(&self) -> Option<&Path> {
        match self {
            Step::DeleteSource { source, .. } | Step::RemoveDirIfEmpty { path: source, .. } => {
                Some(source)
            }
            _ => None,
        }
    }

    /// True when this step works inside `root` on the destination side. The
    /// runner prunes skipped subtrees with [`Step::inside`] and
    /// [`Step::source_side_path`] together.
    pub fn inside(&self, root: &Path) -> bool {
        match self {
            Step::CreateDir { path, .. }
            | Step::ApplyDirTimes { path, .. }
            | Step::CopyFile {
                destination: path, ..
            }
            | Step::Replace {
                destination: path, ..
            }
            | Step::Rename { to: path, .. }
            | Step::RemoveDirIfEmpty { path, .. } => path.starts_with(root),
            Step::DeleteSource { .. } | Step::Recycle { .. } => false,
        }
    }

    /// Rewrite destination-side paths that live under `old_prefix` to sit under
    /// `new_prefix` (a keep-both decision that renamed the subtree's root).
    /// A rewritten step whose PARENT DIRECTORY moved (a child of the renamed
    /// root) also drops its planned parent identity: the fresh parent is
    /// this plan's own work, and the runner revalidates such parents against
    /// the folders it created. A step whose own NAME moved inside the same
    /// parent keeps its parent identity: the parent is exactly the one the
    /// plan recorded, and a resumed step revalidates against it. Returns
    /// false when the step changed nowhere.
    pub fn retarget(&mut self, old_prefix: &Path, new_prefix: &Path) -> bool {
        fn swap(path: &mut PathBuf, old_prefix: &Path, new_prefix: &Path) -> bool {
            if !path.starts_with(old_prefix) {
                return false;
            }
            let tail = path.strip_prefix(old_prefix).unwrap_or(path).to_path_buf();
            // The path may BE the prefix (a keep-both rewrote the step's own
            // destination): joining an empty tail would leave a trailing
            // separator, and a parent() of that is the file itself.
            let parent_changed = !tail.as_os_str().is_empty();
            *path = if parent_changed {
                new_prefix.join(tail)
            } else {
                new_prefix.to_path_buf()
            };
            parent_changed
        }
        match self {
            Step::CreateDir {
                path,
                parent_identity,
            } => {
                let moved = swap(path, old_prefix, new_prefix);
                if moved {
                    *parent_identity = None;
                }
                moved
            }
            Step::ApplyDirTimes { path, .. } => swap(path, old_prefix, new_prefix),
            Step::CopyFile {
                destination,
                parent_identity,
                ..
            } => {
                let moved = swap(destination, old_prefix, new_prefix);
                if moved {
                    *parent_identity = None;
                }
                moved
            }
            Step::Rename {
                to,
                parent_identity,
                ..
            } => {
                let moved = swap(to, old_prefix, new_prefix);
                if moved {
                    *parent_identity = None;
                }
                moved
            }
            Step::RemoveDirIfEmpty { path, .. } => swap(path, old_prefix, new_prefix),
            Step::Replace {
                destination,
                parent_identity,
                temporary,
                old,
                backup,
                ..
            } => {
                let moved = swap(destination, old_prefix, new_prefix);
                if moved {
                    *parent_identity = None;
                    for path in [&mut old.path, backup].into_iter().chain(temporary) {
                        swap(path, old_prefix, new_prefix);
                    }
                }
                moved
            }
            Step::DeleteSource { .. } | Step::Recycle { .. } => false,
        }
    }

    pub(super) fn to_json(&self) -> Result<String, super::journal::NameNotRepresentable> {
        Ok(match self {
            Step::CreateDir {
                path,
                parent_identity,
            } => format!(
                "{{\"t\":\"mk\",\"path\":{},\"parent\":{}}}",
                json_path(path)?,
                identity_field(*parent_identity)
            ),
            Step::CopyFile {
                source,
                source_identity,
                destination,
                parent_identity,
                size,
                verify,
            } => format!(
                "{{\"t\":\"cp\",\"src\":{},\"srcid\":{},\"dst\":{},\"dstparent\":{},\"size\":{},\"verify\":{}}}",
                json_path(source)?,
                identity_field(*source_identity),
                json_path(destination)?,
                identity_field(*parent_identity),
                size,
                verify
            ),
            Step::Rename {
                from,
                source_identity,
                to,
                parent_identity,
            } => format!(
                "{{\"t\":\"rn\",\"from\":{},\"srcid\":{},\"to\":{},\"dstparent\":{}}}",
                json_path(from)?,
                identity_field(*source_identity),
                json_path(to)?,
                identity_field(*parent_identity)
            ),
            Step::ApplyDirTimes { path, times, attrs } => format!(
                "{{\"t\":\"mt\",\"path\":{},\"created\":{},\"modified\":{},\"attrs\":{}}}",
                json_path(path)?,
                times.created,
                times.modified,
                attrs.only(Attrs::KEPT_BY_FOLDERS).bits()
            ),
            Step::DeleteSource {
                source,
                source_identity,
            } => {
                format!(
                    "{{\"t\":\"del\",\"src\":{},\"srcid\":{}}}",
                    json_path(source)?,
                    identity_field(*source_identity)
                )
            }
            Step::RemoveDirIfEmpty { path, times, attrs } => format!(
                "{{\"t\":\"rmdir\",\"path\":{},\"created\":{},\"modified\":{},\"attrs\":{}}}",
                json_path(path)?,
                times.created,
                times.modified,
                attrs.only(Attrs::KEPT_BY_FOLDERS).bits()
            ),
            Step::Recycle {
                source,
                source_identity,
                size,
                modified,
            } => format!(
                "{{\"t\":\"bin\",\"src\":{},\"srcid\":{},\"size\":{},\"modified\":{}}}",
                json_path(source)?,
                identity_field(Some(*source_identity)),
                size,
                modified.map_or_else(|| "null".to_string(), |time| time.to_string())
            ),
            Step::Replace {
                source,
                source_identity,
                destination,
                parent_identity,
                temporary,
                old,
                backup,
            } => format!(
                "{{\"t\":\"rp\",\"src\":{},\"srcid\":{},\"dst\":{},\"dstparent\":{},\"tmp\":{},\"old\":{},\"oldid\":{},\"oldsize\":{},\"oldtime\":{},\"bak\":{}}}",
                json_path(source)?,
                identity_field(*source_identity),
                json_path(destination)?,
                identity_field(*parent_identity),
                match temporary {
                    Some(path) => json_path(path)?,
                    None => "null".to_string(),
                },
                json_path(&old.path)?,
                identity_field(old.identity),
                old.size,
                old.modified,
                json_path(backup)?
            ),
        })
    }

    /// Parse one step object as [`Step::to_json`] wrote it.
    pub fn from_json(json: &str) -> Option<Step> {
        let kind = super::journal::field_str_public(json, "t")?;
        let path = |key: &str| super::journal::field_str_public(json, key).map(PathBuf::from);
        let times = || {
            Some(Times {
                created: super::journal::field_i64_public(json, "created")?,
                modified: super::journal::field_i64_public(json, "modified")?,
            })
        };
        let attrs =
            || Attrs::folder_bits(super::journal::field_u64_public(json, "attrs").unwrap_or(0));
        match kind.as_str() {
            "mk" => Some(Step::CreateDir {
                path: path("path")?,
                parent_identity: super::journal::field_identity_public(json, "parent"),
            }),
            "cp" => Some(Step::CopyFile {
                source: path("src")?,
                source_identity: super::journal::field_identity_public(json, "srcid"),
                destination: path("dst")?,
                parent_identity: super::journal::field_identity_public(json, "dstparent"),
                size: super::journal::field_u64_public(json, "size")?,
                verify: super::journal::field_bool_public(json, "verify")?,
            }),
            "rn" => Some(Step::Rename {
                from: path("from")?,
                source_identity: super::journal::field_identity_public(json, "srcid"),
                to: path("to")?,
                parent_identity: super::journal::field_identity_public(json, "dstparent"),
            }),
            "mt" => Some(Step::ApplyDirTimes {
                path: path("path")?,
                times: times()?,
                attrs: attrs(),
            }),
            "del" => Some(Step::DeleteSource {
                source: path("src")?,
                source_identity: super::journal::field_identity_public(json, "srcid"),
            }),
            "rmdir" => Some(Step::RemoveDirIfEmpty {
                path: path("path")?,
                times: times()?,
                attrs: attrs(),
            }),
            "bin" => Some(Step::Recycle {
                source: path("src")?,
                source_identity: super::journal::field_identity_public(json, "srcid")?,
                size: super::journal::field_u64_public(json, "size")?,
                modified: super::journal::field_i64_public(json, "modified"),
            }),
            "rp" => Some(Step::Replace {
                source: path("src")?,
                source_identity: super::journal::field_identity_public(json, "srcid"),
                destination: path("dst")?,
                parent_identity: super::journal::field_identity_public(json, "dstparent"),
                temporary: path("tmp"),
                old: Replaced {
                    path: path("old")?,
                    identity: super::journal::field_identity_public(json, "oldid"),
                    size: super::journal::field_u64_public(json, "oldsize")?,
                    modified: super::journal::field_i64_public(json, "oldtime")?,
                },
                backup: path("bak")?,
            }),
            _ => None,
        }
    }
}

fn json_path(path: &Path) -> Result<String, super::journal::NameNotRepresentable> {
    super::journal::path_to_json(path)
}

/// JSON for an optional identity: `null` or the identity object.
fn identity_field(identity: Option<FileIdentity>) -> String {
    match identity {
        Some(identity) => super::journal::identity_json_public(identity),
        None => "null".to_string(),
    }
}

/// Why one item was refused before anything was written. Refused items are
/// listed, never silently discarded (PLAN §5.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A reparse point this slice does not copy: never traversed
    /// automatically, skipped and listed.
    Reparse(Reparse),
    /// A cloud placeholder. Only an intentional copy of its contents may
    /// download it; planning never does.
    PlaceholderNeverDownloaded,
    /// The destination cannot represent the file's alternate streams and this
    /// is a move: the move stops rather than lose them.
    StreamsNotStorable,
    /// An EFS-encrypted file whose destination cannot keep encryption. The
    /// source stays; the file never silently becomes plain text.
    EncryptionNotStorable,
    /// The volume cannot compare identities, so a destructive step cannot be
    /// proven safe.
    IdentityUnknownDestructive,
    /// The destination is the source, or lies inside it, proven by identity.
    DestinationInsideSource,
    /// Two selected sources overlap; the nested one is covered by its parent.
    CoveredBySelectedParent { parent: PathBuf },
    /// The folder itself carries alternate streams, which creating a folder
    /// cannot copy, and this is a move: the folder stays rather than lose them.
    FolderStreamsNotCopied,
    /// The destination already has a link of this folder's name. Merging would
    /// write into whatever it points at.
    DestinationIsLink,
    /// The name is not valid Unicode: no path mdfile can write down reaches it.
    NameNotUnicode,
    /// The file is larger than the destination volume can hold in one file.
    TooLargeForVolume,
    /// The Recycle Bin would not, or might not, take it. It stays; deleting it for good
    /// is a different request with its own question (PLAN §3.8).
    NotRecyclable(NotRecyclable),
}

/// Why an item is not sent to the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotRecyclable {
    /// The volume has no bin.
    NoBin,
    /// The bin is turned off there.
    BinOff,
    /// Larger than everything the bin may hold.
    TooLarge { size: u64, capacity: u64 },
    /// More than what is left of the bin. Windows would make room by deleting what has
    /// been in it longest, for good.
    NoRoom { size: u64, room: u64 },
    /// A link: whether the bin takes the link or what it leads to is not established.
    Link,
    /// A cloud placeholder, or a folder with one in it: its content is not on this PC.
    Placeholder,
    /// A folder that a cloud service looks after, or one with such a folder in it.
    /// Looking into it could make the service fetch what it should show.
    CloudFolder,
    /// A whole volume.
    Volume,
    /// In a Recycle Bin already.
    InTheBin,
    /// Not at its place any more.
    Gone,
    /// Something needed to answer could not be read.
    Unclear(String),
}

impl NotRecyclable {
    fn reason(&self) -> String {
        match self {
            NotRecyclable::NoBin => "this drive has no Recycle Bin".to_string(),
            NotRecyclable::BinOff => "the Recycle Bin is turned off on this drive".to_string(),
            NotRecyclable::TooLarge { size, capacity } => {
                format!("it has {size} bytes, and the Recycle Bin holds {capacity} at most")
            }
            NotRecyclable::NoRoom { size, room } => {
                format!("it has {size} bytes, and the Recycle Bin has room for {room} more")
            }
            NotRecyclable::Link => "it is a link".to_string(),
            NotRecyclable::Placeholder => {
                "it is, or holds, a cloud file that is not on this PC".to_string()
            }
            NotRecyclable::CloudFolder => {
                "it is, or holds, a cloud service's folder, which mdfile does not look into"
                    .to_string()
            }
            NotRecyclable::Volume => "it is a whole drive".to_string(),
            NotRecyclable::InTheBin => "it is in a Recycle Bin already".to_string(),
            NotRecyclable::Gone => "it is no longer there".to_string(),
            NotRecyclable::Unclear(what) => format!("it is not clear that this can work: {what}"),
        }
    }
}

impl Refusal {
    /// Short, plain reason text for the outcome's report.
    pub fn reason(&self) -> String {
        match self {
            Refusal::Reparse(reparse) => format!(
                "not copied: {} reparse points are never traversed automatically",
                match reparse {
                    Reparse::Symlink => "symbolic link",
                    Reparse::Junction => "junction",
                    Reparse::Placeholder => "placeholder",
                    Reparse::Other => "unknown",
                }
            ),
            Refusal::PlaceholderNeverDownloaded => {
                "not copied: cloud placeholders are never downloaded by planning".to_string()
            }
            Refusal::StreamsNotStorable => {
                "not moved: the destination cannot keep this file's alternate streams".to_string()
            }
            Refusal::EncryptionNotStorable => {
                "not moved: the destination cannot keep this file's encryption".to_string()
            }
            Refusal::IdentityUnknownDestructive => {
                "refused: this volume cannot prove file identities".to_string()
            }
            Refusal::DestinationInsideSource => {
                "refused: the destination is the source or lies inside it".to_string()
            }
            Refusal::CoveredBySelectedParent { parent } => format!(
                "dropped: covered by another selected folder {}",
                parent.display()
            ),
            Refusal::FolderStreamsNotCopied => {
                "not moved: this folder has alternate streams of its own, which cannot be moved"
                    .to_string()
            }
            Refusal::DestinationIsLink => {
                "refused: a link of this name already exists at the destination".to_string()
            }
            Refusal::NameNotUnicode => {
                "refused: the name has characters mdfile cannot record".to_string()
            }
            Refusal::TooLargeForVolume => {
                "refused: the destination's file system cannot hold a file this large".to_string()
            }
            Refusal::NotRecyclable(why) => {
                format!("not sent to the Recycle Bin: {}", why.reason())
            }
        }
    }
}

/// A refused item: where it was, and why nothing was written for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedItem {
    pub path: PathBuf,
    pub refusal: Refusal,
}

/// A destination name that is already taken, found in the planning pass and
/// asked once (PLAN §3.8: conflicts are found before anything conflicting is
/// touched). `source` is the selected source root the conflicting item came
/// from, so a decision can prune (or keep-both) the whole subtree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub destination: PathBuf,
    pub source: PathBuf,
    /// What has the name, where the volume can say.
    pub existing_identity: Option<FileIdentity>,
    pub existing_size: u64,
    /// With its size, what the owner is shown. A file that differs from it later is not
    /// replaced.
    pub existing_modified: i64,
    pub existing_is_dir: bool,
    pub incoming_size: u64,
    pub incoming_modified: i64,
    pub incoming_is_dir: bool,
}

impl Conflict {
    fn new(destination: &Path, existing: &FileInfo, source: &Path, incoming: &FileInfo) -> Self {
        Conflict {
            destination: destination.to_path_buf(),
            source: source.to_path_buf(),
            existing_identity: existing.identity,
            existing_size: existing.size,
            existing_modified: existing.times.modified,
            existing_is_dir: existing.is_dir(),
            incoming_size: incoming.size,
            incoming_modified: incoming.times.modified,
            incoming_is_dir: incoming.is_dir(),
        }
    }
}

/// What to do with a conflict. `Replace` is for a copy or a move, and for two files: see
/// [`super::replace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Skip,
    KeepBoth,
    Replace,
}

/// The caller's answers, asked once over the whole plan (PLAN §3.8).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Decisions {
    pub default: Option<ConflictChoice>,
    pub per_destination: std::collections::BTreeMap<PathBuf, ConflictChoice>,
    /// For a resumed delete to the Recycle Bin: send more to a drive where an item went
    /// missing. Without the owner's word nothing goes there.
    pub trust_bin_again: bool,
    /// Volumes where an earlier delete to the Recycle Bin lost sight of an item
    /// ([`Outcome::untrusted_bins`](super::run::Outcome::untrusted_bins)): nothing is sent
    /// there, unless `trust_bin_again` says so.
    pub untrusted_bins: std::collections::BTreeSet<VolumeId>,
}

impl Decisions {
    pub fn for_destination(&self, destination: &Path) -> Option<ConflictChoice> {
        self.per_destination
            .get(destination)
            .copied()
            .or(self.default)
    }
}

/// Why a plan could not be built. Nothing has been written when this returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    Io(String),
    SourceMissing(PathBuf),
    DestinationNotADirectory(PathBuf),
    SourceIsDestination(PathBuf),
    NameTooLong(PathBuf),
    /// A new name that is not one plain name: it would reach another folder, a
    /// stream of another file, or a name other programs cannot open.
    NameNotAllowed(String),
    NotEnoughSpace {
        needed: u64,
        free: u64,
    },
    NameNotRepresentable(PathBuf),
    EmptySources,
    RenameTargetMissing(PathBuf),
    RenameNameUnchanged,
    NewFolderNameTaken(PathBuf),
    NewFolderParentMissing(PathBuf),
}

impl core::fmt::Display for PlanError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            PlanError::Io(what) => write!(f, "planning read failed: {what}"),
            PlanError::SourceMissing(path) => write!(f, "source missing: {}", path.display()),
            PlanError::DestinationNotADirectory(path) => {
                write!(f, "destination is not a folder: {}", path.display())
            }
            PlanError::SourceIsDestination(path) => write!(
                f,
                "the source and the destination are the same file: {}",
                path.display()
            ),
            PlanError::NameTooLong(path) => write!(
                f,
                "name would exceed {} characters: {}",
                MAX_NAME_CHARS,
                path.display()
            ),
            PlanError::NameNotAllowed(name) => {
                write!(f, "Windows does not allow the name \"{name}\"")
            }
            PlanError::NotEnoughSpace { needed, free } => {
                write!(f, "not enough space: need {needed} bytes, {free} free")
            }
            PlanError::NameNotRepresentable(path) => write!(
                f,
                "a name on this path cannot be journalled losslessly yet: {}",
                path.display()
            ),
            PlanError::EmptySources => write!(f, "no sources were given"),
            PlanError::RenameTargetMissing(path) => {
                write!(f, "nothing to rename at {}", path.display())
            }
            PlanError::RenameNameUnchanged => write!(f, "the name is unchanged"),
            PlanError::NewFolderNameTaken(path) => {
                write!(f, "a folder of that name exists: {}", path.display())
            }
            PlanError::NewFolderParentMissing(path) => {
                write!(f, "parent folder missing: {}", path.display())
            }
        }
    }
}

impl From<io::Error> for PlanError {
    fn from(error: io::Error) -> Self {
        PlanError::Io(error.to_string())
    }
}

impl From<super::journal::NameNotRepresentable> for PlanError {
    fn from(_: super::journal::NameNotRepresentable) -> Self {
        // The engine reports the exact path through the journal writer's own
        // error when the plan is written; planning fails closed here.
        PlanError::NameNotRepresentable(PathBuf::new())
    }
}

/// A loss a copy accepts and reports: the destination cannot represent part
/// of the file, the copy proceeds without it, and the plan says so. A move is
/// refused instead (nothing is discarded silently, PLAN §5.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loss {
    pub path: PathBuf,
    pub reason: String,
}

/// The built plan: ordered steps, the conflicts to ask once, and the items
/// refused with reasons. Nothing has been written to the disk yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub kind: super::OpKind,
    pub steps: Vec<Step>,
    pub conflicts: Vec<Conflict>,
    pub refused: Vec<RefusedItem>,
    /// Losses the copy accepts and reports (streams the destination volume
    /// cannot hold).
    pub losses: Vec<Loss>,
    /// Total logical bytes the destination volume must hold (sparse and
    /// compressed files at their full size: an expansion must fit).
    pub total_bytes: u64,
    /// The destination volume's free bytes at planning time (an estimate).
    pub free_bytes: u64,
    pub destination_volume: VolumeId,
}

impl Plan {
    /// True when nothing in the plan writes anywhere (all items refused).
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// The planner. Every call it makes goes through [`Fs`]. It asks once per folder,
/// and once per file only where the destination cannot hold named streams, which an
/// enumeration does not report (review §11).
pub struct Planner<'a> {
    pub(super) fs: &'a mut dyn Fs,
}

impl<'a> Planner<'a> {
    pub fn new(fs: &'a mut dyn Fs) -> Self {
        Planner { fs }
    }

    /// Build the plan for one request.
    pub fn plan(&mut self, request: &Request) -> Result<Plan, PlanError> {
        // Names must round-trip the journal losslessly before anything else;
        // a Rust `String` always does, Windows paths may not. A delete refuses only the
        // item itself.
        let item_by_item = matches!(request, Request::Recycle { .. });
        for source in request.sources() {
            if !item_by_item && !is_lossless_path(&source) {
                return Err(PlanError::NameNotRepresentable(source));
            }
        }
        match request {
            Request::Copy {
                sources,
                destination_dir,
            } => self.plan_copy_or_move(sources, destination_dir, Mode::Copy),
            Request::Move {
                sources,
                destination_dir,
            } => self.plan_copy_or_move(sources, destination_dir, Mode::Move),
            Request::Rename { path, new_name } => self.plan_rename(path, new_name),
            Request::NewFolder { parent, name } => self.plan_new_folder(parent, name),
            Request::Recycle { items } => self.plan_recycle(items),
        }
    }

    fn plan_rename(&mut self, path: &Path, new_name: &str) -> Result<Plan, PlanError> {
        let info = self.fs.stat(path).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => PlanError::RenameTargetMissing(path.to_path_buf()),
            _ => PlanError::Io(error.to_string()),
        })?;
        if name_units(new_name) > MAX_NAME_CHARS {
            return Err(PlanError::NameTooLong(path.to_path_buf()));
        }
        let dir =
            parent_of(path).ok_or_else(|| PlanError::RenameTargetMissing(path.to_path_buf()))?;
        let parent_identity = self.fs.stat(dir).ok().and_then(|info| info.identity);
        let old_name = leaf_name(path)?;
        if old_name == new_name {
            return Err(PlanError::RenameNameUnchanged);
        }
        check_new_name(new_name)?;
        let target = dir.join(new_name);
        if !is_lossless_path(&target) {
            return Err(PlanError::NameNotRepresentable(target));
        }
        // The folder answers for the volume: the target does not exist yet.
        let volume = self.fs.volume(dir)?;
        let mut conflicts = Vec::new();
        let mut steps = Vec::new();
        let existing = self.fs.stat(&target).ok();
        // A case-only rename of the entry onto itself is a rename, not a
        // conflict; anything else at the target is one (review §6). The volume
        // decides which letters fold together ("Ödev" and "ödev" do on NTFS), so
        // the proof is that the new name already reaches this very entry.
        let same_entry = old_name.to_lowercase() == new_name.to_lowercase()
            && existing
                .as_ref()
                .is_some_and(|existing| match (existing.identity, info.identity) {
                    (Some(existing), Some(own)) => existing == own,
                    _ => !volume.caps.case_sensitive_dirs,
                });
        if !same_entry && let Some(existing) = existing {
            conflicts.push(Conflict::new(&target, &existing, path, &info));
        }
        if same_entry {
            // A unique intermediate name, then the final name; both steps are
            // journalled (PLAN §5.4).
            let mut attempt = 2u32;
            let intermediate = loop {
                let candidate_name = format!("{old_name} (renaming {attempt})");
                // A suffix must never push a name past the component limit
                // (PLAN §5.4); longer attempts are longer still.
                if name_units(&candidate_name) > MAX_NAME_CHARS {
                    return Err(PlanError::NameTooLong(path.to_path_buf()));
                }
                if attempt > MAX_SUFFIX_ATTEMPTS {
                    return Err(PlanError::Io(format!(
                        "no free intermediate name for the case-only rename of {}",
                        path.display()
                    )));
                }
                attempt += 1;
                let candidate = dir.join(&candidate_name);
                if self.fs.stat(&candidate).is_err() {
                    break candidate;
                }
            };
            steps.push(Step::Rename {
                from: path.to_path_buf(),
                source_identity: info.identity,
                to: intermediate.clone(),
                parent_identity,
            });
            steps.push(Step::Rename {
                from: intermediate,
                source_identity: info.identity,
                to: target,
                parent_identity,
            });
        } else {
            steps.push(Step::Rename {
                from: path.to_path_buf(),
                source_identity: info.identity,
                to: target,
                parent_identity,
            });
        }
        Ok(Plan {
            kind: super::OpKind::Rename,
            steps,
            conflicts,
            refused: Vec::new(),
            losses: Vec::new(),
            total_bytes: 0,
            free_bytes: volume.free_bytes,
            destination_volume: volume.id,
        })
    }

    fn plan_new_folder(&mut self, parent: &Path, name: &str) -> Result<Plan, PlanError> {
        let parent_info = self.fs.stat(parent).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => PlanError::NewFolderParentMissing(parent.to_path_buf()),
            _ => PlanError::Io(error.to_string()),
        })?;
        if !parent_info.is_dir() {
            return Err(PlanError::NewFolderParentMissing(parent.to_path_buf()));
        }
        if name_units(name) > MAX_NAME_CHARS {
            return Err(PlanError::NameTooLong(parent.to_path_buf()));
        }
        check_new_name(name)?;
        let target = parent.join(name);
        if !is_lossless_path(&target) {
            return Err(PlanError::NameNotRepresentable(target));
        }
        let volume = self.fs.volume(parent)?;
        let mut conflicts = Vec::new();
        if let Ok(existing) = self.fs.stat(&target) {
            conflicts.push(Conflict {
                incoming_size: 0,
                ..Conflict::new(&target, &existing, &target, &parent_info)
            });
        }
        Ok(Plan {
            kind: super::OpKind::NewFolder,
            steps: vec![Step::CreateDir {
                path: target.clone(),
                parent_identity: parent_info.identity,
            }],
            conflicts,
            refused: Vec::new(),
            losses: Vec::new(),
            total_bytes: 0,
            free_bytes: volume.free_bytes,
            destination_volume: volume.id,
        })
    }

    fn plan_copy_or_move(
        &mut self,
        sources: &[PathBuf],
        destination_dir: &Path,
        mode: Mode,
    ) -> Result<Plan, PlanError> {
        if sources.is_empty() {
            return Err(PlanError::EmptySources);
        }
        if !is_lossless_path(destination_dir) {
            return Err(PlanError::NameNotRepresentable(
                destination_dir.to_path_buf(),
            ));
        }
        let dest_info = self
            .fs
            .stat(destination_dir)
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => {
                    PlanError::DestinationNotADirectory(destination_dir.to_path_buf())
                }
                _ => PlanError::Io(error.to_string()),
            })?;
        if !dest_info.is_dir() {
            return Err(PlanError::DestinationNotADirectory(
                destination_dir.to_path_buf(),
            ));
        }
        let dest_volume = self.fs.volume(destination_dir)?;

        let dest_ancestry = self.destination_ancestry(destination_dir)?;

        let mut steps = Vec::new();
        let mut conflicts = Vec::new();
        let mut refused = Vec::new();
        let mut losses = Vec::new();
        let mut total_bytes = 0u64;
        let covering = self.covering_sources(sources);

        for (source, covering) in sources.iter().zip(covering) {
            let source_info = self.fs.stat(source).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => PlanError::SourceMissing(source.clone()),
                _ => PlanError::Io(error.to_string()),
            })?;
            let name = leaf_name(source)?;
            if name_units(&name) > MAX_NAME_CHARS {
                return Err(PlanError::NameTooLong(source.clone()));
            }
            let target = destination_dir.join(&name);
            if !is_lossless_path(&target) {
                return Err(PlanError::NameNotRepresentable(target));
            }

            // Overlapping selections: a source inside another source is covered by it
            // (PLAN §5.4).
            if let Some(parent) = covering {
                refused.push(RefusedItem {
                    path: source.clone(),
                    refusal: Refusal::CoveredBySelectedParent { parent },
                });
                continue;
            }

            let source_identity = source_info.identity;
            // Without an identity a move cannot prove what it deletes (PLAN §5.4). A
            // copy deletes nothing; its resolved path stands in below.
            if source_identity.is_none() && mode.is_move() {
                refused.push(RefusedItem {
                    path: source.clone(),
                    refusal: Refusal::IdentityUnknownDestructive,
                });
                continue;
            }

            // The destination lies inside this source (or is it).
            let destination_inside = match source_identity {
                Some(identity) => dest_ancestry.contains(&identity),
                None => source_info.is_dir() && self.lies_inside(destination_dir, source),
            };
            if destination_inside {
                refused.push(RefusedItem {
                    path: source.clone(),
                    refusal: Refusal::DestinationInsideSource,
                });
                continue;
            }

            // The source's own identity names its volume. Asking `volume` would
            // follow a link to the volume it points at, and the link is what moves.
            let same_volume = mode.is_move()
                && source_identity.is_some_and(|identity| identity.volume == dest_volume.id);

            if source_info.is_dir() {
                if same_volume {
                    self.move_dir(
                        source,
                        &source_info,
                        &target,
                        dest_info.identity,
                        &dest_ancestry,
                        &mut steps,
                        &mut conflicts,
                        &mut refused,
                    )?;
                } else {
                    self.walk_dir(
                        source,
                        &target,
                        &dest_volume,
                        &dest_ancestry,
                        mode,
                        &mut steps,
                        &mut conflicts,
                        &mut refused,
                        &mut losses,
                        &mut total_bytes,
                    )?;
                }
            } else {
                // A same-volume move renames the entry itself, whatever it is: a
                // link keeps its target and a placeholder is not downloaded.
                if !same_volume && classify_reparse(&source_info, &mut refused, source).is_some() {
                    continue;
                }
                if !same_volume
                    && let Some(refusal) =
                        check_file_features(&source_info, &dest_volume.caps, mode)
                {
                    refused.push(RefusedItem {
                        path: source.clone(),
                        refusal,
                    });
                    continue;
                }
                if self.is_same_file(source, source_identity, &target)? {
                    return Err(PlanError::SourceIsDestination(target));
                }
                if same_volume {
                    steps.push(Step::Rename {
                        from: source.clone(),
                        source_identity,
                        to: target.clone(),
                        parent_identity: dest_info.identity,
                    });
                } else {
                    total_bytes += source_info.size + source_info.alt_stream_bytes;
                    steps.push(Step::CopyFile {
                        source: source.clone(),
                        source_identity,
                        destination: target.clone(),
                        parent_identity: dest_info.identity,
                        size: source_info.size,
                        verify: mode.is_move(),
                    });
                    if mode.is_move() {
                        steps.push(Step::DeleteSource {
                            source: source.clone(),
                            source_identity,
                        });
                    }
                }
                report_copy_loss(&source_info, &dest_volume.caps, mode, source, &mut losses);
                record_conflict_if_taken(self.fs, &target, source, &source_info, &mut conflicts);
            }
        }

        // Free space against the logical total — for a move as well: the
        // copy side must fit (an estimate; execution failures keep sources).
        if total_bytes > dest_volume.free_bytes {
            return Err(PlanError::NotEnoughSpace {
                needed: total_bytes,
                free: dest_volume.free_bytes,
            });
        }

        Ok(Plan {
            kind: mode.kind(),
            steps,
            conflicts,
            refused,
            losses,
            total_bytes,
            free_bytes: dest_volume.free_bytes,
            destination_volume: dest_volume.id,
        })
    }

    /// Move a folder on its own volume. That is one rename, and its children come along. Where
    /// a folder of its name is there already, the two merge without a question (PLAN §3.8):
    /// each child moves by itself, and the emptied folder goes.
    #[allow(clippy::too_many_arguments)]
    fn move_dir(
        &mut self,
        source_dir: &Path,
        source_info: &FileInfo,
        target_dir: &Path,
        parent_identity: Option<FileIdentity>,
        dest_ancestry: &BTreeSet<FileIdentity>,
        steps: &mut Vec<Step>,
        conflicts: &mut Vec<Conflict>,
        refused: &mut Vec<RefusedItem>,
    ) -> Result<(), PlanError> {
        let into = self.fs.stat(target_dir).ok().filter(|existing| {
            // What a link leads to is not this folder's to fill, or to empty.
            existing.is_dir()
                && !existing.is_link_or_placeholder()
                && !source_info.is_link_or_placeholder()
                && existing.identity != source_info.identity
        });
        let Some(into) = into else {
            steps.push(Step::Rename {
                from: source_dir.to_path_buf(),
                source_identity: source_info.identity,
                to: target_dir.to_path_buf(),
                parent_identity,
            });
            record_conflict_if_taken(self.fs, target_dir, source_dir, source_info, conflicts);
            return Ok(());
        };
        let refuse = |refused: &mut Vec<RefusedItem>, path: PathBuf, refusal| {
            refused.push(RefusedItem { path, refusal });
        };
        if source_info.has_alt_streams {
            refuse(
                refused,
                source_dir.to_path_buf(),
                Refusal::FolderStreamsNotCopied,
            );
            return Ok(());
        }
        for entry in self.fs.read_dir(source_dir)? {
            let child_source = source_dir.join(&entry.name);
            if entry.name_is_approximate {
                refuse(refused, child_source, Refusal::NameNotUnicode);
                continue;
            }
            let Some(identity) = entry.info.identity else {
                refuse(refused, child_source, Refusal::IdentityUnknownDestructive);
                continue;
            };
            if dest_ancestry.contains(&identity) {
                refuse(refused, child_source, Refusal::DestinationInsideSource);
                continue;
            }
            let child_target = target_dir.join(&entry.name);
            if entry.info.is_dir() {
                // A listing does not say whether a folder has streams of its own.
                let info = self.fs.stat(&child_source)?;
                self.move_dir(
                    &child_source,
                    &info,
                    &child_target,
                    into.identity,
                    dest_ancestry,
                    steps,
                    conflicts,
                    refused,
                )?;
                continue;
            }
            if self.is_same_file(&child_source, Some(identity), &child_target)? {
                return Err(PlanError::SourceIsDestination(child_target));
            }
            steps.push(Step::Rename {
                from: child_source.clone(),
                source_identity: Some(identity),
                to: child_target.clone(),
                parent_identity: into.identity,
            });
            record_conflict_if_taken(
                self.fs,
                &child_target,
                &child_source,
                &entry.info,
                conflicts,
            );
        }
        steps.push(Step::RemoveDirIfEmpty {
            path: source_dir.to_path_buf(),
            times: source_info.times,
            attrs: source_info.attrs.only(Attrs::KEPT_BY_FOLDERS),
        });
        Ok(())
    }

    /// Walk one source directory, reusing enumeration metadata, emitting
    /// CreateDir before children and ApplyDirTimes after them.
    #[allow(clippy::too_many_arguments)]
    fn walk_dir(
        &mut self,
        source_dir: &Path,
        target_dir: &Path,
        dest_volume: &VolumeInfo,
        dest_ancestry: &BTreeSet<FileIdentity>,
        mode: Mode,
        steps: &mut Vec<Step>,
        conflicts: &mut Vec<Conflict>,
        refused: &mut Vec<RefusedItem>,
        losses: &mut Vec<Loss>,
        total_bytes: &mut u64,
    ) -> Result<(), PlanError> {
        let source_info = self.fs.stat(source_dir)?;
        // Checked on the folder itself, not only on what its parent listed: a link
        // is never walked into, or a move would delete the files it points at.
        if classify_reparse(&source_info, refused, source_dir).is_some() {
            return Ok(());
        }
        let existing_target = self.fs.stat(target_dir).ok();
        if let Some(existing) = &existing_target
            && existing.is_dir()
            && existing.is_link_or_placeholder()
        {
            refused.push(RefusedItem {
                path: source_dir.to_path_buf(),
                refusal: Refusal::DestinationIsLink,
            });
            return Ok(());
        }
        if source_info.has_alt_streams {
            if mode.is_move() {
                refused.push(RefusedItem {
                    path: source_dir.to_path_buf(),
                    refusal: Refusal::FolderStreamsNotCopied,
                });
                return Ok(());
            }
            losses.push(Loss {
                path: source_dir.to_path_buf(),
                reason: "this folder's own alternate streams are not copied".to_string(),
            });
        }
        // The setting only decides how files made in the folder are stored, so losing it
        // holds nothing back.
        for (setting, name) in [
            (Attrs::ENCRYPTED, "encrypted"),
            (Attrs::COMPRESSED, "compressed"),
        ] {
            if source_info.attrs.contains(setting)
                && !existing_target
                    .as_ref()
                    .is_some_and(|existing| existing.attrs.contains(setting))
            {
                losses.push(Loss {
                    path: source_dir.to_path_buf(),
                    reason: format!("this folder is {name} and its copy will not be"),
                });
            }
        }
        // A folder target taken by a file is the one folder question folders
        // can hit; folders otherwise merge without a question (PLAN §3.8).
        // The steps are planned regardless: a Skip decision prunes them in
        // the runner's pre-pass, and KeepBoth retargets the whole subtree to
        // a fresh name at execution time.
        if let Some(existing) = &existing_target
            && !existing.is_dir()
        {
            conflicts.push(Conflict::new(
                target_dir,
                existing,
                source_dir,
                &source_info,
            ));
        }
        // The parent's planned identity: known when it already exists (a
        // merged destination folder), unknown when this plan creates it.
        let parent_identity = target_dir
            .parent()
            .and_then(|parent| self.fs.stat(parent).ok())
            .and_then(|info| info.identity);
        steps.push(Step::CreateDir {
            path: target_dir.to_path_buf(),
            parent_identity,
        });
        // Times are applied after contents — but only to folders this plan
        // creates. A merged destination folder keeps its own times (an undo
        // could not restore what it never recorded).
        let merged = existing_target.as_ref().is_some_and(FileInfo::is_dir);
        // A child's destination parent is this target directory itself: its
        // planned identity when the folder already existed (a merge), and
        // unknown when this plan creates it (the runner revalidates against
        // the folder it created, review §6).
        let child_parent_identity = existing_target
            .filter(FileInfo::is_dir)
            .and_then(|info| info.identity);
        let entries: Vec<DirEntry> = self.fs.read_dir(source_dir)?;
        for entry in entries {
            let child_source = source_dir.join(&entry.name);
            if entry.name_is_approximate {
                refused.push(RefusedItem {
                    path: child_source,
                    refusal: Refusal::NameNotUnicode,
                });
                continue;
            }
            let child_target = target_dir.join(&entry.name);
            if !is_lossless_path(&child_target) {
                return Err(PlanError::NameNotRepresentable(child_target));
            }
            if name_units(&entry.name) > MAX_NAME_CHARS {
                return Err(PlanError::NameTooLong(child_source));
            }
            let child_identity = entry.info.identity;
            if child_identity.is_none() && mode.is_move() {
                refused.push(RefusedItem {
                    path: child_source,
                    refusal: Refusal::IdentityUnknownDestructive,
                });
                continue;
            }
            if child_identity.is_some_and(|identity| dest_ancestry.contains(&identity)) {
                refused.push(RefusedItem {
                    path: child_source,
                    refusal: Refusal::DestinationInsideSource,
                });
                continue;
            }
            if entry.info.is_dir() {
                self.walk_dir(
                    &child_source,
                    &child_target,
                    dest_volume,
                    dest_ancestry,
                    mode,
                    steps,
                    conflicts,
                    refused,
                    losses,
                    total_bytes,
                )?;
            } else {
                if classify_reparse(&entry.info, refused, &child_source).is_some() {
                    continue;
                }
                // An enumeration cannot report named streams. Where the
                // destination would drop them, the file itself is asked.
                let child_info = if dest_volume.caps.named_streams {
                    entry.info
                } else {
                    let info = self.fs.stat(&child_source)?;
                    if info.identity != child_identity {
                        return Err(PlanError::Io(format!(
                            "{} changed while the operation was being planned",
                            child_source.display()
                        )));
                    }
                    info
                };
                if let Some(refusal) = check_file_features(&child_info, &dest_volume.caps, mode) {
                    refused.push(RefusedItem {
                        path: child_source,
                        refusal,
                    });
                    continue;
                }
                if self.is_same_file(&child_source, child_identity, &child_target)? {
                    return Err(PlanError::SourceIsDestination(child_target));
                }
                *total_bytes += child_info.size + child_info.alt_stream_bytes;
                steps.push(Step::CopyFile {
                    source: child_source.clone(),
                    source_identity: child_identity,
                    destination: child_target.clone(),
                    parent_identity: child_parent_identity,
                    size: child_info.size,
                    verify: mode.is_move(),
                });
                if mode.is_move() {
                    steps.push(Step::DeleteSource {
                        source: child_source.clone(),
                        source_identity: child_identity,
                    });
                }
                report_copy_loss(&child_info, &dest_volume.caps, mode, &child_source, losses);
                record_conflict_if_taken(
                    self.fs,
                    &child_target,
                    &child_source,
                    &child_info,
                    conflicts,
                );
            }
        }
        if !merged {
            steps.push(Step::ApplyDirTimes {
                path: target_dir.to_path_buf(),
                times: source_info.times,
                attrs: source_info.attrs.only(Attrs::KEPT_BY_FOLDERS),
            });
        }
        if mode.is_move() {
            steps.push(Step::RemoveDirIfEmpty {
                path: source_dir.to_path_buf(),
                times: source_info.times,
                attrs: source_info.attrs.only(Attrs::KEPT_BY_FOLDERS),
            });
        }
        Ok(())
    }

    /// Every folder the destination lies in, by identity, the destination included:
    /// as the path spells it, and as it really is once links, `subst` and mapped
    /// drives are followed (review §6).
    fn destination_ancestry(
        &mut self,
        destination_dir: &Path,
    ) -> Result<BTreeSet<FileIdentity>, PlanError> {
        let mut ancestry = BTreeSet::new();
        let mut through_link = false;
        for dir in destination_dir.ancestors() {
            if let Ok(info) = self.fs.stat(dir) {
                through_link |= info.reparse.is_some();
                ancestry.extend(info.identity);
            }
        }
        match self.fs.final_path(destination_dir) {
            Ok(real) => {
                if real != destination_dir {
                    for dir in real.ancestors() {
                        if let Ok(info) = self.fs.stat(dir) {
                            ancestry.extend(info.identity);
                        }
                    }
                }
            }
            // Some volumes cannot name a path back. Without a link on the way the
            // spelled path is enough; with one, "inside the source" is unprovable.
            Err(_) if !through_link => {}
            Err(error) => return Err(error.into()),
        }
        Ok(ancestry)
    }

    /// Whether `path` really lies under `folder`, links and drive aliases
    /// followed. Unknown counts as inside: the item is listed, not copied into itself.
    fn lies_inside(&mut self, path: &Path, folder: &Path) -> bool {
        match (self.fs.final_path(path), self.fs.final_path(folder)) {
            (Ok(path), Ok(folder)) => path.starts_with(folder),
            _ => true,
        }
    }

    /// Whether `target` already is the file at `source`: by identity, or by the
    /// resolved path where the volume has none. A path that cannot be resolved is only
    /// a taken name, which never overwrites.
    fn is_same_file(
        &mut self,
        source: &Path,
        source_identity: Option<FileIdentity>,
        target: &Path,
    ) -> Result<bool, PlanError> {
        let existing = match self.fs.stat(target) {
            Ok(info) => info.identity,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        Ok(match (existing, source_identity) {
            (Some(existing), Some(source)) => existing == source,
            (None, None) => matches!(
                (self.fs.final_path(source), self.fs.final_path(target)),
                (Ok(source), Ok(target)) if source == target
            ),
            _ => false,
        })
    }

    /// For each source, the outermost other source that already contains it, whichever
    /// was selected first (review §6: deduplicate overlapping selections). The folder a
    /// source is in is resolved through links and aliases; the source itself is not,
    /// because a selected link does not contain what it points at.
    pub(super) fn covering_sources(&mut self, sources: &[PathBuf]) -> Vec<Option<PathBuf>> {
        if sources.len() < 2 {
            return vec![None; sources.len()];
        }
        let mut parents: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
        let real: Vec<PathBuf> = sources
            .iter()
            .map(|source| match (parent_of(source), source.file_name()) {
                (Some(parent), Some(name)) => parents
                    .entry(parent.to_path_buf())
                    .or_insert_with(|| {
                        self.fs
                            .final_path(parent)
                            .unwrap_or_else(|_| parent.to_path_buf())
                    })
                    .join(name),
                _ => source.clone(),
            })
            .collect();
        // The first source at each real path; a later one there is the same item again.
        let mut first: BTreeMap<&Path, usize> = BTreeMap::new();
        for (index, path) in real.iter().enumerate() {
            first.entry(path).or_insert(index);
        }
        real.iter()
            .enumerate()
            .map(|(index, path)| {
                path.ancestors()
                    .filter_map(|ancestor| first.get(ancestor).copied())
                    .filter(|other| *other != index)
                    .last()
                    .map(|other| sources[other].clone())
            })
            .collect()
    }
}

/// Give the first of `steps` the destination `new` instead of `old`: both files are kept,
/// and this one gets a free name. A folder takes along what goes into it. A file goes alone:
/// another one that is to have the same name gets a free name of its own when its turn comes.
pub fn retarget_from<'s>(steps: impl IntoIterator<Item = &'s mut Step>, old: &Path, new: &Path) {
    let mut steps = steps.into_iter();
    let Some(first) = steps.next() else {
        return;
    };
    first.retarget(old, new);
    if matches!(first, Step::CreateDir { .. }) {
        for step in steps {
            step.retarget(old, new);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Move,
    Copy,
}

impl Mode {
    fn is_move(self) -> bool {
        matches!(self, Mode::Move)
    }

    fn is_copy(self) -> bool {
        matches!(self, Mode::Copy)
    }

    fn kind(self) -> super::OpKind {
        match self {
            Mode::Move => super::OpKind::Move,
            Mode::Copy => super::OpKind::Copy,
        }
    }
}

/// Classify a reparse point, file or folder: every kind is refused up front, listed.
/// Placeholder attributes refuse even without a reparse tag, and never hydrate.
fn classify_reparse(info: &FileInfo, refused: &mut Vec<RefusedItem>, path: &Path) -> Option<()> {
    if let Some(reparse) = info.reparse {
        let refusal = if reparse == Reparse::Placeholder || info.attrs.contains(Attrs::PLACEHOLDER)
        {
            Refusal::PlaceholderNeverDownloaded
        } else {
            Refusal::Reparse(reparse)
        };
        refused.push(RefusedItem {
            path: path.to_path_buf(),
            refusal,
        });
        return Some(());
    }
    if info.attrs.contains(Attrs::PLACEHOLDER) {
        refused.push(RefusedItem {
            path: path.to_path_buf(),
            refusal: Refusal::PlaceholderNeverDownloaded,
        });
        return Some(());
    }
    None
}

/// Check a file's features against the destination volume (review §7).
/// `Some` refuses the item; `None` needs nothing.
fn check_file_features(info: &FileInfo, caps: &VolumeCaps, mode: Mode) -> Option<Refusal> {
    if info.has_alt_streams && !caps.named_streams && mode.is_move() {
        return Some(Refusal::StreamsNotStorable);
    }
    if info.attrs.contains(Attrs::ENCRYPTED) && !caps.encryption {
        return Some(Refusal::EncryptionNotStorable);
    }
    if caps.max_file_bytes.is_some_and(|max| info.size > max) {
        return Some(Refusal::TooLargeForVolume);
    }
    None
}

/// A copy that proceeds without what the destination cannot hold says so
/// (nothing is discarded silently, PLAN §5.4). A move never reaches here for
/// streams: it is refused above.
fn report_copy_loss(
    info: &FileInfo,
    caps: &VolumeCaps,
    mode: Mode,
    path: &Path,
    losses: &mut Vec<Loss>,
) {
    if mode.is_copy() && info.has_alt_streams && !caps.named_streams {
        losses.push(Loss {
            path: path.to_path_buf(),
            reason: "the destination cannot hold this file's alternate streams; \
                     the copy keeps the primary stream only"
                .to_string(),
        });
    }
}

fn record_conflict_if_taken(
    fs: &mut dyn Fs,
    target: &Path,
    source: &Path,
    incoming: &FileInfo,
    conflicts: &mut Vec<Conflict>,
) {
    if let Ok(existing) = fs.stat(target) {
        conflicts.push(Conflict::new(target, &existing, source, incoming));
    }
}

/// Names that mean a device to Windows in every folder, with any extension.
fn names_a_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end_matches(' ').to_uppercase();
    let numbered = |prefix| {
        stem.strip_prefix(prefix).is_some_and(|number| {
            let mut number = number.chars();
            matches!(
                (number.next(), number.next()),
                (Some('0'..='9' | '¹' | '²' | '³'), None)
            )
        })
    };
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT")
}

/// A name the owner typed becomes exactly one entry in the folder it was typed for.
fn check_new_name(name: &str) -> Result<(), PlanError> {
    let allowed = !name.is_empty()
        && !names_a_device(name)
        && !name.ends_with([' ', '.'])
        && !name
            .chars()
            .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'));
    if allowed {
        Ok(())
    } else {
        Err(PlanError::NameNotAllowed(name.to_string()))
    }
}

/// A name's length the way Windows measures it: UTF-16 code units.
fn name_units(name: &str) -> usize {
    name.encode_utf16().count()
}

fn leaf_name(path: &Path) -> Result<String, PlanError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .ok_or_else(|| PlanError::NameNotRepresentable(path.to_path_buf()))
}

pub(super) fn parent_of(path: &Path) -> Option<&Path> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
}

fn is_lossless_path(path: &Path) -> bool {
    path.to_str().is_some()
}
