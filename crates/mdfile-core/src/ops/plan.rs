//! The planning pass: walk the sources once, resolve identities, find conflicts,
//! check free space, names and features — and write nothing (PLAN §5.4).
//!
//! Identity, not path strings, decides whether a destination is a source's own
//! self or sits inside it: the planner compares volume and file ids, so a copy
//! onto itself or into its own subfolder is refused even through a mapped drive,
//! `subst`, a junction, a hard link or a UNC path. A child already covered by a
//! selected parent is dropped from the plan. Where identities cannot be compared
//! (some network paths), destructive steps are refused.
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
}

impl Request {
    /// The kind tag this request writes into the journal header.
    pub fn kind(&self) -> super::OpKind {
        match self {
            Request::Copy { .. } => super::OpKind::Copy,
            Request::Move { .. } => super::OpKind::Move,
            Request::Rename { .. } => super::OpKind::Rename,
            Request::NewFolder { .. } => super::OpKind::NewFolder,
        }
    }

    fn sources(&self) -> Vec<PathBuf> {
        match self {
            Request::Copy { sources, .. } | Request::Move { sources, .. } => sources.clone(),
            Request::Rename { path, .. } => vec![path.clone()],
            Request::NewFolder { parent, .. } => vec![parent.clone()],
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
    /// Apply a directory's recorded times after its contents are in place.
    ApplyDirTimes { path: PathBuf, times: Times },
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
    /// A child that appeared during the move survives.
    RemoveDirIfEmpty { path: PathBuf },
}

impl Step {
    /// The step's own destination-side path, for subtree pruning by conflict
    /// decision.
    pub fn primary_path(&self) -> &Path {
        match self {
            Step::CreateDir { path, .. }
            | Step::ApplyDirTimes { path, .. }
            | Step::RemoveDirIfEmpty { path } => path,
            Step::CopyFile { destination, .. } => destination,
            Step::Rename { to, .. } => to,
            Step::DeleteSource { source, .. } => source,
        }
    }

    /// The step's source-side path, when it works on the source tree (a move's
    /// deletions and folder removals).
    pub fn source_side_path(&self) -> Option<&Path> {
        match self {
            Step::DeleteSource { source, .. } | Step::RemoveDirIfEmpty { path: source } => {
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
            | Step::Rename { to: path, .. }
            | Step::RemoveDirIfEmpty { path } => path.starts_with(root),
            Step::DeleteSource { .. } => false,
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
            Step::RemoveDirIfEmpty { path } => swap(path, old_prefix, new_prefix),
            Step::DeleteSource { .. } => false,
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
            Step::ApplyDirTimes { path, times } => format!(
                "{{\"t\":\"mt\",\"path\":{},\"created\":{},\"modified\":{}}}",
                json_path(path)?,
                times.created,
                times.modified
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
            Step::RemoveDirIfEmpty { path } => {
                format!("{{\"t\":\"rmdir\",\"path\":{}}}", json_path(path)?)
            }
        })
    }

    /// Parse one step object as [`Step::to_json`] wrote it.
    pub fn from_json(json: &str) -> Option<Step> {
        let kind = super::journal::field_str_public(json, "t")?;
        let path = |key: &str| super::journal::field_str_public(json, key).map(PathBuf::from);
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
                times: Times {
                    created: super::journal::field_i64_public(json, "created")?,
                    modified: super::journal::field_i64_public(json, "modified")?,
                },
            }),
            "del" => Some(Step::DeleteSource {
                source: path("src")?,
                source_identity: super::journal::field_identity_public(json, "srcid"),
            }),
            "rmdir" => Some(Step::RemoveDirIfEmpty {
                path: path("path")?,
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
    pub existing_size: u64,
    pub existing_is_dir: bool,
    pub incoming_size: u64,
    pub incoming_is_dir: bool,
}

/// What to do with a conflict. `Replace` is accepted from callers but refused by
/// this slice's runner: the replace flow (unique temporary name, private backup,
/// recycle afterwards) is a later M3 slice, and the engine refuses rather than
/// improvise it.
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
    NotEnoughSpace { needed: u64, free: u64 },
    ReplaceUnsupported(PathBuf),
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
            PlanError::NotEnoughSpace { needed, free } => {
                write!(f, "not enough space: need {needed} bytes, {free} free")
            }
            PlanError::ReplaceUnsupported(path) => write!(
                f,
                "replace needs the M3 replace flow and is not available yet: {}",
                path.display()
            ),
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

/// The planner. Every call it makes goes through [`Fs`]; it re-opens nothing a
/// directory enumeration already answered (review §11).
pub struct Planner<'a> {
    fs: &'a mut dyn Fs,
}

impl<'a> Planner<'a> {
    pub fn new(fs: &'a mut dyn Fs) -> Self {
        Planner { fs }
    }

    /// Build the plan for one request.
    pub fn plan(&mut self, request: &Request) -> Result<Plan, PlanError> {
        // Names must round-trip the journal losslessly before anything else;
        // a Rust `String` always does, Windows paths may not.
        for source in request.sources() {
            if !is_lossless_path(&source) {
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
        let target = dir.join(new_name);
        if !is_lossless_path(&target) {
            return Err(PlanError::NameNotRepresentable(target));
        }
        let volume = self.fs.volume(&target)?;
        let mut conflicts = Vec::new();
        let mut steps = Vec::new();
        // A case-only rename of the entry onto itself is a rename, not a
        // conflict; anything else at the target is one (review §6).
        let same_entry =
            !volume.caps.case_sensitive_dirs && old_name.eq_ignore_ascii_case(new_name);
        if !same_entry && let Ok(existing) = self.fs.stat(&target) {
            conflicts.push(Conflict {
                destination: target.clone(),
                source: path.to_path_buf(),
                existing_size: existing.size,
                existing_is_dir: existing.is_dir(),
                incoming_size: info.size,
                incoming_is_dir: info.is_dir(),
            });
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
        let target = parent.join(name);
        if !is_lossless_path(&target) {
            return Err(PlanError::NameNotRepresentable(target));
        }
        let volume = self.fs.volume(&target)?;
        let mut conflicts = Vec::new();
        if let Ok(existing) = self.fs.stat(&target) {
            conflicts.push(Conflict {
                destination: target.clone(),
                source: target.clone(),
                existing_size: existing.size,
                existing_is_dir: existing.is_dir(),
                incoming_size: 0,
                incoming_is_dir: true,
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

        // The destination's ancestry, by identity, including the nearest
        // existing parents above it (review §6).
        let mut dest_ancestry = BTreeSet::new();
        let mut ancestor: Option<&Path> = Some(destination_dir);
        while let Some(dir) = ancestor {
            if let Ok(info) = self.fs.stat(dir)
                && let Some(identity) = info.identity
            {
                dest_ancestry.insert(identity);
            }
            ancestor = dir.parent();
        }

        let mut steps = Vec::new();
        let mut conflicts = Vec::new();
        let mut refused = Vec::new();
        let mut losses = Vec::new();
        let mut total_bytes = 0u64;
        // Every identity already taken by a selected source, mapped to the
        // top-level source that covers it (review §6: deduplicate overlapping
        // selections).
        let mut covered: BTreeMap<FileIdentity, PathBuf> = BTreeMap::new();

        for source in sources {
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

            let source_identity = source_info.identity;
            if source_identity.is_none() {
                // Where identities are unknown nothing can be proven: a move
                // is destructive and a copy cannot rule out being a self-copy.
                // Refuse and list either way (PLAN §5.4).
                refused.push(RefusedItem {
                    path: source.clone(),
                    refusal: Refusal::IdentityUnknownDestructive,
                });
                continue;
            }
            let source_identity = source_identity.expect("checked above");
            if source_info.is_dir() {
                // A nested selection must keep the outer selection's
                // covering root, so the nested one is refused below.
                covered
                    .entry(source_identity)
                    .or_insert_with(|| source.clone());
            }

            // Overlapping selections: a source inside an earlier source's
            // subtree is covered by that parent (PLAN §5.4).
            if let Some(parent) = covered.get(&source_identity)
                && *parent != *source
            {
                refused.push(RefusedItem {
                    path: source.clone(),
                    refusal: Refusal::CoveredBySelectedParent {
                        parent: parent.clone(),
                    },
                });
                continue;
            }

            // The destination lies inside this source (or is it), by identity.
            if dest_ancestry.contains(&source_identity) {
                refused.push(RefusedItem {
                    path: source.clone(),
                    refusal: Refusal::DestinationInsideSource,
                });
                continue;
            }

            let same_volume =
                mode.is_move() && self.fs.volume(source).map(|volume| volume.id)? == dest_volume.id;

            if source_info.is_dir() {
                if same_volume {
                    // A same-volume move of a folder is one rename; its
                    // children come along implicitly — so they must be
                    // covered first, or a nested selection would be moved
                    // twice (review §6: deduplicate overlapping selections).
                    self.cover_subtree(source, &mut covered)?;
                    steps.push(Step::Rename {
                        from: source.clone(),
                        source_identity: Some(source_identity),
                        to: target.clone(),
                        parent_identity: dest_info.identity,
                    });
                    record_conflict_if_taken(
                        self.fs,
                        &target,
                        source,
                        source_info.size,
                        true,
                        &mut conflicts,
                    )?;
                } else {
                    self.walk_dir(
                        source,
                        source_identity,
                        &target,
                        &dest_volume,
                        &dest_ancestry,
                        mode,
                        &mut steps,
                        &mut conflicts,
                        &mut refused,
                        &mut losses,
                        &mut total_bytes,
                        &mut covered,
                    )?;
                }
            } else {
                if classify_reparse(&source_info, &mut refused, source).is_some() {
                    continue;
                }
                if let Some(refusal) = check_file_features(&source_info, &dest_volume.caps, mode) {
                    refused.push(RefusedItem {
                        path: source.clone(),
                        refusal,
                    });
                    continue;
                }
                if let Some(identity) = existing_identity_of(self.fs, &target)?
                    && identity == source_identity
                {
                    return Err(PlanError::SourceIsDestination(target));
                }
                if same_volume {
                    steps.push(Step::Rename {
                        from: source.clone(),
                        source_identity: Some(source_identity),
                        to: target.clone(),
                        parent_identity: dest_info.identity,
                    });
                } else {
                    total_bytes += source_info.size + source_info.alt_stream_bytes;
                    steps.push(Step::CopyFile {
                        source: source.clone(),
                        source_identity: Some(source_identity),
                        destination: target.clone(),
                        parent_identity: dest_info.identity,
                        size: source_info.size,
                        verify: mode.is_move(),
                    });
                    if mode.is_move() {
                        steps.push(Step::DeleteSource {
                            source: source.clone(),
                            source_identity: Some(source_identity),
                        });
                    }
                }
                report_copy_loss(&source_info, &dest_volume.caps, mode, source, &mut losses);
                record_conflict_if_taken(
                    self.fs,
                    &target,
                    source,
                    source_info.size,
                    false,
                    &mut conflicts,
                )?;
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

    /// Walk one source directory, reusing enumeration metadata, emitting
    /// CreateDir before children and ApplyDirTimes after them.
    #[allow(clippy::too_many_arguments)]
    fn walk_dir(
        &mut self,
        source_dir: &Path,
        source_dir_identity: FileIdentity,
        target_dir: &Path,
        dest_volume: &VolumeInfo,
        dest_ancestry: &BTreeSet<FileIdentity>,
        mode: Mode,
        steps: &mut Vec<Step>,
        conflicts: &mut Vec<Conflict>,
        refused: &mut Vec<RefusedItem>,
        losses: &mut Vec<Loss>,
        total_bytes: &mut u64,
        covered: &mut BTreeMap<FileIdentity, PathBuf>,
    ) -> Result<(), PlanError> {
        let cover_root = root_of_cover(covered, source_dir);
        covered.entry(source_dir_identity).or_insert(cover_root);
        // A folder target taken by a file is the one folder question folders
        // can hit; folders otherwise merge without a question (PLAN §3.8).
        // The steps are planned regardless: a Skip decision prunes them in
        // the runner's pre-pass, and KeepBoth retargets the whole subtree to
        // a fresh name at execution time.
        if let Ok(existing) = self.fs.stat(target_dir)
            && !existing.is_dir()
        {
            conflicts.push(Conflict {
                destination: target_dir.to_path_buf(),
                source: source_dir.to_path_buf(),
                existing_size: existing.size,
                existing_is_dir: false,
                incoming_size: source_info_size(self.fs, source_dir)?,
                incoming_is_dir: true,
            });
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
        let merged = self
            .fs
            .stat(target_dir)
            .map(|info| info.is_dir())
            .unwrap_or(false);
        // A child's destination parent is this target directory itself: its
        // planned identity when the folder already existed (a merge), and
        // unknown when this plan creates it (the runner revalidates against
        // the folder it created, review §6).
        let child_parent_identity = if merged {
            self.fs.stat(target_dir).ok().and_then(|info| info.identity)
        } else {
            None
        };
        let entries: Vec<DirEntry> = self.fs.read_dir(source_dir)?;
        for entry in entries {
            let child_source = source_dir.join(&entry.name);
            let child_target = target_dir.join(&entry.name);
            if !is_lossless_path(&child_target) {
                return Err(PlanError::NameNotRepresentable(child_target));
            }
            if name_units(&entry.name) > MAX_NAME_CHARS {
                return Err(PlanError::NameTooLong(child_source));
            }
            let Some(child_identity) = entry.info.identity else {
                refused.push(RefusedItem {
                    path: child_source,
                    refusal: Refusal::IdentityUnknownDestructive,
                });
                continue;
            };
            if dest_ancestry.contains(&child_identity) {
                refused.push(RefusedItem {
                    path: child_source,
                    refusal: Refusal::DestinationInsideSource,
                });
                continue;
            }
            if let Some(parent) = covered.get(&child_identity) {
                refused.push(RefusedItem {
                    path: child_source.clone(),
                    refusal: Refusal::CoveredBySelectedParent {
                        parent: parent.clone(),
                    },
                });
                continue;
            }
            if entry.info.is_dir() {
                self.walk_dir(
                    &child_source,
                    child_identity,
                    &child_target,
                    dest_volume,
                    dest_ancestry,
                    mode,
                    steps,
                    conflicts,
                    refused,
                    losses,
                    total_bytes,
                    covered,
                )?;
            } else {
                if classify_reparse(&entry.info, refused, &child_source).is_some() {
                    continue;
                }
                if let Some(refusal) = check_file_features(&entry.info, &dest_volume.caps, mode) {
                    refused.push(RefusedItem {
                        path: child_source,
                        refusal,
                    });
                    continue;
                }
                if let Some(identity) = existing_identity_of(self.fs, &child_target)?
                    && identity == child_identity
                {
                    return Err(PlanError::SourceIsDestination(child_target));
                }
                let cover_root = root_of_cover(covered, source_dir);
                covered.entry(child_identity).or_insert(cover_root);
                *total_bytes += entry.info.size + entry.info.alt_stream_bytes;
                steps.push(Step::CopyFile {
                    source: child_source.clone(),
                    source_identity: Some(child_identity),
                    destination: child_target.clone(),
                    parent_identity: child_parent_identity,
                    size: entry.info.size,
                    verify: mode.is_move(),
                });
                if mode.is_move() {
                    steps.push(Step::DeleteSource {
                        source: child_source.clone(),
                        source_identity: Some(child_identity),
                    });
                }
                report_copy_loss(&entry.info, &dest_volume.caps, mode, &child_source, losses);
                record_conflict_if_taken(
                    self.fs,
                    &child_target,
                    &child_source,
                    entry.info.size,
                    false,
                    conflicts,
                )?;
            }
        }
        if !merged {
            steps.push(Step::ApplyDirTimes {
                path: target_dir.to_path_buf(),
                times: source_info_times(self.fs, source_dir)?,
            });
        }
        if mode.is_move() {
            steps.push(Step::RemoveDirIfEmpty {
                path: source_dir.to_path_buf(),
            });
        }
        Ok(())
    }

    /// Record every identity under `dir` as covered by its outermost selected
    /// root, without planning any steps — a same-volume folder move renames
    /// the whole subtree with one step, so a nested selection must be refused
    /// rather than moved twice (review §6). Reparse directories are covered
    /// but never traversed (PLAN §5.4).
    fn cover_subtree(
        &mut self,
        dir: &Path,
        covered: &mut BTreeMap<FileIdentity, PathBuf>,
    ) -> Result<(), PlanError> {
        let info = self.fs.stat(dir)?;
        if let Some(identity) = info.identity {
            let root = root_of_cover(covered, dir);
            covered.entry(identity).or_insert(root);
        }
        if info.is_dir() && info.reparse.is_none() {
            let entries = self.fs.read_dir(dir)?;
            for entry in entries {
                let child = dir.join(&entry.name);
                if entry.info.is_dir() {
                    self.cover_subtree(&child, covered)?;
                } else if let Some(child_identity) = entry.info.identity {
                    let root = root_of_cover(covered, dir);
                    covered.entry(child_identity).or_insert(root);
                }
            }
        }
        Ok(())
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

/// The covering root for identities under `source_dir`: an already-selected
/// top-level source if one covers it, else the directory itself (which is being
/// selected now).
fn root_of_cover(covered: &BTreeMap<FileIdentity, PathBuf>, source_dir: &Path) -> PathBuf {
    let mut ancestor: Option<&Path> = Some(source_dir);
    while let Some(dir) = ancestor {
        if covered.values().any(|root| root.as_path() == dir) {
            return dir.to_path_buf();
        }
        ancestor = dir.parent();
    }
    source_dir.to_path_buf()
}

/// Classify a reparse point: this slice refuses every kind up front, listed.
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
    incoming_size: u64,
    incoming_is_dir: bool,
    conflicts: &mut Vec<Conflict>,
) -> Result<(), PlanError> {
    if let Ok(existing) = fs.stat(target) {
        conflicts.push(Conflict {
            destination: target.to_path_buf(),
            source: source.to_path_buf(),
            existing_size: existing.size,
            existing_is_dir: existing.is_dir(),
            incoming_size,
            incoming_is_dir,
        });
    }
    Ok(())
}

fn existing_identity_of(fs: &mut dyn Fs, path: &Path) -> Result<Option<FileIdentity>, PlanError> {
    match fs.stat(path) {
        Ok(info) => Ok(info.identity),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn source_info_size(fs: &mut dyn Fs, path: &Path) -> Result<u64, PlanError> {
    Ok(fs.stat(path)?.size)
}

fn source_info_times(fs: &mut dyn Fs, path: &Path) -> Result<Times, PlanError> {
    Ok(fs.stat(path)?.times)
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
